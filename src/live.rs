//! Shared live observation state and on-demand screenshot capture for the running Rio app.
//!
//! The 60fps watch loop updates only lightweight metadata in `LiveObservation` without
//! copying frame buffers or encoding images. When an MCP tool requests a screenshot, this
//! module reads back the latest GPU-resident (or CPU fallback) frame on demand, optionally
//! composites the current overlay marks, encodes PNG/JPEG, and drops temporary buffers
//! immediately.

use std::{
    io::Cursor,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use image::{
    ImageFormat, RgbImage,
    codecs::jpeg::JpegEncoder,
    imageops::{self, FilterType},
};
use serde_json::{Value, json};

use crate::{
    formation::Tab,
    guide::{Mark, Shape, Way},
    opponent::Front,
    overlay,
    standby::Place,
    store::{Ground, Who},
    watch::{Choice, Opponent, Screen, Status},
};

/// Capture backend currently producing game frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureBackend {
    Gpu,
    Cpu,
}

impl CaptureBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gpu => "gpu",
            Self::Cpu => "cpu",
        }
    }
}

/// Per-second frame, diff-changed, and inspect statistics observed by the watch loop.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameRates {
    pub frames_per_sec: u64,
    pub diff_changed_per_sec: u64,
    pub inspect_per_sec: u64,
}

/// Tracks 1-second rolling rates of captured frames, GPU diff hits, and full inspections.
#[derive(Debug, Clone, Default)]
pub struct FrameRateTracker {
    window_start: Option<Instant>,
    window_frames: u64,
    window_diff_changed: u64,
    window_inspects: u64,
    last_rates: FrameRates,
    has_completed_window: bool,
}

impl FrameRateTracker {
    /// Records one frame at `now` and returns `Some(rates)` when a 1-second window rolls over.
    pub fn record(
        &mut self,
        now: Instant,
        diff_changed: bool,
        inspected: bool,
    ) -> Option<FrameRates> {
        let start = *self.window_start.get_or_insert(now);
        let elapsed = now.saturating_duration_since(start);
        let rolled = if elapsed >= Duration::from_secs(1) {
            let secs = elapsed.as_secs_f64();
            let scale = |count: u64| ((count as f64) / secs).round() as u64;
            let rates = FrameRates {
                frames_per_sec: scale(self.window_frames),
                diff_changed_per_sec: scale(self.window_diff_changed),
                inspect_per_sec: scale(self.window_inspects),
            };
            self.last_rates = rates;
            self.has_completed_window = true;
            self.window_start = Some(now);
            self.window_frames = 0;
            self.window_diff_changed = 0;
            self.window_inspects = 0;
            Some(rates)
        } else {
            None
        };
        self.window_frames = self.window_frames.saturating_add(1);
        if diff_changed {
            self.window_diff_changed = self.window_diff_changed.saturating_add(1);
        }
        if inspected {
            self.window_inspects = self.window_inspects.saturating_add(1);
        }
        rolled
    }

    /// Returns the most recently completed 1-second rates, or the in-progress counts before
    /// the first full second completes.
    pub fn current_rates(&self) -> FrameRates {
        if self.has_completed_window {
            self.last_rates
        } else {
            FrameRates {
                frames_per_sec: self.window_frames,
                diff_changed_per_sec: self.window_diff_changed,
                inspect_per_sec: self.window_inspects,
            }
        }
    }

    /// Resets window counters (e.g. when paused or the game window closes).
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Captured game window geometry and cadence metadata.
#[derive(Debug, Clone, Default)]
pub struct GameWindowState {
    pub found: bool,
    pub origin: Option<(i32, i32)>,
    pub size: Option<(u32, u32)>,
    pub in_front: bool,
    pub backend: Option<CaptureBackend>,
    pub gpu_adapter: Option<String>,
    pub gpu_fallback_reason: Option<String>,
    pub last_frame_epoch_ms: Option<u64>,
    pub last_frame_at: Option<Instant>,
    pub frame_count: u64,
    pub changed_frame_count: u64,
    pub inspect_count: u64,
    pub frame_stats: FrameRates,
}

/// Compact summary of a predicted defense behind the opponent's visible front.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LikelySummary {
    pub rest: [i64; 3],
    pub ground: Ground,
    pub attack_count: usize,
}

/// Privacy-safe summary of the latest recognized opponent (never stores raw name plates).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpponentSummary {
    pub front: Front,
    pub name_status: &'static str,
    pub likely: Vec<LikelySummary>,
}

impl OpponentSummary {
    pub fn from_opponent(opponent: &Opponent) -> Self {
        let name_status = match Who::of(opponent.name.as_ref()) {
            Who::Named(_) => "named",
            Who::Hidden => "hidden",
            Who::Untold => "untold",
        };
        let likely = opponent
            .counsel
            .likely
            .iter()
            .map(|entry| LikelySummary {
                rest: entry.rest,
                ground: entry.ground,
                attack_count: entry.attacks.len(),
            })
            .collect();
        Self {
            front: opponent.front,
            name_status,
            likely,
        }
    }
}

/// Currently chosen predicted defense and counter-attack formation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceSummary {
    pub front: Front,
    pub rest: [i64; 3],
    pub attack: Option<[i64; 6]>,
}

impl ChoiceSummary {
    pub fn from_choice(choice: &Choice) -> Self {
        Self {
            front: choice.front,
            rest: choice.rest,
            attack: choice.attack,
        }
    }
}

/// Diagnostic snapshot of the latest screen classifier pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecognitionDiagnostics {
    pub last_read_kind: &'static str,
    pub list_row_count: Option<usize>,
    pub ranking_row_count: Option<usize>,
    pub standby_turned: Option<bool>,
    pub standby_team: Option<[Place; 6]>,
    pub formation_tab: Option<Tab>,
    pub formation_placed: Option<[Option<i64>; 6]>,
    pub formation_visible_cards: Option<usize>,
    pub capture_error: Option<String>,
}

