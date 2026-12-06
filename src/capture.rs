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
        atomic::{AtomicBool, AtomicU64, Ordering},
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

use crate::{
    gpu::{GpuTex, enable_multithread_protection},
    watch::{ACTIVE_INTERVAL, BACKGROUND_INTERVAL},
};

const GAME: &str = "BlueArchive.exe";
/// How often the game's window is looked for.
const LOOK_INTERVAL: Duration = Duration::from_secs(1);
/// WGC minimum update interval (~35.7 Hz OS ceiling): leaves > 5.3 ms of OS jitter headroom
/// below 30 Hz (every second 60 Hz VSync = 33.33 ms) so WGC skips odd 60 Hz frames without
/// beat-dropping to 15 fps, while `PaceGuard` caps delivered throughput strictly to <= 30 fps.
const MIN_UPDATE_INTERVAL: Duration = Duration::from_millis(28);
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

/// Notification delivered from the adaptive <= 30fps capture thread to the watch loop without
/// copying the full frame to CPU memory or stalling the WGC callback on `Map(D3D11_MAP_READ)`.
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
/// on demand without degrading the watch loop.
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
    /// Takes a pending frame immediately if one is already waiting, without blocking.
    pub(crate) fn try_take(&self) -> Option<T> {
        let mut guard = self
            .slot
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.latest.take()
    }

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

/// Shared lock-free capture pacing control read at the WGC frame arrival boundary.
///
/// The watch thread updates `target_interval_ms` from `AdaptivePacer`, while the UI and
/// watch threads control `paused`. The WGC callback checks both BEFORE calling `client_area`
/// or `CopySubresourceRegion`, so throttled and paused states skip both Win32 geometry
/// queries and GPU texture copies.
#[derive(Clone)]
pub struct CapturePace {
    paused: Arc<AtomicBool>,
    target_interval_ms: Arc<AtomicU64>,
}

impl CapturePace {
    pub fn new(paused: Arc<AtomicBool>, initial_interval: Duration) -> Self {
        Self {
            paused,
            target_interval_ms: Arc::new(AtomicU64::new(Self::clamp_ms(initial_interval))),
        }
    }

    fn clamp_ms(interval: Duration) -> u64 {
        let floor = ACTIVE_INTERVAL.as_millis() as u64;
        u64::try_from(interval.as_millis())
            .unwrap_or(u64::MAX)
            .max(floor)
    }

    /// Returns whether capture processing is currently paused.
    #[inline]
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// Updates the target minimum interval between captured frames (clamped >= `ACTIVE_INTERVAL`).
    #[inline]
    pub fn set_target_interval(&self, interval: Duration) {
        self.target_interval_ms
            .store(Self::clamp_ms(interval), Ordering::Relaxed);
    }

    /// Reads the current target minimum interval between captured frames.
    #[inline]
    pub fn target_interval(&self) -> Duration {
        Duration::from_millis(self.target_interval_ms.load(Ordering::Relaxed))
    }
}

/// Non-destructive, phase-preserving software pace guard enforced at the WGC callback
/// boundary before `client_area` and `CopySubresourceRegion`.
///
/// - Records timestamps only when a frame is actually captured and published so skipped or
///   invalid frames never burn a pace window.
/// - While `min_gap` stays unchanged, advances a phase-locked deadline by `min_gap` with a
///   small early-jitter tolerance (`<= 4ms`, capped to `min_gap / 4`) so 60 Hz VSync
///   callbacks delivered every ~33.33 ms (+/-2 ms OS jitter) hold steady ~29 fps instead of
///   beat-dropping to 15 fps, while long-run throughput stays strictly `<= 1 / min_gap`.
/// - When `min_gap` changes (e.g. waking immediately from a 180 ms/220 ms throttled state
///   back to the 34 ms active cap), evaluates due time from `last_captured + min_gap` so
///   rate increases take effect on the very next frame without waiting out the old deadline.
#[derive(Debug, Default, Clone, Copy)]
struct PaceGuard {
    last_captured: Option<Instant>,
    last_gap: Duration,
    next_due: Option<Instant>,
}

impl PaceGuard {
    #[inline]
    fn jitter_tolerance(min_gap: Duration) -> Duration {
        Duration::from_millis(4).min(min_gap / 4)
    }

    #[inline]
    fn deadline(&self, min_gap: Duration) -> Option<Instant> {
        let last = self.last_captured?;
        if min_gap == self.last_gap
            && let Some(due) = self.next_due
        {
            Some(due)
        } else {
            Some(last + min_gap)
        }
    }

