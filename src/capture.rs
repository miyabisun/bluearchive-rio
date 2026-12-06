//! Capturing the game's window on Windows, where Blue Archive runs, the way Aoi
//! (bluearchive-aoi, its `watch::window`) does: Windows Graphics Capture of the window of
//! `BlueArchive.exe`, cut to the client area. The game is only looked at: nothing is sent
//! to it. A frame comes with where the client area lies on the desktop, for `overlay`.

use std::{
    sync::{
        Arc, Mutex, PoisonError,
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread,
    time::{Duration, Instant},
};

use image::RgbImage;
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

use crate::{gpu::GpuEngine, history::Reader};

const GAME: &str = "BlueArchive.exe";
/// How often the game's window is looked for.
const LOOK_INTERVAL: Duration = Duration::from_secs(1);
/// Target capture cadence (~60fps); static frames are skipped on the GPU in < 0.2 ms.
const INTERVAL: Duration = Duration::from_millis(16);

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
/// GPU compute is unavailable.
pub struct Shot {
    pub image: RgbImage,
    /// The screen's top left corner on the desktop, in physical pixels; `None` when
    /// Windows did not tell where the client area lies.
    pub origin: Option<(i32, i32)>,
    /// Whether the game's window is the one in front.
    pub in_front: bool,
}

/// Notification delivered from the 60fps capture thread to the watch loop without copying
/// the full frame to CPU memory.
pub enum FrameEvent {
    /// The GPU-resident texture updated with different pixels; inspect via `LatestFrame`.
    Changed {
        origin: Option<(i32, i32)>,
        in_front: bool,
        size: (u32, u32),
    },
    /// GPU diff confirmed the client pixels are identical to the previous frame; skip
    /// recognition and only update timers, pointer tracking, or overlay position.
    Unchanged {
        origin: Option<(i32, i32)>,
        in_front: bool,
        size: (u32, u32),
    },
    /// CPU fallback frame when hardware D3D11 compute initialization fails.
    Cpu(Shot),
}

/// Thread-safe handle to the latest GPU-resident game frame.
///
/// The capture loop keeps frames in VRAM with zero per-frame full-screen CPU readback.
/// Callers such as MCP screenshot tools can call `snapshot_rgb` or `snapshot_rgba` to read
/// back the latest frame on demand without degrading the 60fps watch loop.
#[derive(Clone, Default)]
pub struct LatestFrame {
    engine: Arc<Mutex<Option<GpuEngine>>>,
}

impl LatestFrame {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads back the latest GPU-resident client frame as an `RgbImage` on demand.
    /// Returns `Ok(None)` when no game frame is currently captured.
    pub fn snapshot_rgb(&self) -> Result<Option<RgbImage>, String> {
        let mut guard = self.engine.lock().unwrap_or_else(PoisonError::into_inner);
        match guard.as_mut() {
            Some(engine) => engine.readback_full_rgb(),
            None => Ok(None),
        }
    }

    /// Reads back the latest GPU-resident client frame as tightly packed RGBA8 bytes and
    /// `(width, height)` on demand (for PNG/JPEG encoding).
    pub fn snapshot_rgba(&self) -> Result<Option<(u32, u32, Vec<u8>)>, String> {
        let mut guard = self.engine.lock().unwrap_or_else(PoisonError::into_inner);
        match guard.as_mut() {
            Some(engine) => engine.readback_full_rgba(),
            None => Ok(None),
        }
    }

    /// Current client frame dimensions in VRAM, or `None` if no frame is resident.
    pub fn dimensions(&self) -> Option<(u32, u32)> {
        let guard = self.engine.lock().unwrap_or_else(PoisonError::into_inner);
        guard.as_ref().and_then(GpuEngine::frame_dimensions)
    }

    /// Runs `f` with exclusive access to the resident `GpuEngine`, if initialized.
    pub(crate) fn with_engine<R>(&self, f: impl FnOnce(&mut GpuEngine) -> R) -> Option<R> {
        let mut guard = self.engine.lock().unwrap_or_else(PoisonError::into_inner);
        guard.as_mut().map(f)
    }

    /// Releases transient GPU staging/scratch buffers and trims DXGI pools while paused/idle.
    pub(crate) fn trim_idle(&self) {
        let mut guard = self.engine.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(engine) = guard.as_mut() {
            engine.trim_scratch();
        }
    }

    /// Releases the resident GPU engine and its textures when the game window closes.
    pub(crate) fn clear(&self) {
        let mut guard = self.engine.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(mut engine) = guard.take() {
            engine.clear_frame();
        }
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

/// Tracks undelivered GPU pixel changes across `try_send` backpressure so a dropped
/// `FrameEvent::Changed` is retried as `Changed` on the next static frame.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct ChangeDelivery {
    pending: bool,
}

impl ChangeDelivery {
    /// Records whether the latest GPU diff detected pixel changes and returns whether the
    /// outgoing event must be `FrameEvent::Changed`.
    fn note_diff(&mut self, diff_changed: bool) -> bool {
        if diff_changed {
            self.pending = true;
        }
        self.pending
    }

    /// Clears the pending flag once a `FrameEvent::Changed` is accepted by the channel.
    fn note_send(&mut self, sent_changed: bool, delivered: bool) {
        if sent_changed && delivered {
            self.pending = false;
        }
    }
}

struct Capture {
    frames: SyncSender<FrameEvent>,
    /// The game's window handle.
    window: isize,
    reader: Arc<Reader>,
    latest: LatestFrame,
    gpu_disabled: bool,
    delivery: ChangeDelivery,
    taken: Option<Instant>,
}

impl GraphicsCaptureApiHandler for Capture {
    type Flags = (SyncSender<FrameEvent>, isize, Arc<Reader>, LatestFrame);
    type Error = CaptureError;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        let (frames, window, reader, latest) = ctx.flags;
        // Clear any leftover resident frame from a prior session so the first captured frame
        // always diffs as changed and arms delivery.
        latest.clear();
        Ok(Self {
            frames,
            window,
            reader,
            latest,
            gpu_disabled: false,
            delivery: ChangeDelivery::default(),
            taken: None,
        })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        _control: InternalCaptureControl,
    ) -> Result<(), Self::Error> {
        // Frames may come faster than asked: one not due is skipped before any copy.
        if self.taken.is_some_and(|taken| taken.elapsed() < INTERVAL) {
            return Ok(());
        }
        self.taken = Some(Instant::now());

        let (width, height) = (frame.width(), frame.height());
        let client =
            client_area(self.window).filter(|&((l, t, w, h), _)| l + w <= width && t + h <= height);
        let (left, top, w, h) = client.map_or((0, 0, width, height), |(area, _)| area);
        let origin = client.map(|(_, origin)| origin);
        let front = in_front(self.window);

        if !self.gpu_disabled {
            // Try locking the GPU engine without blocking WGC if the watch thread is busy.
            let Ok(mut guard) = self.latest.engine.try_lock() else {
                return Ok(());
            };
            // SAFETY: `frame` is live for the duration of `on_frame_arrived` and holds a
            // valid `ID3D11Texture2D` backed by `windows-capture`'s D3D11 device.
            let gpu_outcome: Result<bool, String> = (|| {
                let tex = unsafe { frame.as_raw_texture() };
                let device = unsafe { tex.GetDevice() }
                    .map_err(|e| format!("ID3D11Texture2D::GetDevice failed: {e}"))?;
                let needs_init = guard.as_ref().is_none_or(|e| !e.same_device(&device));
                if needs_init {
                    let context = unsafe { device.GetImmediateContext() }
                        .map_err(|e| format!("GetImmediateContext failed: {e}"))?;
                    *guard = Some(self.reader.gpu_on_device(device, context)?);
                }
                let engine = guard.as_mut().expect("initialized above");
                engine.ingest_texture(tex, (left, top, w, h))
            })();
            match gpu_outcome {
                Ok(diff_changed) => {
                    drop(guard);
                    let changed = self.delivery.note_diff(diff_changed);
                    let event = if changed {
                        FrameEvent::Changed {
                            origin,
                            in_front: front,
                            size: (w, h),
                        }
                    } else {
                        FrameEvent::Unchanged {
                            origin,
                            in_front: front,
                            size: (w, h),
                        }
                    };
                    let delivered = self.frames.try_send(event).is_ok();
                    self.delivery.note_send(changed, delivered);
                    return Ok(());
                }
                Err(_) => {
                    *guard = None;
                    self.gpu_disabled = true;
                    self.delivery = ChangeDelivery::default();
                }
            }
        }

        // CPU fallback path when D3D11 compute initialization fails.
        let mut buffer = frame.buffer()?;
        let pixels = buffer.as_nopadding_buffer()?;
        if let Some(image) = RgbImage::from_raw(w, h, client_rgb(pixels, width, (left, top, w, h)))
        {
            let _ = self.frames.try_send(FrameEvent::Cpu(Shot {
                image,
                origin,
                in_front: front,
            }));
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
    frames: SyncSender<FrameEvent>,
    reader: Arc<Reader>,
    latest: LatestFrame,
) -> Result<CaptureControl<Capture, CaptureError>, String> {
    let settings = Settings::new(
        window,
        CursorCaptureSettings::WithoutCursor,
        DrawBorderSettings::WithoutBorder,
        SecondaryWindowSettings::Default,
        MinimumUpdateIntervalSettings::Custom(INTERVAL),
        DirtyRegionSettings::Default,
        ColorFormat::Rgba8,
        (frames, window.as_raw_hwnd() as isize, reader, latest),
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
    reader: Arc<Reader>,
    latest: LatestFrame,
    tell: impl Fn(Seen) + Send + 'static,
) -> Receiver<FrameEvent> {
    let (sender, receiver) = sync_channel(1);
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
                latest.clear();
                tell(Seen::Gone);
            }
            if session.is_none()
                && let Some(window) = game_window()
            {
                match capture(window, sender.clone(), reader.clone(), latest.clone()) {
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
    use super::{client_rgb, is_game};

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
    fn dropped_changed_frame_is_retried_as_changed_on_subsequent_static_frames() {
        let mut delivery = super::ChangeDelivery::default();
        assert!(
            !delivery.note_diff(false),
            "initial static frame stays unchanged"
        );
        delivery.note_send(false, true);

        // GPU detected a change, but sync_channel(1) was full so try_send failed.
        assert!(delivery.note_diff(true));
        delivery.note_send(true, false);

        // Next frame is static on GPU, yet must still be emitted as Changed until delivered.
        assert!(
            delivery.note_diff(false),
            "retry change on first static frame"
        );
        delivery.note_send(true, false);
        assert!(
            delivery.note_diff(false),
            "keep retrying while channel stays full"
        );
        delivery.note_send(true, true);

        // Once delivered, subsequent static frames go back to Unchanged.
        assert!(
            !delivery.note_diff(false),
            "static frame after delivery is unchanged"
        );
        delivery.note_send(false, false);
        assert!(
            !delivery.note_diff(false),
            "dropped unchanged does not arm pending change"
        );
    }

    #[test]
    fn pending_change_delivers_over_full_sync_channel_once_drained() {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let mut delivery = super::ChangeDelivery::default();
        let mut emit = |diff_changed: bool| {
            let changed = delivery.note_diff(diff_changed);
            let event = if changed {
                super::FrameEvent::Changed {
                    origin: None,
                    in_front: true,
                    size: (1920, 1080),
                }
            } else {
                super::FrameEvent::Unchanged {
                    origin: None,
                    in_front: true,
                    size: (1920, 1080),
                }
            };
            let delivered = tx.try_send(event).is_ok();
            delivery.note_send(changed, delivered);
        };

        // Occupy the single channel slot with an Unchanged event.
        emit(false);
        // Screen transitions while channel is full -> try_send fails, pending stays armed.
        emit(true);
        // Watch thread drains the old Unchanged event.
        assert!(matches!(
            rx.recv().unwrap(),
            super::FrameEvent::Unchanged { .. }
        ));
        // Next capture frame is static, so GPU diff is false, but ChangeDelivery emits Changed.
        emit(false);
        assert!(matches!(
            rx.recv().unwrap(),
            super::FrameEvent::Changed { .. }
        ));
        // Following static frame is Unchanged again.
        emit(false);
        assert!(matches!(
            rx.recv().unwrap(),
            super::FrameEvent::Unchanged { .. }
        ));
    }
}