impl Default for RecognitionDiagnostics {
    fn default() -> Self {
        Self {
            last_read_kind: "none",
            list_row_count: None,
            ranking_row_count: None,
            standby_turned: None,
            standby_team: None,
            formation_tab: None,
            formation_placed: None,
            formation_visible_cards: None,
            capture_error: None,
        }
    }
}

/// Metadata reported by the watch loop on each captured game frame.
pub struct FrameObservation<'a> {
    pub origin: Option<(i32, i32)>,
    pub size: (u32, u32),
    pub in_front: bool,
    pub backend: CaptureBackend,
    pub frame_changed: bool,
    pub inspected: bool,
    pub now: Instant,
    pub screen: Option<Screen>,
    pub marks: &'a [Mark],
    pub overlay_visible: bool,
    pub diagnostics: Option<RecognitionDiagnostics>,
}

/// Shared runtime observation snapshot updated by `watch` and `ui`, read by MCP tools.
#[derive(Debug, Clone)]
pub struct LiveObservation {
    pub status: Status,
    pub paused: bool,
    pub window: GameWindowState,
    pub screen: Option<Screen>,
    pub opponent: Option<OpponentSummary>,
    pub choice: Option<ChoiceSummary>,
    pub marks: Vec<Mark>,
    pub overlay_visible: bool,
    pub diagnostics: RecognitionDiagnostics,
    pub rio_window_hwnd: Option<isize>,
}

impl Default for LiveObservation {
    fn default() -> Self {
        Self {
            status: Status::NoGame,
            paused: false,
            window: GameWindowState::default(),
            screen: None,
            opponent: None,
            choice: None,
            marks: Vec::new(),
            overlay_visible: false,
            diagnostics: RecognitionDiagnostics::default(),
            rio_window_hwnd: None,
        }
    }
}

/// Injectable game frame provider for tests and cross-platform harnesses.
pub trait FrameSource: Send + Sync {
    fn capture_game(&self) -> Result<Option<RgbImage>, String>;
    fn has_frame(&self) -> bool;
}

/// Failure modes when capturing Rio's own GPUI window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowCaptureError {
    Unavailable(String),
    Unsupported(String),
    Failed(String),
}

impl WindowCaptureError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unavailable(_) => "window_unavailable",
            Self::Unsupported(_) => "unsupported_platform",
            Self::Failed(_) => "window_capture_failed",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Unavailable(msg) | Self::Unsupported(msg) | Self::Failed(msg) => msg,
        }
    }
}

/// Injectable Rio window capturer for tests and platform abstraction.
pub trait WindowSource: Send + Sync {
    fn capture_window(&self, hwnd: Option<isize>) -> Result<RgbImage, WindowCaptureError>;
}

/// Thread-safe handle shared between `watch`, `app`, `ui`, and the local HTTP MCP server.
#[derive(Clone, Default)]
pub struct LiveState {
    observation: Arc<Mutex<LiveObservation>>,
    rate_tracker: Arc<Mutex<FrameRateTracker>>,
    #[cfg(windows)]
    gpu_frame: Arc<Mutex<Option<crate::capture::LatestFrame>>>,
    cpu_frame: Arc<Mutex<Option<Arc<RgbImage>>>>,
    custom_frame: Option<Arc<dyn FrameSource>>,
    custom_window: Option<Arc<dyn WindowSource>>,
}

