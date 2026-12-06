//! Capturing the game's window on Windows, where Blue Archive runs, the way Aoi
//! (bluearchive-aoi, its `watch::window`) does: Windows Graphics Capture of the window of
//! `BlueArchive.exe`, cut to the client area. The game is only looked at: nothing is sent
//! to it. A frame comes with where the client area lies on the desktop, for `overlay`.
//!
//! The WGC callback stays completely asynchronous: it only copies the client sub-rectangle
//! into a pooled GPU texture (`CopySubresourceRegion`, zero `diff_cs` dispatch and zero
//! synchronous `Map(D3D11_MAP_READ)` in the callback) and publishes it into a latest-frame
//! overwrite slot (`Mutex` + `Condvar`) so newer frames overwrite stale queued frames
//! instead of starving or dropping the newest frame.

use std::{
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::RecvTimeoutError,
    },
    thread,
    time::{Duration, Instant},
};

use image::RgbImage;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11DeviceContext};
use windows_capture::{
    capture::{CaptureControl, Context, GraphicsCaptureApiHandler},
    frame::Frame,
    graphics_capture_api::InternalCaptureControl,
    settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
    },
    window::Window,
};

use crate::gpu::{GpuTex, enable_multithread_protection};

const GAME: &str = "BlueArchive.exe";
/// How often the game's window is looked for.
const LOOK_INTERVAL: Duration = Duration::from_secs(1);
/// WGC minimum update interval (~83 Hz cap): leaves > 4.6 ms of OS jitter headroom below
/// 60 Hz VSync (16.67 ms) so frames never beat-drop to 30 fps.
const MIN_UPDATE_INTERVAL: Duration = Duration::from_millis(12);
/// Non-destructive software fallback guard strictly shorter than `MIN_UPDATE_INTERVAL` so
/// it never beats against WGC's 12 ms timer while still capping high-refresh-rate bursts
/// on Windows builds that ignore `MinimumUpdateIntervalSettings`.
const SOFTWARE_PACE_GUARD: Duration = Duration::from_millis(10);
/// Maximum number of recycled VRAM textures kept in the spare pool.
const MAX_SPARE_TEXTURES: usize = 3;

type CaptureError = Box<dyn std::error::Error + Send + Sync>;

/// What happens to the game's window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seen {
    /// The window is found and its frames come.
    Found,
    /// The window closed.
    Gone,
    /// The window is there and cannot be captured: why.
    Failed(String),
}

/// A frame of the game's screen (its window's client area) on CPU, used as fallback when
/// GPU capture/compute is unavailable.
pub struct Shot {
    pub image: RgbImage,
    /// The screen's top left corner on the desktop, in physical pixels; `None` when
    /// Windows did not tell where the client area lies.
    pub origin: Option<(i32, i32)>,
    /// Whether the game's window is the one in front.
    pub in_front: bool,
}

/// Opaque handle to a GPU-resident client-area texture produced by the WGC callback.
pub struct GpuFrame(pub(crate) Arc<GpuTex>);

impl GpuFrame {
    pub(crate) fn into_inner(self) -> Arc<GpuTex> {
        self.0
    }
}

/// Notification delivered from the 60fps capture thread to the watch loop without copying
/// the full frame to CPU memory or stalling the WGC callback on `Map(D3D11_MAP_READ)`.
pub enum FrameEvent {
    /// A new GPU-resident client-area frame is ready for watch-thread GPU diff & inspection.
    Gpu {
        origin: Option<(i32, i32)>,
        in_front: bool,
        size: (u32, u32),
        frame: GpuFrame,
    },
    /// CPU fallback frame when hardware D3D11 capture or compute initialization fails.
    Cpu(Shot),
}

#[derive(Default)]
struct LatestFrameState {
    latest: Option<Arc<GpuTex>>,
    spare: Vec<Arc<GpuTex>>,
}

/// Thread-safe handle to the latest GPU-resident game frame and its recycled texture pool.
///
/// The capture loop copies client pixels in VRAM with zero per-frame full-screen CPU
/// readback and zero mutex contention against watch-thread recognition. Callers such as MCP
/// screenshot tools can call `snapshot_rgb` or `snapshot_rgba` to read back the latest frame
/// on demand without degrading the 60fps watch loop.
#[derive(Clone, Default)]
pub struct LatestFrame {
    inner: Arc<Mutex<LatestFrameState>>,
}