    fn due(&self, now: Instant, min_gap: Duration) -> bool {
        let Some(deadline) = self.deadline(min_gap) else {
            return true;
        };
        now + Self::jitter_tolerance(min_gap) >= deadline
    }

    fn note_captured(&mut self, now: Instant, min_gap: Duration) {
        let next_due = if min_gap == self.last_gap
            && let Some(prev_due) = self.next_due
            && now <= prev_due + min_gap
        {
            prev_due + min_gap
        } else {
            now + min_gap
        };
        self.last_captured = Some(now);
        self.last_gap = min_gap;
        self.next_due = Some(next_due);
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
    pace_ctrl: CapturePace,
    multithread_device: Option<ID3D11Device>,
    pace: PaceGuard,
}

impl GraphicsCaptureApiHandler for Capture {
    type Flags = (
        FrameSender<FrameEvent>,
        isize,
        LatestFrame,
        GpuFallbackState,
        CapturePace,
    );
    type Error = CaptureError;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        let (frames, window, latest, gpu_fallback, pace_ctrl) = ctx.flags;
        // Clear any leftover resident frame and prior session fallback state.
        latest.clear();
        gpu_fallback.reset();
        let _ = frames.clear_pending();
        Ok(Self {
            frames,
            window,
            latest,
            gpu_fallback,
            pace_ctrl,
            multithread_device: None,
            pace: PaceGuard::default(),
        })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        _control: InternalCaptureControl,
    ) -> Result<(), Self::Error> {
        if self.pace_ctrl.is_paused() {
            return Ok(());
        }

        let now = Instant::now();
        let mut target_gap = self.pace_ctrl.target_interval();
        let mut foreground: Option<bool> = None;
        if target_gap >= BACKGROUND_INTERVAL {
            let front = in_front(self.window);
            foreground = Some(front);
            if front {
                // Game returned to the foreground: wake immediately to the active cap
                // instead of waiting out the rest of the background interval.
                target_gap = ACTIVE_INTERVAL;
            }
        }
        if !self.pace.due(now, target_gap) {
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
        let front = foreground.unwrap_or_else(|| in_front(self.window));

        if !self.gpu_fallback.is_disabled() {
            // GPU-only client crop copy: zero diff_cs dispatch and zero Map(D3D11_MAP_READ)
            // in the WGC callback so capture stays completely non-stalling.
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
                    self.pace.note_captured(now, target_gap);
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
            self.pace.note_captured(now, target_gap);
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
    pace_ctrl: CapturePace,
) -> Result<CaptureControl<Capture, CaptureError>, String> {
    let settings = Settings::new(
        window,
        CursorCaptureSettings::WithoutCursor,
        DrawBorderSettings::WithoutBorder,
        SecondaryWindowSettings::Default,
        MinimumUpdateIntervalSettings::Custom(MIN_UPDATE_INTERVAL),
        DirtyRegionSettings::Default,
        ColorFormat::Rgba8,
        (
            frames,
            window.as_raw_hwnd() as isize,
            latest,
            gpu_fallback,
            pace_ctrl,
        ),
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

/// Streams GPU-resident capture events of the game's window at an adaptive <= 30fps cadence
/// governed by `pace` while it is open; the window is looked for again whenever it is gone.
/// What happens to the window is told through `tell`, and `latest` holds the GPU-resident
/// frame for both `watch` and on-demand MCP screenshot readback.
pub fn frames(
    latest: LatestFrame,
    gpu_fallback: GpuFallbackState,
    pace: CapturePace,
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
                match capture(
                    window,
                    sender.clone(),
                    latest.clone(),
                    gpu_fallback.clone(),
                    pace.clone(),
                ) {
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
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc::RecvTimeoutError,
        },
        time::{Duration, Instant},
    };

    use super::{CapturePace, MIN_UPDATE_INTERVAL, PaceGuard, client_rgb, frame_slot, is_game};
    use crate::watch::{ACTIVE_INTERVAL, BACKGROUND_INTERVAL, OTHER_INTERVAL, STATIC_INTERVAL};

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

        // `try_take` drains a pending frame without blocking and returns `None` when empty.
        assert_eq!(rx.try_take(), None);
        assert_eq!(tx.push(9), None);
        assert_eq!(rx.try_take(), Some(9));
        assert_eq!(rx.try_take(), None);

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
    fn cadence_caps_active_rate_to_30fps_without_beat_dropping_or_burning_skipped_frames() {
        assert!(
            MIN_UPDATE_INTERVAL < ACTIVE_INTERVAL,
            "WGC MinimumUpdateInterval must stay below active interval to leave jitter headroom"
        );
        assert!(
            MIN_UPDATE_INTERVAL >= Duration::from_millis(25)
                && MIN_UPDATE_INTERVAL <= Duration::from_millis(30),
            "WGC MinimumUpdateInterval should sit in 25..=30ms so odd 60Hz VSync frames skip cleanly"
        );

        // 1. High-refresh (1000Hz) synthetic arrivals over 10s stay strictly <= 30fps.
        let start = Instant::now();
        let mut high_hz = PaceGuard::default();
        let mut accepted = 0u64;
        for ms in 0..10_000u64 {
            let now = start + Duration::from_millis(ms);
            if high_hz.due(now, ACTIVE_INTERVAL) {
                high_hz.note_captured(now, ACTIVE_INTERVAL);
                accepted += 1;
            }
        }
        assert!(
            accepted <= 300,
            "10s throughput {accepted} frames exceeded 30fps cap"
        );
        assert!(
            accepted >= 280,
            "10s throughput {accepted} frames dropped unexpectedly below 28fps"
        );

        // 2. Every-second 60Hz VSync arrivals (~33.33ms with +/-2ms OS jitter) over 3s
        //    hold ~29fps without beat-dropping to 15fps (45 frames).
        let mut pace = PaceGuard::default();
        let mut accepted_30hz = 0u64;
        for i in 0..90u64 {
            let nominal_ms = (i * 1000) / 30;
            let jittered_ms = match i % 3 {
                1 => nominal_ms.saturating_sub(2),
                2 => nominal_ms + 1,
                _ => nominal_ms,
            };
            let now = start + Duration::from_millis(jittered_ms);
            if pace.due(now, ACTIVE_INTERVAL) {
                pace.note_captured(now, ACTIVE_INTERVAL);
                accepted_30hz += 1;
            }
        }
        assert!(
            (84..=90).contains(&accepted_30hz),
            "3s of jittery 30Hz arrivals accepted {accepted_30hz} frames (expected ~29fps, no 15fps beat-drop)"
        );

        // 3. A frame that fails/skips before publishing does not call `note_captured`, so the
        //    very next arrival is still accepted without burning a pace window.
        let next = start + Duration::from_millis(3_100);
        assert!(pace.due(next, ACTIVE_INTERVAL));
        let retry = start + Duration::from_millis(3_102);
        assert!(pace.due(retry, ACTIVE_INTERVAL));
        pace.note_captured(retry, ACTIVE_INTERVAL);
        // Immediate burst 10ms later is rejected.
        assert!(!pace.due(start + Duration::from_millis(3_112), ACTIVE_INTERVAL));

        // 4. Slow throttled rate wakes immediately when target interval drops back to active.
        let mut wake = PaceGuard::default();
        wake.note_captured(start, OTHER_INTERVAL);
        // Still throttled at 50ms under OTHER_INTERVAL (180ms).
        assert!(!wake.due(start + Duration::from_millis(50), OTHER_INTERVAL));
        // Switching target back to ACTIVE_INTERVAL makes 34ms immediately due.
        assert!(wake.due(start + Duration::from_millis(34), ACTIVE_INTERVAL));
        // Switching from ACTIVE_INTERVAL to STATIC_INTERVAL throttles immediately.
        wake.note_captured(start + Duration::from_millis(34), ACTIVE_INTERVAL);
        assert!(!wake.due(start + Duration::from_millis(70), STATIC_INTERVAL));
        assert!(wake.due(start + Duration::from_millis(184), STATIC_INTERVAL));
    }

    #[test]
    fn capture_pace_clamps_active_floor_and_tracks_paused_flag() {
        let paused = Arc::new(AtomicBool::new(false));
        let pace = CapturePace::new(Arc::clone(&paused), Duration::from_millis(5));
        assert_eq!(
            pace.target_interval(),
            ACTIVE_INTERVAL,
            "initial interval below active cap must clamp to ACTIVE_INTERVAL"
        );
        assert!(!pace.is_paused());

        pace.set_target_interval(STATIC_INTERVAL);
        assert_eq!(pace.target_interval(), STATIC_INTERVAL);
        pace.set_target_interval(BACKGROUND_INTERVAL);
        assert_eq!(pace.target_interval(), BACKGROUND_INTERVAL);
        pace.set_target_interval(Duration::from_millis(1));
        assert_eq!(
            pace.target_interval(),
            ACTIVE_INTERVAL,
            "dynamic updates below active cap must clamp to ACTIVE_INTERVAL"
        );

        paused.store(true, Ordering::Relaxed);
        assert!(pace.is_paused());
        paused.store(false, Ordering::Relaxed);
        assert!(!pace.is_paused());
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