impl LiveState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Overrides the game frame source (used by tests to avoid live WGC/GPU capture).
    #[must_use]
    pub fn with_frame_source(mut self, source: Arc<dyn FrameSource>) -> Self {
        self.custom_frame = Some(source);
        self
    }

    /// Overrides the Rio window capturer (used by tests to simulate `"window"` screenshots).
    #[must_use]
    pub fn with_window_source(mut self, source: Arc<dyn WindowSource>) -> Self {
        self.custom_window = Some(source);
        self
    }

    /// Returns a cloned snapshot of the current observation metadata.
    pub fn snapshot(&self) -> LiveObservation {
        self.observation
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Mutates the shared observation under its lock (for tests and state transitions).
    pub fn update(&self, f: impl FnOnce(&mut LiveObservation)) {
        let mut obs = self
            .observation
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        f(&mut obs);
    }

    /// Attaches the active GPU-resident capture handle for on-demand frame readback.
    #[cfg(windows)]
    pub fn attach_gpu_frame(&self, latest: crate::capture::LatestFrame) {
        *self
            .gpu_frame
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(latest);
    }

    /// Stores or clears the latest CPU fallback frame (`Arc` swap, zero pixel copy).
    pub fn set_cpu_frame(&self, frame: Option<Arc<RgbImage>>) {
        *self
            .cpu_frame
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = frame;
    }

    /// Records the native `HWND` of Rio's GPUI window while open, or `None` when closed.
    pub fn set_rio_window_hwnd(&self, hwnd: Option<isize>) {
        self.update(|obs| obs.rio_window_hwnd = hwnd);
    }

    /// Updates paused flag and status immediately when toggled from the UI.
    pub fn set_paused(&self, paused: bool) {
        self.update(|obs| {
            obs.paused = paused;
            if paused {
                obs.status = Status::Paused;
                obs.overlay_visible = false;
                obs.marks.clear();
            } else if obs.status == Status::Paused {
                obs.status = Status::NoGame;
            }
        });
    }

    /// Updates the user's chosen defense prediction and counter-attack formation.
    pub fn set_choice(&self, choice: Option<&Choice>) {
        let summary = choice.map(ChoiceSummary::from_choice);
        self.update(|obs| obs.choice = summary);
    }

    /// Updates the latest recognized opponent summary.
    pub fn set_opponent(&self, opponent: Option<&Opponent>) {
        let summary = opponent.map(OpponentSummary::from_opponent);
        self.update(|obs| obs.opponent = summary);
    }

    /// Records that `BlueArchive.exe` was found by the capture watcher.
    pub fn note_window_found(&self) {
        self.update(|obs| {
            obs.window.found = true;
            obs.diagnostics.capture_error = None;
        });
    }

    /// Records the D3D11 adapter name and optional CPU fallback reason without wiping
    /// an already-known adapter name when `adapter` is `None`.
    pub fn set_gpu_backend_info(&self, adapter: Option<String>, fallback_reason: Option<String>) {
        self.update(|obs| {
            if let Some(name) = adapter {
                obs.window.gpu_adapter = Some(name);
            }
            obs.window.gpu_fallback_reason = fallback_reason;
        });
    }

    /// Records that `BlueArchive.exe` closed and drops any retained CPU fallback frame.
    pub fn note_window_gone(&self) {
        self.set_cpu_frame(None);
        self.rate_tracker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .reset();
        self.update(|obs| {
            obs.window.found = false;
            obs.window.origin = None;
            obs.window.size = None;
            obs.window.in_front = false;
            obs.window.gpu_adapter = None;
            obs.window.gpu_fallback_reason = None;
            obs.window.frame_stats = FrameRates::default();
            obs.screen = None;
            obs.overlay_visible = false;
            obs.marks.clear();
            obs.diagnostics.capture_error = None;
            if !obs.paused {
                obs.status = Status::NoGame;
            }
        });
    }

    /// Records a capture error reported by the window watcher.
    pub fn note_capture_error(&self, error: Option<String>) {
        self.update(|obs| {
            obs.diagnostics.capture_error = error;
        });
    }

    /// Updates state on a watch-loop timeout or paused tick.
    pub fn note_idle_or_paused(&self, status: Status, paused: bool) {
        self.rate_tracker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .reset();
        self.update(|obs| {
            obs.paused = paused;
            obs.overlay_visible = false;
            obs.marks.clear();
            obs.window.frame_stats = FrameRates::default();
            if !paused {
                obs.window.found = false;
                obs.window.in_front = false;
                obs.screen = None;
            }
            obs.status = status;
        });
    }

    /// Records lightweight metadata from one 60fps watch-loop frame and returns
    /// `Some(FrameRates)` whenever a 1-second stats window rolls over.
    /// Avoids allocations on unchanged frames by reusing existing `marks` and `diagnostics`.
    pub fn record_frame(&self, frame: FrameObservation<'_>) -> Option<FrameRates> {
        let epoch_ms = now_epoch_ms();
        let (rolled, current_rates) = {
            let mut tracker = self
                .rate_tracker
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let rolled = tracker.record(frame.now, frame.frame_changed, frame.inspected);
            (rolled, tracker.current_rates())
        };
        let mut obs = self
            .observation
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        obs.paused = false;
        obs.status = Status::Watching(frame.screen);
        obs.window.found = true;
        obs.window.origin = frame.origin;
        obs.window.size = Some(frame.size);
        obs.window.in_front = frame.in_front;
        obs.window.backend = Some(frame.backend);
        obs.window.last_frame_epoch_ms = Some(epoch_ms);
        obs.window.last_frame_at = Some(frame.now);
        obs.window.frame_count = obs.window.frame_count.saturating_add(1);
        if frame.frame_changed {
            obs.window.changed_frame_count = obs.window.changed_frame_count.saturating_add(1);
        }
        if frame.inspected {
            obs.window.inspect_count = obs.window.inspect_count.saturating_add(1);
        }
        obs.window.frame_stats = current_rates;
        obs.screen = frame.screen;
        obs.overlay_visible = frame.overlay_visible;
        if obs.marks.as_slice() != frame.marks {
            obs.marks.clear();
            obs.marks.extend_from_slice(frame.marks);
        }
        if let Some(mut diag) = frame.diagnostics {
            diag.capture_error = obs.diagnostics.capture_error.take();
            obs.diagnostics = diag;
        }
        rolled
    }

    /// Returns whether a game frame is currently available for on-demand readback without
    /// triggering any GPU readback.
    pub fn has_game_frame(&self) -> bool {
        if let Some(custom) = &self.custom_frame {
            return custom.has_frame();
        }
        #[cfg(windows)]
        {
            let has_gpu = self
                .gpu_frame
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                .is_some_and(|latest| latest.dimensions().is_some());
            if has_gpu {
                return true;
            }
        }
        self.cpu_frame
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    /// Reads back the latest game frame on demand (GPU VRAM or CPU fallback).
    pub fn capture_game_frame(&self) -> Result<Option<RgbImage>, String> {
        if let Some(custom) = &self.custom_frame {
            return custom.capture_game();
        }
        #[cfg(windows)]
        {
            let gpu_handle = self
                .gpu_frame
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let Some(latest) = gpu_handle
                && let Some(img) = latest.snapshot_rgb()?
            {
                return Ok(Some(img));
            }
        }
        let cpu = self
            .cpu_frame
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        Ok(cpu.map(|img| (*img).clone()))
    }

    /// Captures Rio's own GPUI window as an `RgbImage`.
    pub fn capture_rio_window(&self) -> Result<RgbImage, WindowCaptureError> {
        let hwnd = self.snapshot().rio_window_hwnd;
        if let Some(custom) = &self.custom_window {
            return custom.capture_window(hwnd);
        }
        platform_window::capture_window(hwnd)
    }

    /// Serializes the current live observation into a structured JSON object for MCP tools.
    pub fn state_json(&self) -> Value {
        let obs = self.snapshot();
        let frame_available = self.has_game_frame();
        let rio_window_available = if self.custom_window.is_some() {
            true
        } else {
            platform_window::is_window_available(obs.rio_window_hwnd)
        };
        observation_to_json(&obs, frame_available, rio_window_available)
    }
}

/// Target surface to capture in `capture_screenshot`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenshotTarget {
    Game,
    Overlay,
    Window,
}