impl LatestFrame {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads back the latest GPU-resident client frame as an `RgbImage` on demand.
    /// Returns `Ok(None)` when no game frame is currently captured.
    pub fn snapshot_rgb(&self) -> Result<Option<RgbImage>, String> {
        let tex = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.latest.clone()
        };
        match tex {
            Some(tex) => tex.readback_full_rgb().map(Some),
            None => Ok(None),
        }
    }

    /// Reads back the latest GPU-resident client frame as tightly packed RGBA8 bytes and
    /// `(width, height)` on demand (for PNG/JPEG encoding).
    pub fn snapshot_rgba(&self) -> Result<Option<(u32, u32, Vec<u8>)>, String> {
        let tex = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.latest.clone()
        };
        match tex {
            Some(tex) => tex.readback_full_rgba().map(Some),
            None => Ok(None),
        }
    }

    /// Current client frame dimensions in VRAM, or `None` if no frame is resident.
    pub fn dimensions(&self) -> Option<(u32, u32)> {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.latest.as_ref().map(|t| (t.width, t.height))
    }

    /// Acquires an exclusively owned GPU texture matching `(device, width, height)` for the
    /// WGC callback to copy into, reusing a recycled spare texture when available.
    pub(crate) fn acquire_write_slot(
        &self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
    ) -> Result<GpuTex, String> {
        let reused = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            // Drop any recycled textures from an older device or window size immediately.
            guard
                .spare
                .retain(|t| t.same_device_and_size(device, width, height));
            guard
                .spare
                .iter()
                .position(|t| Arc::strong_count(t) == 1)
                .map(|idx| guard.spare.swap_remove(idx))
        };
        if let Some(arc) = reused
            && let Ok(owned) = Arc::try_unwrap(arc)
        {
            return Ok(owned);
        }
        GpuTex::new(device.clone(), context.clone(), width, height)
    }

    /// Publishes `tex` as the newest GPU-resident frame for MCP readbacks, recycling the
    /// displaced previous latest texture if no other thread still references it.
    pub(crate) fn publish(&self, tex: Arc<GpuTex>) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let prev = guard.latest.replace(tex);
        if let Some(old) = prev
            && Arc::strong_count(&old) == 1
            && guard.spare.len() < MAX_SPARE_TEXTURES
            && guard
                .latest
                .as_ref()
                .is_some_and(|cur| old.same_device_and_size(&cur.device, cur.width, cur.height))
        {
            guard.spare.push(old);
        }
    }

    /// Returns a no-longer-needed texture (displaced from the overwrite slot or retired by
    /// the watch thread) back into the spare pool if it is exclusively owned and matches the
    /// current frame dimensions.
    pub(crate) fn recycle(&self, tex: Arc<GpuTex>) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if Arc::strong_count(&tex) == 1
            && guard.spare.len() < MAX_SPARE_TEXTURES
            && guard
                .latest
                .as_ref()
                .is_some_and(|cur| tex.same_device_and_size(&cur.device, cur.width, cur.height))
        {
            guard.spare.push(tex);
        }
    }

    /// Releases spare pooled textures and trims DXGI pools while paused/idle, keeping the
    /// latest frame available for MCP screenshots.
    pub(crate) fn trim_idle(&self) {
        let latest = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.spare.clear();
            guard.latest.clone()
        };
        if let Some(tex) = latest {
            tex.trim_device();
        }
    }

    /// Releases all resident GPU textures when the game window closes or GPU capture fails.
    pub(crate) fn clear(&self) {
        let (old_latest, old_spare) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            (guard.latest.take(), std::mem::take(&mut guard.spare))
        };
        drop(old_spare);
        if let Some(tex) = old_latest {
            let device = tex.device.clone();
            let context = tex.context.clone();
            drop(tex);
            // SAFETY: immediate context and DXGI device belong to `device`.
            unsafe {
                context.Flush();
                if let Ok(dxgi) = windows::core::Interface::cast::<
                    windows::Win32::Graphics::Dxgi::IDXGIDevice3,
                >(&device)
                {
                    dxgi.Trim();
                }
            }
        }
    }
}