impl ScreenshotTarget {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "game" => Some(Self::Game),
            "overlay" => Some(Self::Overlay),
            "window" => Some(Self::Window),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Game => "game",
            Self::Overlay => "overlay",
            Self::Window => "window",
        }
    }
}

/// Output encoding format for screenshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageOutputFormat {
    Png,
    Jpeg,
}

impl ImageOutputFormat {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "png" => Some(Self::Png),
            "jpeg" => Some(Self::Jpeg),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
        }
    }

    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
        }
    }
}

/// Encoded image payload and dimensions.
pub struct EncodedImage {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub original_width: u32,
    pub original_height: u32,
    pub format: ImageOutputFormat,
}

/// Alpha-composites `overlay::draw(marks, w, h)` over `base` without mutating `base`.
/// When `marks` is empty, skips overlay rasterization and returns a copy of `base`.
pub fn composite_overlay(base: &RgbImage, marks: &[Mark]) -> RgbImage {
    if marks.is_empty() {
        return base.clone();
    }
    let (w, h) = base.dimensions();
    let overlay_rgba = overlay::draw(marks, w, h);
    let mut out = base.clone();
    for (dst, src) in out
        .as_mut()
        .as_chunks_mut::<3>()
        .0
        .iter_mut()
        .zip(overlay_rgba.as_raw().as_chunks::<4>().0.iter())
    {
        let sa = u32::from(src[3]);
        if sa == 0 {
            continue;
        }
        if sa == 255 {
            dst[0] = src[0];
            dst[1] = src[1];
            dst[2] = src[2];
            continue;
        }
        let inv = 255 - sa;
        dst[0] = ((u32::from(src[0]) * sa + u32::from(dst[0]) * inv + 127) / 255) as u8;
        dst[1] = ((u32::from(src[1]) * sa + u32::from(dst[1]) * inv + 127) / 255) as u8;
        dst[2] = ((u32::from(src[2]) * sa + u32::from(dst[2]) * inv + 127) / 255) as u8;
    }
    out
}

/// Optionally downscales `image` to `max_width` (preserving aspect ratio) and encodes it
/// to PNG or JPEG, releasing the uncompressed pixel buffer before returning.
pub fn encode_image(
    image: RgbImage,
    format: ImageOutputFormat,
    max_width: Option<u32>,
) -> Result<EncodedImage, String> {
    let (original_width, original_height) = image.dimensions();
    let image = match max_width {
        Some(limit) if original_width > limit && limit > 0 => {
            let new_height = ((u64::from(original_height) * u64::from(limit))
                / u64::from(original_width))
            .max(1) as u32;
            imageops::resize(&image, limit, new_height, FilterType::Triangle)
        }
        _ => image,
    };
    let (width, height) = image.dimensions();
    let mut bytes = Vec::new();
    match format {
        ImageOutputFormat::Png => {
            image
                .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
                .map_err(|err| format!("PNG エンコードに失敗しました: {err}"))?;
        }
        ImageOutputFormat::Jpeg => {
            let mut encoder = JpegEncoder::new_with_quality(&mut bytes, 85);
            encoder
                .encode(
                    image.as_raw(),
                    width,
                    height,
                    image::ExtendedColorType::Rgb8,
                )
                .map_err(|err| format!("JPEG エンコードに失敗しました: {err}"))?;
        }
    }
    drop(image);
    Ok(EncodedImage {
        bytes,
        width,
        height,
        original_width,
        original_height,
        format,
    })
}

/// Default directory outside the repository for `"file"` screenshot outputs.
pub fn default_screenshot_dir() -> PathBuf {
    std::env::temp_dir().join("bluearchive-rio-mcp")
}

/// Writes encoded screenshot bytes under `dir` using a fixed safe generated filename.
/// Caller-controlled path segments are never accepted, preventing path traversal.
pub fn save_temp_screenshot(
    dir: &Path,
    target: ScreenshotTarget,
    format: ImageOutputFormat,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    std::fs::create_dir_all(dir)
        .map_err(|err| format!("一時フォルダを作成できません ({}): {err}", dir.display()))?;
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let filename = format!(
        "rio-{}-{}-{}-{seq}.{}",
        target.as_str(),
        now_epoch_ms(),
        std::process::id(),
        format.extension()
    );
    let path = dir.join(filename);
    std::fs::write(&path, bytes).map_err(|err| {
        format!(
            "スクリーンショットを保存できません ({}): {err}",
            path.display()
        )
    })?;
    Ok(path)
}

/// Encodes `input` using standard RFC 4648 base64 (`+`, `/`, `=` padding).
pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let (chunks, remainder) = input.as_chunks::<3>();
    for chunk in chunks {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push(TABLE[(n & 0x3f) as usize] as char);
    }
    match remainder {
        [a] => {
            let n = u32::from(*a) << 16;
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push('=');
            out.push('=');
        }
        [a, b] => {
            let n = (u32::from(*a) << 16) | (u32::from(*b) << 8);
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

/// Current wall-clock timestamp in milliseconds since Unix epoch.
pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Formats a `Status` variant into `(kind, optional_error_detail)`.
pub fn status_label(status: &Status) -> (&'static str, Option<&str>) {
    match status {
        Status::NoGame => ("no_game", None),
        Status::Watching(_) => ("watching", None),
        Status::Paused => ("paused", None),
        Status::Failed(detail) => ("failed", Some(detail.as_str())),
    }
}

/// Formats a `Screen` into a JSON object (`kind` and `record_kept`).
pub fn screen_json(screen: Option<Screen>) -> Value {
    match screen {
        None => json!({ "kind": Value::Null, "record_kept": Value::Null }),
        Some(Screen::Record { kept }) => json!({ "kind": "record", "record_kept": kept }),
        Some(Screen::List) => json!({ "kind": "list", "record_kept": Value::Null }),
        Some(Screen::Opponent) => json!({ "kind": "opponent", "record_kept": Value::Null }),
        Some(Screen::Formation) => json!({ "kind": "formation", "record_kept": Value::Null }),
        Some(Screen::Standby) => json!({ "kind": "standby", "record_kept": Value::Null }),
        Some(Screen::Ranking) => json!({ "kind": "ranking", "record_kept": Value::Null }),
    }
}

pub(crate) fn student_json(id: i64) -> Value {
    let name = crate::cached_students()
        .iter()
        .find(|s| s.id == id)
        .map(|s| s.name.as_str());
    json!({
        "id": id,
        "name": name,
    })
}

pub(crate) fn front_json(front: Front) -> Value {
    json!({
        "d1": student_json(front.first),
        "specials": [
            student_json(front.specials[0]),
            student_json(front.specials[1]),
        ],
    })
}

pub(crate) fn ground_str(ground: Ground) -> &'static str {
    match ground {
        Ground::Again => "again",
        Ground::Theirs => "theirs",
        Ground::Registered => "registered",
        Ground::Trend => "trend",
        Ground::Before => "before",
        Ground::Sheet => "sheet",
    }
}

fn shape_str(shape: Shape) -> &'static str {
    match shape {
        Shape::Rounded => "rounded",
        Shape::Slanted => "slanted",
    }
}

fn way_str(way: Way) -> &'static str {
    match way {
        Way::Up => "up",
        Way::Down => "down",
        Way::Either => "either",
    }
}

fn mark_json(mark: &Mark) -> Value {
    match *mark {
        Mark::Guess {
            student,
            middle,
            side,
        } => json!({
            "kind": "guess",
            "student": student_json(student),
            "middle": [middle.0, middle.1],
            "side": side,
        }),
        Mark::Pick(area, shape) => json!({
            "kind": "pick",
            "area": [area.0, area.1, area.2, area.3],
            "shape": shape_str(shape),
        }),
        Mark::Drop(area, shape) => json!({
            "kind": "drop",
            "area": [area.0, area.1, area.2, area.3],
            "shape": shape_str(shape),
        }),
        Mark::Seek {
            student,
            way,
            middle,
        } => json!({
            "kind": "seek",
            "student": student_json(student),
            "way": way_str(way),
            "middle": [middle.0, middle.1],
        }),
        Mark::Rows { rows, middle } => json!({
            "kind": "rows",
            "rows": rows,
            "middle": [middle.0, middle.1],
        }),
        Mark::Say { words, at, tall } => json!({
            "kind": "say",
            "words": words.name(),
            "text": words.text(),
            "at": [at.0, at.1],
            "tall": tall,
        }),
        Mark::Note {
            words,
            middle,
            tall,
        } => json!({
            "kind": "note",
            "words": words.name(),
            "text": words.text(),
            "middle": [middle.0, middle.1],
            "tall": tall,
        }),
        Mark::Swap(left, right) => json!({
            "kind": "swap",
            "left": [left.0, left.1, left.2, left.3],
            "right": [right.0, right.1, right.2, right.3],
        }),
        Mark::Progress {
            done,
            total,
            at,
            tall,
        } => json!({
            "kind": "progress",
            "done": done,
            "total": total,
            "at": [at.0, at.1],
            "tall": tall,
        }),
    }
}

fn place_json(place: Place) -> Value {
    match place {
        Place::Student(id) => json!({ "state": "student", "student": student_json(id) }),
        Place::Empty => json!({ "state": "empty" }),
        Place::Untold => json!({ "state": "untold" }),
    }
}

fn observation_to_json(
    obs: &LiveObservation,
    frame_available: bool,
    rio_window_available: bool,
) -> Value {
    let (status_str, status_detail) = status_label(&obs.status);
    let frame_age_ms = obs
        .window
        .last_frame_at
        .map(|t| t.elapsed().as_millis() as u64);
    let origin = obs.window.origin.map(|(x, y)| json!({ "x": x, "y": y }));
    let size = obs
        .window
        .size
        .map(|(width, height)| json!({ "width": width, "height": height }));
    let opponent = obs.opponent.as_ref().map(|opp| {
        let likely: Vec<Value> = opp
            .likely
            .iter()
            .map(|entry| {
                json!({
                    "rest": entry.rest.map(student_json),
                    "ground": ground_str(entry.ground),
                    "attack_count": entry.attack_count,
                })
            })
            .collect();
        json!({
            "front": front_json(opp.front),
            "name_status": opp.name_status,
            "likely_count": likely.len(),
            "likely": likely,
        })
    });
    let choice = obs.choice.as_ref().map(|c| {
        json!({
            "front": front_json(c.front),
            "rest": c.rest.map(student_json),
            "attack": c.attack.map(|team| team.map(student_json)),
        })
    });
    let marks: Vec<Value> = obs.marks.iter().map(mark_json).collect();
    let formation_tab = obs.diagnostics.formation_tab.map(|tab| match tab {
        Tab::Striker => "striker",
        Tab::Special => "special",
    });
    let formation_placed = obs
        .diagnostics
        .formation_placed
        .map(|placed| placed.map(|slot| slot.map(student_json)));
    let standby_team = obs
        .diagnostics
        .standby_team
        .map(|team| team.map(place_json));
    json!({
        "app": {
            "name": "bluearchive-rio",
            "version": crate::app::VERSION,
            "rio_window_available": rio_window_available,
        },
        "status": status_str,
        "status_detail": status_detail,
        "paused": obs.paused,
        "game_window": {
            "found": obs.window.found,
            "origin": origin,
            "size": size,
            "in_front": obs.window.in_front,
            "backend": obs.window.backend.map(CaptureBackend::as_str),
            "gpu_adapter": obs.window.gpu_adapter,
            "gpu_fallback_reason": obs.window.gpu_fallback_reason,
            "frame_available": frame_available,
            "last_frame_epoch_ms": obs.window.last_frame_epoch_ms,
            "frame_age_ms": frame_age_ms,
            "frame_count": obs.window.frame_count,
            "changed_frame_count": obs.window.changed_frame_count,
            "inspect_count": obs.window.inspect_count,
            "frame_stats": {
                "frames_per_sec": obs.window.frame_stats.frames_per_sec,
                "diff_changed_per_sec": obs.window.frame_stats.diff_changed_per_sec,
                "inspect_per_sec": obs.window.frame_stats.inspect_per_sec,
            },
        },
        "screen": screen_json(obs.screen),
        "opponent": opponent,
        "choice": choice,
        "overlay": {
            "visible": obs.overlay_visible,
            "mark_count": marks.len(),
            "marks": marks,
        },
        "diagnostics": {
            "last_read_kind": obs.diagnostics.last_read_kind,
            "list_row_count": obs.diagnostics.list_row_count,
            "ranking_row_count": obs.diagnostics.ranking_row_count,
            "standby_turned": obs.diagnostics.standby_turned,
            "standby_team": standby_team,
            "formation_tab": formation_tab,
            "formation_placed": formation_placed,
            "formation_visible_cards": obs.diagnostics.formation_visible_cards,
            "capture_error": obs.diagnostics.capture_error,
        },
    })
}