struct SlotState<T> {
    latest: Option<T>,
    senders: usize,
    closed: bool,
}

struct FrameSlot<T> {
    state: Mutex<SlotState<T>>,
    ready: Condvar,
}

/// Producer end of a latest-frame overwrite slot (`Mutex` + `Condvar`).
pub struct FrameSender<T> {
    slot: Arc<FrameSlot<T>>,
}

/// Consumer end of a latest-frame overwrite slot (`Mutex` + `Condvar`).
pub struct FrameReceiver<T> {
    slot: Arc<FrameSlot<T>>,
}

/// Creates a latest-frame overwrite slot pair where pushing while the consumer is busy
/// overwrites any unconsumed stale frame instead of dropping the newest frame.
pub(crate) fn frame_slot<T>() -> (FrameSender<T>, FrameReceiver<T>) {
    let slot = Arc::new(FrameSlot {
        state: Mutex::new(SlotState {
            latest: None,
            senders: 1,
            closed: false,
        }),
        ready: Condvar::new(),
    });
    (
        FrameSender {
            slot: Arc::clone(&slot),
        },
        FrameReceiver { slot },
    )
}

impl<T> Clone for FrameSender<T> {
    fn clone(&self) -> Self {
        let mut guard = self
            .slot
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.senders += 1;
        Self {
            slot: Arc::clone(&self.slot),
        }
    }
}

impl<T> Drop for FrameSender<T> {
    fn drop(&mut self) {
        let mut guard = self
            .slot
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.senders = guard.senders.saturating_sub(1);
        if guard.senders == 0 {
            guard.closed = true;
            self.slot.ready.notify_all();
        }
    }
}

impl<T> FrameSender<T> {
    /// Publishes `value` into the latest-frame slot, returning any unconsumed older frame
    /// that was overwritten.
    pub(crate) fn push(&self, value: T) -> Option<T> {
        let mut guard = self
            .slot
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let replaced = guard.latest.replace(value);
        self.slot.ready.notify_one();
        replaced
    }

    /// Removes any unconsumed pending frame (e.g. when the game window closes).
    pub(crate) fn clear_pending(&self) -> Option<T> {
        let mut guard = self
            .slot
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.latest.take()
    }
}

impl<T> FrameReceiver<T> {
    /// Waits up to `timeout` for the latest frame to arrive, taking it from the slot.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<T, RecvTimeoutError> {
        let mut guard = self
            .slot
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(frame) = guard.latest.take() {
            return Ok(frame);
        }
        if guard.closed {
            return Err(RecvTimeoutError::Disconnected);
        }
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(RecvTimeoutError::Timeout);
            }
            let (next_guard, wait) = self
                .slot
                .ready
                .wait_timeout(guard, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            guard = next_guard;
            if let Some(frame) = guard.latest.take() {
                return Ok(frame);
            }
            if guard.closed {
                return Err(RecvTimeoutError::Disconnected);
            }
            if wait.timed_out() {
                return Err(RecvTimeoutError::Timeout);
            }
        }
    }
}

/// Non-destructive software pace guard: records timestamps only when a frame is actually
/// captured and published so skipped or invalid frames never burn a pace window.
#[derive(Debug, Default, Clone, Copy)]
struct PaceGuard {
    last_captured: Option<Instant>,
}

impl PaceGuard {
    fn due(&self, now: Instant, min_gap: Duration) -> bool {
        self.last_captured
            .is_none_or(|prev| now.saturating_duration_since(prev) >= min_gap)
    }

    fn note_captured(&mut self, now: Instant) {
        self.last_captured = Some(now);
    }
}

/// Left, top, width and height in a frame.
type Place = (u32, u32, u32, u32);