#[cfg(windows)]
mod platform_window {
    use std::ptr::null_mut;

    use image::RgbImage;
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM, RECT},
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
            DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP, HDC, HGDIOBJ, RGBQUAD,
            ReleaseDC, SelectObject,
        },
        Storage::Xps::PrintWindow,
        System::Threading::GetCurrentProcessId,
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                SetThreadDpiAwarenessContext,
            },
            WindowsAndMessaging::{
                EnumWindows, GWL_EXSTYLE, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId,
                IsIconic, IsWindow, IsWindowVisible, PW_RENDERFULLCONTENT, WS_EX_TOOLWINDOW,
                WS_EX_TRANSPARENT,
            },
        },
    };

    use super::WindowCaptureError;

    struct DpiGuard(DPI_AWARENESS_CONTEXT);

    impl DpiGuard {
        fn enter() -> Self {
            // SAFETY: restores the thread's previous DPI awareness context on drop.
            let prev =
                unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
            Self(prev)
        }
    }

    impl Drop for DpiGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was returned by `SetThreadDpiAwarenessContext`.
                unsafe { SetThreadDpiAwarenessContext(self.0) };
            }
        }
    }

    struct ScreenDc(HDC);

    impl Drop for ScreenDc {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` came from `GetDC(null_mut())`.
                unsafe { ReleaseDC(null_mut(), self.0) };
            }
        }
    }

    struct MemDc(HDC);

    impl Drop for MemDc {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` came from `CreateCompatibleDC`.
                unsafe { DeleteDC(self.0) };
            }
        }
    }

    struct SelectedDib {
        dc: HDC,
        bitmap: HBITMAP,
        previous: HGDIOBJ,
    }

    impl Drop for SelectedDib {
        fn drop(&mut self) {
            // SAFETY: restores the original object before deleting the DIBSection.
            unsafe {
                if !self.previous.is_null() {
                    SelectObject(self.dc, self.previous);
                }
                if !self.bitmap.is_null() {
                    DeleteObject(self.bitmap);
                }
            }
        }
    }

    struct SearchCtx {
        pid: u32,
        found: HWND,
    }

    unsafe extern "system" fn enum_own_window(hwnd: HWND, lparam: LPARAM) -> i32 {
        // SAFETY: `lparam` points to `SearchCtx` on the caller's stack for the duration of
        // `EnumWindows`.
        let ctx = unsafe { &mut *(lparam as *mut SearchCtx) };
        let mut pid = 0u32;
        // SAFETY: querying window metadata on an enumerated HWND.
        unsafe {
            GetWindowThreadProcessId(hwnd, &raw mut pid);
            if pid != ctx.pid || IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if (ex_style & (WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT)) != 0 {
                return 1;
            }
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if GetWindowRect(hwnd, &raw mut rect) == 0
                || rect.right <= rect.left
                || rect.bottom <= rect.top
            {
                return 1;
            }
        }
        ctx.found = hwnd;
        0
    }

    fn resolve_hwnd(recorded: Option<isize>) -> Option<HWND> {
        if let Some(raw) = recorded
            && raw != 0
        {
            let hwnd = raw as HWND;
            // SAFETY: `IsWindow` validates an arbitrary window handle safely.
            if unsafe { IsWindow(hwnd) } != 0 {
                return Some(hwnd);
            }
        }
        // SAFETY: enumerates top-level windows to locate this process's visible main window.
        let pid = unsafe { GetCurrentProcessId() };
        let mut ctx = SearchCtx {
            pid,
            found: null_mut(),
        };
        unsafe {
            EnumWindows(Some(enum_own_window), (&raw mut ctx) as LPARAM);
        }
        (!ctx.found.is_null()).then_some(ctx.found)
    }

    pub fn is_window_available(recorded: Option<isize>) -> bool {
        let Some(hwnd) = resolve_hwnd(recorded) else {
            return false;
        };
        // SAFETY: `hwnd` passed `IsWindow` above.
        unsafe { IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 }
    }

    pub fn capture_window(recorded: Option<isize>) -> Result<RgbImage, WindowCaptureError> {
        let Some(hwnd) = resolve_hwnd(recorded) else {
            return Err(WindowCaptureError::Unavailable(
                "Rio のウィンドウは開いていません".to_owned(),
            ));
        };
        // SAFETY: `hwnd` was validated by `IsWindow`.
        unsafe {
            if IsWindowVisible(hwnd) == 0 {
                return Err(WindowCaptureError::Unavailable(
                    "Rio のウィンドウは非表示です".to_owned(),
                ));
            }
            if IsIconic(hwnd) != 0 {
                return Err(WindowCaptureError::Unavailable(
                    "Rio のウィンドウは最小化されています".to_owned(),
                ));
            }
        }

        let _dpi = DpiGuard::enter();
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: `rect` is a valid out-pointer and `hwnd` is a valid window handle.
        if unsafe { GetWindowRect(hwnd, &raw mut rect) } == 0 {
            return Err(WindowCaptureError::Failed(
                "Rio ウィンドウの矩形を取得できませんでした".to_owned(),
            ));
        }
        let Ok(width) = u32::try_from(rect.right - rect.left) else {
            return Err(WindowCaptureError::Unavailable(
                "Rio ウィンドウの幅が 0 以下です".to_owned(),
            ));
        };
        let Ok(height) = u32::try_from(rect.bottom - rect.top) else {
            return Err(WindowCaptureError::Unavailable(
                "Rio ウィンドウの高さが 0 以下です".to_owned(),
            ));
        };
        if width == 0 || height == 0 {
            return Err(WindowCaptureError::Unavailable(
                "Rio ウィンドウのサイズが 0 です".to_owned(),
            ));
        }

        // SAFETY: GDI resources are owned by RAII drop guards (`ScreenDc`, `MemDc`, `SelectedDib`).
        let screen = ScreenDc(unsafe { GetDC(null_mut()) });
        if screen.0.is_null() {
            return Err(WindowCaptureError::Failed(
                "画面 DC の取得に失敗しました".to_owned(),
            ));
        }
        let mem = MemDc(unsafe { CreateCompatibleDC(screen.0) });
        if mem.0.is_null() {
            return Err(WindowCaptureError::Failed(
                "メモリ DC の作成に失敗しました".to_owned(),
            ));
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [RGBQUAD {
                rgbBlue: 0,
                rgbGreen: 0,
                rgbRed: 0,
                rgbReserved: 0,
            }],
        };
        let mut bits: *mut core::ffi::c_void = null_mut();
        // SAFETY: `bmi` and `bits` are valid for the duration of `CreateDIBSection`.
        let bitmap = unsafe {
            CreateDIBSection(
                screen.0,
                &raw const bmi,
                DIB_RGB_COLORS,
                &raw mut bits,
                null_mut(),
                0,
            )
        };
        if bitmap.is_null() || bits.is_null() {
            return Err(WindowCaptureError::Failed(
                "DIBSection の作成に失敗しました".to_owned(),
            ));
        }
        // SAFETY: `bitmap` is a valid DIBSection selected into `mem.0` and restored on drop.
        let previous = unsafe { SelectObject(mem.0, bitmap) };
        let _selected = SelectedDib {
            dc: mem.0,
            bitmap,
            previous,
        };

        let pixel_count = (width as usize) * (height as usize);
        let byte_len = pixel_count * 4;
        // SAFETY: `CreateDIBSection` allocated `width * height * 4` bytes at `bits`.
        let raw_bgra = unsafe { std::slice::from_raw_parts_mut(bits.cast::<u8>(), byte_len) };
        raw_bgra.fill(0);

        // SAFETY: `PrintWindow` draws `hwnd` into `mem.0` (which holds the `width x height` DIB).
        let printed = unsafe {
            PrintWindow(hwnd, mem.0, PW_RENDERFULLCONTENT) != 0 || PrintWindow(hwnd, mem.0, 0) != 0
        };
        if !printed {
            return Err(WindowCaptureError::Failed(
                "PrintWindow による Rio ウィンドウ撮影に失敗しました".to_owned(),
            ));
        }

        let mut rgb = Vec::with_capacity(pixel_count * 3);
        for bgra in raw_bgra.as_chunks::<4>().0 {
            rgb.push(bgra[2]);
            rgb.push(bgra[1]);
            rgb.push(bgra[0]);
        }
        RgbImage::from_raw(width, height, rgb)
            .ok_or_else(|| WindowCaptureError::Failed("画像バッファサイズが不整合です".to_owned()))
    }
}

#[cfg(not(windows))]
mod platform_window {
    use image::RgbImage;

    use super::WindowCaptureError;

    pub fn is_window_available(_recorded: Option<isize>) -> bool {
        false
    }

    pub fn capture_window(_recorded: Option<isize>) -> Result<RgbImage, WindowCaptureError> {
        Err(WindowCaptureError::Unsupported(
            "Rio ウィンドウの撮影は Windows のみ対応しています".to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Instant};

    use image::{Rgb, RgbImage};

    use super::{
        CaptureBackend, FrameObservation, ImageOutputFormat, LiveState, RecognitionDiagnostics,
        ScreenshotTarget, base64_encode, composite_overlay, encode_image, save_temp_screenshot,
    };
    use crate::{
        guide::{Mark, Shape, Words},
        watch::Screen,
    };

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_encode(&[0x00, 0xff, 0x80, 0x7f]), "AP+Afw==");
    }

    #[test]
    fn composite_overlay_blends_marks_onto_game_frame_and_preserves_empty_marks() {
        let base = RgbImage::from_pixel(1920, 1080, Rgb([20, 40, 60]));
        let plain = composite_overlay(&base, &[]);
        assert_eq!(plain.dimensions(), base.dimensions());
        assert_eq!(plain.as_raw(), base.as_raw());

        let marks = vec![
            Mark::Pick((1046.0, 372.0, 1242.0, 640.0), Shape::Rounded),
            Mark::Say {
                words: Words::Kept,
                at: (1322.0, 226.0),
                tall: 56.0,
            },
        ];
        let composited = composite_overlay(&base, &marks);
        assert_eq!(composited.dimensions(), base.dimensions());
        let diff_pixels = composited
            .pixels()
            .zip(base.pixels())
            .filter(|(a, b)| a != b)
            .count();
        assert!(
            diff_pixels > 500,
            "overlay marks should modify rendered pixels, got {diff_pixels}"
        );
    }