/// A window's client area in physical pixels, whatever DPI awareness the process runs
/// with: where it lies in the capture's frames (left, top, width, height), and its top
/// left corner on the desktop. A frame holds the window's visible frame (DWM's extended
/// frame bounds): the title bar above the client area and a border around it.
fn client_area(window: isize) -> Option<(Place, (i32, i32))> {
    use windows_sys::Win32::{
        Foundation::{POINT, RECT},
        Graphics::{
            Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
            Gdi::ClientToScreen,
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            WindowsAndMessaging::GetClientRect,
        },
    };
    let empty = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let (mut client, mut frame, mut origin) = (empty, empty, POINT { x: 0, y: 0 });
    // SAFETY: the rects and the point outlive the calls; the thread's awareness is restored.
    let ok = unsafe {
        let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let ok = GetClientRect(window as _, &raw mut client) != 0
            && ClientToScreen(window as _, &raw mut origin) != 0
            && DwmGetWindowAttribute(
                window as _,
                DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                (&raw mut frame).cast(),
                size_of::<RECT>() as u32,
            ) == 0;
        SetThreadDpiAwarenessContext(previous);
        ok
    };
    let offset = |a: i32, b: i32| u32::try_from(a - b).ok();
    if !ok {
        return None;
    }
    Some((
        (
            offset(origin.x, frame.left)?,
            offset(origin.y, frame.top)?,
            offset(client.right, client.left)?,
            offset(client.bottom, client.top)?,
        ),
        (origin.x, origin.y),
    ))
}

/// Whether a window is the one in front.
fn in_front(window: isize) -> bool {
    // SAFETY: the call takes nothing and returns a handle that is only compared.
    let front = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
    front as isize == window
}

/// The client area `(left, top, width, height)` of a window's frame, `frame_width` pixels
/// wide in RGBA, as RGB rows.
fn client_rgb(
    frame: &[u8],
    frame_width: u32,
    (left, top, width, height): (u32, u32, u32, u32),
) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
    for y in top..top + height {
        let row = (y * frame_width + left) as usize * 4;
        for pixel in frame[row..row + width as usize * 4].as_chunks::<4>().0 {
            rgb.extend_from_slice(&pixel[..3]);
        }
    }
    rgb
}

/// Shared GPU fallback state between the WGC capture callback and the watch thread.
/// Keeps the hot path lock-free (`AtomicBool`) while preserving the first error reason
/// whenever GPU capture or compute falls back to CPU.
#[derive(Clone, Default)]
pub struct GpuFallbackState {
    disabled: Arc<AtomicBool>,
    reason: Arc<Mutex<Option<String>>>,
}

impl GpuFallbackState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns whether GPU capture/compute has been disabled in favor of CPU fallback.
    pub fn is_disabled(&self) -> bool {
        self.disabled.load(Ordering::Relaxed)
    }

    /// Disables GPU capture/compute and records the first failure reason. Returns `true`
    /// if this call triggered the transition from GPU to CPU.
    pub fn disable(&self, reason: impl Into<String>) -> bool {
        let was_disabled = self.disabled.swap(true, Ordering::Relaxed);
        let mut slot = self.reason.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.is_none() {
            *slot = Some(reason.into());
        }
        !was_disabled
    }

    /// Re-enables GPU capture/compute when a fresh game capture session starts.
    pub fn reset(&self) {
        self.disabled.store(false, Ordering::Relaxed);
        *self.reason.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Returns the recorded fallback reason, if GPU was disabled.
    pub fn reason(&self) -> Option<String> {
        self.reason
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

struct Capture {
    frames: FrameSender<FrameEvent>,
    /// The game's window handle.
    window: isize,
    latest: LatestFrame,
    gpu_fallback: GpuFallbackState,
    multithread_device: Option<ID3D11Device>,
    pace: PaceGuard,
}

impl GraphicsCaptureApiHandler for Capture {
    type Flags = (
        FrameSender<FrameEvent>,
        isize,
        LatestFrame,
        GpuFallbackState,
    );
    type Error = CaptureError;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        let (frames, window, latest, gpu_fallback) = ctx.flags;
        // Clear any leftover resident frame and prior session fallback state.
        latest.clear();
        gpu_fallback.reset();
        let _ = frames.clear_pending();
        Ok(Self {
            frames,
            window,
            latest,
            gpu_fallback,
            multithread_device: None,
            pace: PaceGuard::default(),
        })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        _control: InternalCaptureControl,
    ) -> Result<(), Self::Error> {
        let now = Instant::now();
        if !self.pace.due(now, SOFTWARE_PACE_GUARD) {
            return Ok(());
        }

        let (width, height) = (frame.width(), frame.height());
        let client =
            client_area(self.window).filter(|&((l, t, w, h), _)| l + w <= width && t + h <= height);
        let (left, top, w, h) = client.map_or((0, 0, width, height), |(area, _)| area);
        if w == 0 || h == 0 {
            return Ok(());
        }
        let origin = client.map(|(_, origin)| origin);
        let front = in_front(self.window);

        if !self.gpu_fallback.is_disabled() {
            // GPU-only client crop copy: zero diff_cs dispatch and zero Map(D3D11_MAP_READ)
            // in the WGC callback so capture stays completely non-stalling at 60fps.
            let gpu_outcome: Result<Arc<GpuTex>, String> = (|| {
                // SAFETY: `frame` is live for the duration of `on_frame_arrived` and holds a
                // valid `ID3D11Texture2D` backed by `windows-capture`'s D3D11 device.
                let tex = unsafe { frame.as_raw_texture() };
                let device = unsafe { tex.GetDevice() }
                    .map_err(|e| format!("ID3D11Texture2D::GetDevice failed: {e}"))?;
                let context = unsafe { device.GetImmediateContext() }
                    .map_err(|e| format!("GetImmediateContext failed: {e}"))?;
                if self.multithread_device.as_ref() != Some(&device) {
                    enable_multithread_protection(&context);
                    self.multithread_device = Some(device.clone());
                }
                let mut dst = self.latest.acquire_write_slot(&device, &context, w, h)?;
                dst.copy_from(tex, (left, top, w, h));
                Ok(Arc::new(dst))
            })();

            match gpu_outcome {
                Ok(gpu_tex) => {
                    self.latest.publish(Arc::clone(&gpu_tex));
                    let replaced = self.frames.push(FrameEvent::Gpu {
                        origin,
                        in_front: front,
                        size: (w, h),
                        frame: GpuFrame(gpu_tex),
                    });
                    if let Some(FrameEvent::Gpu { frame: old, .. }) = replaced {
                        self.latest.recycle(old.into_inner());
                    }
                    self.pace.note_captured(now);
                    return Ok(());
                }
                Err(err) => {
                    self.latest.clear();
                    self.gpu_fallback
                        .disable(format!("capture gpu copy failed: {err}"));
                }
            }
        }

        // CPU fallback path when D3D11 capture or compute initialization fails.
        let mut buffer = frame.buffer()?;
        let pixels = buffer.as_nopadding_buffer()?;
        if let Some(image) = RgbImage::from_raw(w, h, client_rgb(pixels, width, (left, top, w, h)))
        {
            let _ = self.frames.push(FrameEvent::Cpu(Shot {
                image,
                origin,
                in_front: front,
            }));
            self.pace.note_captured(now);
        }
        Ok(())
    }
}

/// Whether a process's exe path is the game's.
fn is_game(path: &str) -> bool {
    path.rsplit('\\')
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case(GAME))
}

/// The path of a process's exe. The game runs as administrator, which denies
/// `Window::process_name`; the limited query is allowed.
fn process_path(pid: u32) -> Option<String> {
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
    };
    let mut buffer = [0u16; 1024];
    let mut len = buffer.len() as u32;
    // SAFETY: the handle is checked and closed; the buffer outlives the call and `len`
    // holds its size.
    let ok = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let ok = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            buffer.as_mut_ptr(),
            &raw mut len,
        );
        CloseHandle(process);
        ok
    };
    (ok != 0).then(|| String::from_utf16_lossy(&buffer[..len as usize]))
}

fn game_window() -> Option<Window> {
    Window::enumerate().ok()?.into_iter().find(|window| {
        window
            .process_id()
            .ok()
            .and_then(process_path)
            .is_some_and(|path| is_game(&path))
            && window.title().is_ok_and(|title| !title.is_empty())
    })
}