    #[test]
    fn encode_image_supports_png_jpeg_and_aspect_preserving_resize() {
        let img = RgbImage::from_fn(400, 200, |x, y| {
            Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        });

        let png = encode_image(img.clone(), ImageOutputFormat::Png, None).unwrap();
        assert_eq!((png.width, png.height), (400, 200));
        assert_eq!((png.original_width, png.original_height), (400, 200));
        assert!(png.bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

        let jpeg = encode_image(img, ImageOutputFormat::Jpeg, Some(200)).unwrap();
        assert_eq!((jpeg.width, jpeg.height), (200, 100));
        assert_eq!((jpeg.original_width, jpeg.original_height), (400, 200));
        assert!(jpeg.bytes.starts_with(&[0xff, 0xd8, 0xff]));
    }

    #[test]
    fn save_temp_screenshot_writes_safe_unique_file_under_target_dir() {
        let dir =
            std::env::temp_dir().join(format!("bluearchive-rio-live-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p1 = save_temp_screenshot(&dir, ScreenshotTarget::Game, ImageOutputFormat::Png, b"abc")
            .unwrap();
        let p2 = save_temp_screenshot(
            &dir,
            ScreenshotTarget::Overlay,
            ImageOutputFormat::Jpeg,
            b"def",
        )
        .unwrap();
        assert_eq!(p1.parent(), Some(dir.as_path()));
        assert_eq!(p2.parent(), Some(dir.as_path()));
        assert_ne!(p1, p2);
        assert_eq!(std::fs::read(&p1).unwrap(), b"abc");
        assert_eq!(std::fs::read(&p2).unwrap(), b"def");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_state_tracks_frame_metadata_and_cpu_frame_lifecycle() {
        let state = LiveState::new();
        assert!(!state.has_game_frame());
        let json = state.state_json();
        assert_eq!(json["status"], "no_game");
        assert_eq!(json["game_window"]["found"], false);

        let frame = Arc::new(RgbImage::from_pixel(160, 90, Rgb([10, 20, 30])));
        state.set_cpu_frame(Some(frame));
        state.set_gpu_backend_info(
            Some("NVIDIA GeForce RTX 4070".to_owned()),
            Some("gpu init failed: test fallback".to_owned()),
        );
        let marks = vec![Mark::Pick((100.0, 100.0, 200.0, 200.0), Shape::Rounded)];
        let start = Instant::now();
        state.record_frame(FrameObservation {
            origin: Some((50, 80)),
            size: (160, 90),
            in_front: true,
            backend: CaptureBackend::Cpu,
            frame_changed: true,
            inspected: true,
            now: start,
            screen: Some(Screen::Opponent),
            marks: &marks,
            overlay_visible: true,
            diagnostics: Some(RecognitionDiagnostics {
                last_read_kind: "opponent",
                ..Default::default()
            }),
        });
        // Add 2 unchanged frames and roll over the 1-second window.
        state.record_frame(FrameObservation {
            origin: Some((50, 80)),
            size: (160, 90),
            in_front: true,
            backend: CaptureBackend::Cpu,
            frame_changed: false,
            inspected: false,
            now: start + std::time::Duration::from_millis(500),
            screen: Some(Screen::Opponent),
            marks: &marks,
            overlay_visible: true,
            diagnostics: None,
        });
        let rolled = state.record_frame(FrameObservation {
            origin: Some((50, 80)),
            size: (160, 90),
            in_front: true,
            backend: CaptureBackend::Cpu,
            frame_changed: false,
            inspected: false,
            now: start + std::time::Duration::from_secs(1),
            screen: Some(Screen::Opponent),
            marks: &marks,
            overlay_visible: true,
            diagnostics: None,
        });
        assert!(rolled.is_some(), "1-second window rolled over");
        assert!(state.has_game_frame());
        let json = state.state_json();
        assert_eq!(json["status"], "watching");
        assert_eq!(json["game_window"]["found"], true);
        assert_eq!(json["game_window"]["backend"], "cpu");
        assert_eq!(
            json["game_window"]["gpu_adapter"],
            "NVIDIA GeForce RTX 4070"
        );
        assert_eq!(
            json["game_window"]["gpu_fallback_reason"],
            "gpu init failed: test fallback"
        );
        assert_eq!(json["game_window"]["origin"]["x"], 50);
        assert_eq!(json["game_window"]["size"]["width"], 160);
        assert_eq!(json["game_window"]["frame_count"], 3);
        assert_eq!(json["game_window"]["changed_frame_count"], 1);
        assert_eq!(json["game_window"]["inspect_count"], 1);
        assert_eq!(json["game_window"]["frame_stats"]["frames_per_sec"], 2);
        assert_eq!(
            json["game_window"]["frame_stats"]["diff_changed_per_sec"],
            1
        );
        assert_eq!(json["game_window"]["frame_stats"]["inspect_per_sec"], 1);
        assert_eq!(json["screen"]["kind"], "opponent");
        assert_eq!(json["overlay"]["mark_count"], 1);
        assert_eq!(json["diagnostics"]["last_read_kind"], "opponent");

        state.note_window_gone();
        assert!(!state.has_game_frame());
        let gone_json = state.state_json();
        assert_eq!(gone_json["status"], "no_game");
        assert!(gone_json["game_window"]["gpu_adapter"].is_null());
        assert!(gone_json["game_window"]["gpu_fallback_reason"].is_null());
        assert_eq!(gone_json["game_window"]["frame_stats"]["frames_per_sec"], 0);
    }
}