fn capture(
    window: Window,
    frames: FrameSender<FrameEvent>,
    latest: LatestFrame,
    gpu_fallback: GpuFallbackState,
) -> Result<CaptureControl<Capture, CaptureError>, String> {
    let settings = Settings::new(
        window,
        CursorCaptureSettings::WithoutCursor,
        DrawBorderSettings::WithoutBorder,
        SecondaryWindowSettings::Default,
        MinimumUpdateIntervalSettings::Custom(MIN_UPDATE_INTERVAL),
        DirtyRegionSettings::Default,
        ColorFormat::Rgba8,
        (frames, window.as_raw_hwnd() as isize, latest, gpu_fallback),
    );
    Capture::start_free_threaded(settings).map_err(|err| err.to_string())
}

/// Keeps Windows from running the app at efficiency speeds (`EcoQoS`) while its window is not
/// in front: the frames then take longer to read. Aoi's GPUI window was slowed so on
/// 2026-11-07, reading the same frames at 178% of a core against 147%.
fn run_at_full_speed() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
        ProcessPowerThrottling, SetProcessInformation,
    };
    // Controlled (the mask), and off (the state).
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    // SAFETY: the state outlives the call, which reads its size in bytes of it. A refusal
    // only leaves the reading slower.
    unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&raw const state).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
    }
}

/// Streams GPU-resident capture events of the game's window at up to 60fps while it is
/// open; the window is looked for again whenever it is gone. What happens to the window is
/// told through `tell`, and `latest` holds the GPU-resident frame for both `watch` and
/// on-demand MCP screenshot readback.
pub fn frames(
    latest: LatestFrame,
    gpu_fallback: GpuFallbackState,
    tell: impl Fn(Seen) + Send + 'static,
) -> FrameReceiver<FrameEvent> {
    let (sender, receiver) = frame_slot();
    thread::spawn(move || {
        run_at_full_speed();
        let mut session: Option<(Window, CaptureControl<Capture, CaptureError>)> = None;
        let mut failed = false;
        loop {
            if session
                .as_ref()
                .is_some_and(|(window, control)| !window.is_valid() || control.is_finished())
            {
                if let Some((_, control)) = session.take() {
                    let _ = control.stop();
                }
                let _ = sender.clear_pending();
                latest.clear();
                tell(Seen::Gone);
            }
            if session.is_none()
                && let Some(window) = game_window()
            {
                match capture(window, sender.clone(), latest.clone(), gpu_fallback.clone()) {
                    Ok(control) => {
                        session = Some((window, control));
                        failed = false;
                        tell(Seen::Found);
                    }
                    // Told once, tried again every look.
                    Err(message) if !failed => {
                        failed = true;
                        tell(Seen::Failed(message));
                    }
                    Err(_) => {}
                }
            }
            thread::sleep(LOOK_INTERVAL);
        }
    });
    receiver
}

#[cfg(test)]
mod tests {
    use std::{
        sync::mpsc::RecvTimeoutError,
        time::{Duration, Instant},
    };

    use super::{
        MIN_UPDATE_INTERVAL, PaceGuard, SOFTWARE_PACE_GUARD, client_rgb, frame_slot, is_game,
    };

    #[test]
    fn the_game_is_known_by_its_exe_name() {
        assert!(is_game(r"D:\Games\BlueArchive\BlueArchive.exe"));
        assert!(is_game(r"C:\Nexon\bluearchive.EXE"));
        assert!(!is_game(r"C:\Tools\BlueArchive.exe.bak"));
        assert!(!is_game(r"C:\Tools\NotBlueArchive.exe"));
    }

    #[test]
    fn the_client_area_is_cut_out_of_the_windows_frame() {
        // A frame 3 wide and 2 tall in RGBA, each pixel's channels its number.
        let frame: Vec<u8> = (0..6u8).flat_map(|n| [n, n, n, 255]).collect();
        assert_eq!(
            client_rgb(&frame, 3, (1, 0, 2, 2)),
            [1, 1, 1, 2, 2, 2, 4, 4, 4, 5, 5, 5],
            "the two right columns, without the alpha"
        );
    }

    #[test]
    fn latest_frame_starts_empty_and_reads_back_on_demand() {
        let latest = super::LatestFrame::new();
        assert_eq!(latest.dimensions(), None);
        assert_eq!(latest.snapshot_rgb().unwrap(), None);
        assert_eq!(latest.snapshot_rgba().unwrap(), None);
    }

    #[test]
    fn latest_frame_overwrite_slot_replaces_stale_frames_with_newest() {
        let (tx, rx) = frame_slot::<u32>();
        // Pushing while consumer is busy overwrites stale frames instead of dropping newest.
        assert_eq!(tx.push(1), None);
        assert_eq!(tx.push(2), Some(1));
        assert_eq!(tx.push(3), Some(2));
        assert_eq!(rx.recv_timeout(Duration::from_millis(50)), Ok(3));
        assert_eq!(
            rx.recv_timeout(Duration::from_millis(5)),
            Err(RecvTimeoutError::Timeout)
        );

        // Clearing pending frame drops stale work (e.g. on window close) and leaves slot empty.
        assert_eq!(tx.push(4), None);
        assert_eq!(tx.clear_pending(), Some(4));
        assert_eq!(
            rx.recv_timeout(Duration::from_millis(5)),
            Err(RecvTimeoutError::Timeout)
        );

        // Dropping the last sender disconnects the receiver.
        let tx2 = tx.clone();
        drop(tx);
        assert_eq!(tx2.push(5), None);
        drop(tx2);
        assert_eq!(rx.recv_timeout(Duration::from_millis(50)), Ok(5));
        assert_eq!(
            rx.recv_timeout(Duration::from_millis(50)),
            Err(RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn cadence_never_beat_drops_60hz_vsync_or_burns_window_on_skipped_frames() {
        assert!(
            SOFTWARE_PACE_GUARD < MIN_UPDATE_INTERVAL,
            "software guard must stay strictly below WGC MinimumUpdateInterval"
        );
        assert!(
            MIN_UPDATE_INTERVAL <= Duration::from_millis(13),
            "WGC MinimumUpdateInterval must leave jitter headroom below 16.67 ms 60Hz VSync"
        );
        let start = Instant::now();
        let mut pace = PaceGuard::default();
        // Simulated 60Hz VSync arrivals with realistic +/-2.5ms OS timer jitter.
        let arrivals_ms = [0u64, 14, 33, 48, 66, 81, 100, 115, 133];
        for &ms in &arrivals_ms {
            let now = start + Duration::from_millis(ms);
            assert!(
                pace.due(now, SOFTWARE_PACE_GUARD),
                "60Hz frame at {ms}ms must never beat-drop"
            );
            pace.note_captured(now);
        }

        // A frame that fails/skips before publishing does not call `note_captured`, so the
        // very next arrival is still accepted without burning a pace window.
        let next = start + Duration::from_millis(150);
        assert!(pace.due(next, SOFTWARE_PACE_GUARD));
        // Skip without calling `note_captured` -> 2ms later is still due.
        let retry = start + Duration::from_millis(152);
        assert!(pace.due(retry, SOFTWARE_PACE_GUARD));
        pace.note_captured(retry);
        // High-refresh burst 5ms later is capped.
        let burst = start + Duration::from_millis(157);
        assert!(!pace.due(burst, SOFTWARE_PACE_GUARD));
    }

    #[test]
    fn gpu_fallback_state_records_first_reason_and_resets_cleanly() {
        let state = super::GpuFallbackState::new();
        assert!(!state.is_disabled());
        assert_eq!(state.reason(), None);

        assert!(
            state.disable("capture gpu copy failed: device removed"),
            "first disable reports transition"
        );
        assert!(state.is_disabled());
        assert_eq!(
            state.reason().as_deref(),
            Some("capture gpu copy failed: device removed")
        );

        assert!(
            !state.disable("secondary error"),
            "subsequent disable preserves initial reason"
        );
        assert_eq!(
            state.reason().as_deref(),
            Some("capture gpu copy failed: device removed")
        );

        state.reset();
        assert!(!state.is_disabled());
        assert_eq!(state.reason(), None);
    }
}
