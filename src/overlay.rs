//! The marks of `guide` drawn over the game in a Tactical HUD style: 10-degree slanted
//! rounded parallelograms matching Blue Archive's character cards and tabs, hardware
//! anti-aliased strokes with soft outer glow and dark contrast backing, dark-glass slanted
//! word plates with role-colored accent bars, and glowing tactical arrows.
//!
//! On Windows, both the live click-through topmost window (`Overlay`) and offscreen
//! rendering (`draw`, `Surface`) share a single GPU Direct2D + DirectWrite renderer. The
//! live window uses DirectComposition + a premultiplied-alpha DXGI Flip-Sequential
//! SwapChain (`WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP`, zero GDI
//! redirection surface or CPU DIB).

use image::{Rgba, RgbaImage};

use crate::{
    guide::{Mark, Shape, Words},
    history::{Area, spot},
};

/// Horizontal shear matching Blue Archive's slanted cards and tabs (`tan(10 deg)`):
/// top shifts right, bottom shifts left.
const SLANT: f32 = 0.1763;

/// Role accent colours for the Tactical HUD overlay.
const PICK: Rgba<u8> = Rgba([255, 56, 168, 255]);
const DROP: Rgba<u8> = Rgba([255, 64, 78, 255]);
const GUESS: Rgba<u8> = Rgba([255, 206, 46, 255]);
const DONE: Rgba<u8> = Rgba([46, 212, 126, 255]);
const BEFORE: Rgba<u8> = Rgba([72, 166, 255, 255]);
const NEUTRAL: Rgba<u8> = Rgba([130, 168, 224, 255]);

/// Dark surfaces and highlights shared across Tactical HUD primitives.
const GLASS: Rgba<u8> = Rgba([16, 22, 38, 234]);
const BACKING: Rgba<u8> = Rgba([12, 18, 32, 195]);
const VEIL: Rgba<u8> = Rgba([32, 8, 16, 148]);
const ICON_GROUND: Rgba<u8> = Rgba([24, 30, 44, 245]);
const WHITE_CORE: Rgba<u8> = Rgba([255, 255, 255, 175]);
const DROP_CROSS: Rgba<u8> = Rgba([255, 230, 235, 240]);

/// Frame stroke width, outer glow radius, and text plate spacing on the measured screen.
const FRAME: f32 = 5.5;
const GLOW_RADIUS: f32 = 13.0;
#[cfg(windows)]
const PLATE_GLOW_RADIUS: f32 = 10.0;
const PLATE_PAD_X: f32 = 0.44;
const PLATE_BAR_HALF: f32 = 4.0;
const PLATE_BAR_INSET: f32 = 10.0;
const ROWS_TALL: f32 = 30.0;

/// Swap arrow dimensions above two striker columns, on the measured screen.
const SWAP_OVER: f32 = 24.0;
const SWAP_HEAD_LONG: f32 = 40.0;
const SWAP_HEAD_HALF: f32 = 22.0;
const SWAP_SHAFT_RADIUS: f32 = 5.5;

/// Bounded LRU cap for cached student portrait textures (at most ~10 student icons appear
/// on a single frame).
const MAX_ICON_CACHE: usize = 24;

/// Smooth outer-glow attenuation matching `(1.0 - t).powf(2.1)`.
#[inline]
fn glow_falloff(t: f32) -> f32 {
    (1.0 - t.clamp(0.0, 1.0)).max(0.0).powf(2.1)
}

/// Role accent colour paired with each Tactical HUD status phrase.
fn role_accent(words: Words) -> Rgba<u8> {
    match words {
        Words::Reading | Words::Reopen => NEUTRAL,
        Words::Kept | Words::Read | Words::Fits => DONE,
        Words::Known => BEFORE,
        Words::Unread | Words::Swap | Words::Change => PICK,
        Words::WaitingStar => GUESS,
    }
}

/// Pixel-space geometry of a slanted or upright rounded box.
#[derive(Clone, Copy)]
struct BoxSpec {
    cx: f32,
    cy: f32,
    hw: f32,
    hy: f32,
    r: f32,
    slant: f32,
}

impl BoxSpec {
    fn from_area(dims: (u32, u32), s: f32, (left, top, right, bottom): Area, shape: Shape) -> Self {
        let (x0, y0) = spot(dims, s, (left, top));
        let (x1, y1) = spot(dims, s, (right, bottom));
        let (hw, hy) = (((x1 - x0) / 2.0).max(1.0), ((y1 - y0) / 2.0).max(1.0));
        let (slant, r) = match shape {
            Shape::Slanted => (SLANT, (hy * 0.24).clamp(5.0 * s, 12.0 * s)),
            Shape::Rounded => (0.0, (hw.min(hy) * 0.16).clamp(8.0 * s, 16.0 * s)),
        };
        Self {
            cx: (x0 + x1) / 2.0,
            cy: (y0 + y1) / 2.0,
            hw,
            hy,
            r,
            slant,
        }
    }
}

/// Exact division by 255 with rounding for `v in 0..=65025`.
#[inline]
fn div255(v: u32) -> u8 {
    ((v + 128 + ((v + 128) >> 8)) >> 8) as u8
}

/// Premultiplies straight RGBA8 into `[b, g, r, a]`.
#[inline]
fn to_premul_bgra(c: Rgba<u8>) -> [u8; 4] {
    let a = u32::from(c.0[3]);
    if a == 255 {
        return [c.0[2], c.0[1], c.0[0], 255];
    }
    if a == 0 {
        return [0, 0, 0, 0];
    }
    [
        div255(u32::from(c.0[2]) * a),
        div255(u32::from(c.0[1]) * a),
        div255(u32::from(c.0[0]) * a),
        a as u8,
    ]
}

/// Converts a premultiplied BGRA8 pixel back to straight RGBA8.
#[inline]
fn from_premul_bgra(p: [u8; 4]) -> Rgba<u8> {
    let a = u32::from(p[3]);
    if a == 0 {
        return Rgba([0, 0, 0, 0]);
    }
    if a == 255 {
        return Rgba([p[2], p[1], p[0], 255]);
    }
    let un = |c: u8| ((u32::from(c) * 255 + a / 2) / a).min(255) as u8;
    Rgba([un(p[2]), un(p[1]), un(p[0]), p[3]])
}

/// Clears cached overlay GPU bitmaps and offscreen render targets.
pub fn clear_cache() {
    #[cfg(windows)]
    d2d::clear_cache();
    #[cfg(not(windows))]
    cpu::clear_cache();
}

/// Approximate bytes currently held by overlay decoded/GPU caches `(icons, words, digits)`.
pub fn cache_bytes() -> (usize, usize, usize) {
    #[cfg(windows)]
    {
        d2d::cache_bytes()
    }
    #[cfg(not(windows))]
    {
        cpu::cache_bytes()
    }
}

/// The marks as a picture of a screen `width` by `height`: clear wherever nothing is
/// marked, and all clear for a screen too small to read.
pub fn draw(marks: &[Mark], width: u32, height: u32) -> RgbaImage {
    #[cfg(windows)]
    {
        d2d::draw(marks, width, height)
    }
    #[cfg(not(windows))]
    {
        cpu::draw(marks, width, height)
    }
}

#[cfg(windows)]
pub use d2d::{Overlay, Surface};

#[cfg(not(windows))]
pub use cpu::Surface;

#[cfg(windows)]
mod d2d {
    use std::{
        collections::HashMap,
        mem::ManuallyDrop,
        ptr::{null, null_mut},
        sync::{
            LazyLock, Mutex, PoisonError,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use image::{Rgba, RgbaImage};
    use windows::{
        Win32::{
            Foundation::{FALSE, HMODULE, HWND as WinHwnd},
            Graphics::{
                Direct2D::{
                    Common::{
                        D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F,
                        D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D1_PIXEL_FORMAT,
                    },
                    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                    D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
                    D2D1_CAP_STYLE_ROUND, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
                    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE,
                    D2D1_FACTORY_TYPE_MULTI_THREADED, D2D1_FACTORY_TYPE_SINGLE_THREADED,
                    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_LAYER_OPTIONS1_NONE,
                    D2D1_LAYER_PARAMETERS1, D2D1_LINE_JOIN_ROUND, D2D1_ROUNDED_RECT,
                    D2D1_STROKE_STYLE_PROPERTIES1, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
                    D2D1_UNIT_MODE_PIXELS, D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device,
                    ID2D1DeviceContext, ID2D1Factory1, ID2D1Geometry, ID2D1SolidColorBrush,
                    ID2D1StrokeStyle,
                },
                Direct3D::{
                    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
                    D3D_FEATURE_LEVEL_11_1,
                },
                Direct3D11::{
                    D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ,
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
                    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
                    D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
                    ID3D11Texture2D,
                },
                DirectComposition::{
                    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget,
                    IDCompositionVisual,
                },
                DirectWrite::{
                    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_METRICS,
                    DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory,
                    IDWriteTextFormat, IDWriteTextLayout,
                },
                Dxgi::{
                    Common::{
                        DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
                    },
                    DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
                    DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter, IDXGIDevice, IDXGIDevice3,
                    IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
                },
            },
        },
        core::{Interface, Result as WinResult, w as win_w},
    };
    use windows_numerics::{Matrix3x2, Vector2};
    use windows_sys::{
        Win32::{
            Foundation::HWND,
            UI::{
                HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
                WindowsAndMessaging::{
                    CreateWindowExW, DestroyWindow, DispatchMessageW, HWND_TOPMOST, MSG, PM_REMOVE,
                    PeekMessageW, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowPos,
                    ShowWindow, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
                    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
                },
            },
        },
        w,
    };

    use super::{
        BACKING, BEFORE, BoxSpec, DONE, DROP, DROP_CROSS, FRAME, GLASS, GLOW_RADIUS, GUESS,
        ICON_GROUND, MAX_ICON_CACHE, PICK, PLATE_BAR_HALF, PLATE_BAR_INSET, PLATE_GLOW_RADIUS,
        PLATE_PAD_X, ROWS_TALL, SLANT, SWAP_HEAD_HALF, SWAP_HEAD_LONG, SWAP_OVER,
        SWAP_SHAFT_RADIUS, VEIL, WHITE_CORE, from_premul_bgra, glow_falloff, role_accent,
        to_premul_bgra,
    };
    use crate::{
        guide::{Mark, ROWS_UNIT, SEEK_SIDE, Shape, Way, Words},
        history::{Area, scale, spot},
    };

    /// Bounded LRU caps for DirectWrite text formats and layouts.
    const MAX_FORMAT_CACHE: usize = 16;
    const MAX_TEXT_CACHE: usize = 32;

    /// Total GPU bitmap bytes currently held across active overlay icon caches.
    static GPU_ICON_CACHE_BYTES: AtomicUsize = AtomicUsize::new(0);

    #[inline]
    fn d2d_color(c: Rgba<u8>) -> D2D1_COLOR_F {
        D2D1_COLOR_F {
            r: f32::from(c.0[0]) / 255.0,
            g: f32::from(c.0[1]) / 255.0,
            b: f32::from(c.0[2]) / 255.0,
            a: f32::from(c.0[3]) / 255.0,
        }
    }

    #[inline]
    fn d2d_color_alpha(c: Rgba<u8>, factor: f32) -> D2D1_COLOR_F {
        D2D1_COLOR_F {
            r: f32::from(c.0[0]) / 255.0,
            g: f32::from(c.0[1]) / 255.0,
            b: f32::from(c.0[2]) / 255.0,
            a: (f32::from(c.0[3]) / 255.0) * factor.clamp(0.0, 1.0),
        }
    }

    /// Affine transform mapping local box coordinates `(lx, ly)` centered at `(0, 0)` to
    /// screen coordinates with horizontal shear (`top` shifts right, `bottom` shifts left).
    #[inline]
    fn box_transform(spec: BoxSpec) -> Matrix3x2 {
        Matrix3x2 {
            M11: 1.0,
            M12: 0.0,
            M21: -spec.slant,
            M22: 1.0,
            M31: spec.cx,
            M32: spec.cy,
        }
    }

    #[inline]
    fn rounded_rect(hw: f32, hy: f32, r: f32) -> D2D1_ROUNDED_RECT {
        let hw = hw.max(0.5);
        let hy = hy.max(0.5);
        let r = r.clamp(0.0, hw.min(hy));
        D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: -hw,
                top: -hy,
                right: hw,
                bottom: hy,
            },
            radiusX: r,
            radiusY: r,
        }
    }

    fn create_d3d11_device() -> WinResult<(ID3D11Device, ID3D11DeviceContext)> {
        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
            let mut device = None;
            let mut context = None;
            // SAFETY: standard D3D11 device creation with BGRA support for Direct2D/DComp.
            let res = unsafe {
                D3D11CreateDevice(
                    None,
                    driver,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&raw mut device),
                    None,
                    Some(&raw mut context),
                )
            };
            if res.is_ok()
                && let (Some(d), Some(c)) = (device, context)
            {
                return Ok((d, c));
            }
        }
        // Return the hardware error if neither hardware nor WARP succeeded.
        let mut device = None;
        let mut context = None;
        // SAFETY: same as above.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&raw mut device),
                None,
                Some(&raw mut context),
            )?;
        }
        Ok((device.unwrap(), context.unwrap()))
    }

    struct CachedBitmap {
        tick: u64,
        bitmap: ID2D1Bitmap1,
        bytes: usize,
    }

    struct CachedText {
        tick: u64,
        layout: IDWriteTextLayout,
        metrics: DWRITE_TEXT_METRICS,
    }

    struct CachedFormat {
        tick: u64,
        format: IDWriteTextFormat,
    }

    #[derive(Clone, PartialEq, Eq, Hash)]
    struct TextKey {
        text: String,
        size_tenths: u32,
    }

    /// Shared GPU Direct2D + DirectWrite Tactical HUD renderer used by both the live
    /// DirectComposition `Overlay` window and offscreen `overlay::draw` / `Surface`.
    struct GpuRenderer {
        d3d_device: ID3D11Device,
        d3d_context: ID3D11DeviceContext,
        dxgi_device: IDXGIDevice,
        d2d_factory: ID2D1Factory1,
        _d2d_device: ID2D1Device,
        d2d_context: ID2D1DeviceContext,
        dwrite_factory: IDWriteFactory,
        brush: ID2D1SolidColorBrush,
        round_stroke: ID2D1StrokeStyle,
        tick: u64,
        icons: HashMap<i64, CachedBitmap>,
        icon_bytes: usize,
        formats: HashMap<u32, CachedFormat>,
        texts: HashMap<TextKey, CachedText>,
    }

    impl Drop for GpuRenderer {
        fn drop(&mut self) {
            self.clear_caches();
        }
    }

    impl GpuRenderer {
        fn new(factory_type: D2D1_FACTORY_TYPE) -> WinResult<Self> {
            let (d3d_device, d3d_context) = create_d3d11_device()?;
            let dxgi_device: IDXGIDevice = d3d_device.cast()?;
            // SAFETY: COM factories and device contexts are owned and checked via `?`.
            unsafe {
                let d2d_factory: ID2D1Factory1 = D2D1CreateFactory(factory_type, None)?;
                let d2d_device = d2d_factory.CreateDevice(&dxgi_device)?;
                let d2d_context =
                    d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
                d2d_context.SetDpi(96.0, 96.0);
                d2d_context.SetUnitMode(D2D1_UNIT_MODE_PIXELS);
                d2d_context.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                d2d_context.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);

                let white = D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 1.0,
                };
                let brush = d2d_context.CreateSolidColorBrush(&raw const white, None)?;
                let stroke_props = D2D1_STROKE_STYLE_PROPERTIES1 {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    dashCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 10.0,
                    ..Default::default()
                };
                let round_stroke: ID2D1StrokeStyle = d2d_factory
                    .CreateStrokeStyle(&raw const stroke_props, None)?
                    .into();
                let dwrite_factory: IDWriteFactory =
                    DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

                Ok(Self {
                    d3d_device,
                    d3d_context,
                    dxgi_device,
                    d2d_factory,
                    _d2d_device: d2d_device,
                    d2d_context,
                    dwrite_factory,
                    brush,
                    round_stroke,
                    tick: 0,
                    icons: HashMap::new(),
                    icon_bytes: 0,
                    formats: HashMap::new(),
                    texts: HashMap::new(),
                })
            }
        }

        fn clear_caches(&mut self) {
            if self.icon_bytes > 0 {
                GPU_ICON_CACHE_BYTES.fetch_sub(self.icon_bytes, Ordering::Relaxed);
                self.icon_bytes = 0;
            }
            self.icons.clear();
            self.icons.shrink_to_fit();
            self.texts.clear();
            self.texts.shrink_to_fit();
            self.formats.clear();
            self.formats.shrink_to_fit();
        }

        fn trim_dxgi(&self) {
            if let Ok(dxgi3) = self.dxgi_device.cast::<IDXGIDevice3>() {
                // SAFETY: `IDXGIDevice3::Trim` hints DXGI to release idle GPU memory.
                unsafe { dxgi3.Trim() };
            }
        }

        fn target_bitmap_from_surface(&self, surface: &IDXGISurface) -> WinResult<ID2D1Bitmap1> {
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: ManuallyDrop::new(None),
            };
            // SAFETY: `surface` is a valid BGRA8 DXGI surface from the same D3D11 device.
            unsafe {
                self.d2d_context
                    .CreateBitmapFromDxgiSurface(surface, Some(&raw const props))
            }
        }

        fn icon_bitmap(&mut self, student: i64) -> Option<ID2D1Bitmap1> {
            if let Some(entry) = self.icons.get_mut(&student) {
                self.tick = self.tick.wrapping_add(1);
                entry.tick = self.tick;
                return Some(entry.bitmap.clone());
            }
            let bytes = crate::icon(student)?;
            let decoded = image::load_from_memory(bytes).ok()?.to_rgba8();
            let (w, h) = decoded.dimensions();
            if w == 0 || h == 0 {
                return None;
            }
            let mut bgra = Vec::with_capacity((w as usize) * (h as usize) * 4);
            for px in decoded.as_raw().as_chunks::<4>().0 {
                bgra.extend_from_slice(&to_premul_bgra(Rgba(*px)));
            }
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                colorContext: ManuallyDrop::new(None),
            };
            // SAFETY: `bgra` has `w * h * 4` bytes matching pitch `w * 4` and lives across the upload.
            let bitmap = unsafe {
                self.d2d_context.CreateBitmap(
                    D2D_SIZE_U {
                        width: w,
                        height: h,
                    },
                    Some(bgra.as_ptr().cast()),
                    w * 4,
                    &raw const props,
                )
            }
            .ok()?;

            let gpu_bytes = (w as usize) * (h as usize) * 4;
            if self.icons.len() >= MAX_ICON_CACHE
                && let Some(oldest) = self
                    .icons
                    .iter()
                    .min_by_key(|(_, e)| e.tick)
                    .map(|(&k, _)| k)
                && let Some(evicted) = self.icons.remove(&oldest)
            {
                self.icon_bytes = self.icon_bytes.saturating_sub(evicted.bytes);
                GPU_ICON_CACHE_BYTES.fetch_sub(evicted.bytes, Ordering::Relaxed);
            }
            self.tick = self.tick.wrapping_add(1);
            self.icons.insert(
                student,
                CachedBitmap {
                    tick: self.tick,
                    bitmap: bitmap.clone(),
                    bytes: gpu_bytes,
                },
            );
            self.icon_bytes += gpu_bytes;
            GPU_ICON_CACHE_BYTES.fetch_add(gpu_bytes, Ordering::Relaxed);
            Some(bitmap)
        }

        fn text_format(&mut self, font_size: f32) -> Option<(u32, IDWriteTextFormat)> {
            let size_tenths = (font_size * 10.0).round().max(10.0) as u32;
            if let Some(entry) = self.formats.get_mut(&size_tenths) {
                self.tick = self.tick.wrapping_add(1);
                entry.tick = self.tick;
                return Some((size_tenths, entry.format.clone()));
            }
            let exact_size = size_tenths as f32 / 10.0;
            // SAFETY: DirectWrite system font format creation with null-terminated literals.
            let format = unsafe {
                let fmt = self.dwrite_factory.CreateTextFormat(
                    win_w!("Yu Gothic UI"),
                    None,
                    DWRITE_FONT_WEIGHT_BOLD,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    exact_size,
                    win_w!("ja-JP"),
                );
                let fmt = fmt.ok()?;
                let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
                fmt
            };
            if self.formats.len() >= MAX_FORMAT_CACHE
                && let Some(oldest) = self
                    .formats
                    .iter()
                    .min_by_key(|(_, e)| e.tick)
                    .map(|(&k, _)| k)
            {
                self.formats.remove(&oldest);
            }
            self.tick = self.tick.wrapping_add(1);
            self.formats.insert(
                size_tenths,
                CachedFormat {
                    tick: self.tick,
                    format: format.clone(),
                },
            );
            Some((size_tenths, format))
        }

        fn text_layout(
            &mut self,
            text: &str,
            font_size: f32,
        ) -> Option<(IDWriteTextLayout, DWRITE_TEXT_METRICS)> {
            let (size_tenths, format) = self.text_format(font_size)?;
            let key = TextKey {
                text: text.to_owned(),
                size_tenths,
            };
            if let Some(entry) = self.texts.get_mut(&key) {
                self.tick = self.tick.wrapping_add(1);
                entry.tick = self.tick;
                return Some((entry.layout.clone(), entry.metrics));
            }
            let wide: Vec<u16> = text.encode_utf16().collect();
            // SAFETY: `wide` is valid UTF-16 and `metrics` is initialized by `GetMetrics`.
            let (layout, metrics) = unsafe {
                let layout = self
                    .dwrite_factory
                    .CreateTextLayout(&wide, &format, 4096.0, 512.0)
                    .ok()?;
                let mut metrics = DWRITE_TEXT_METRICS::default();
                layout.GetMetrics(&raw mut metrics).ok()?;
                (layout, metrics)
            };
            if self.texts.len() >= MAX_TEXT_CACHE
                && let Some(oldest) = self
                    .texts
                    .iter()
                    .min_by_key(|(_, e)| e.tick)
                    .map(|(k, _)| k.clone())
            {
                self.texts.remove(&oldest);
            }
            self.tick = self.tick.wrapping_add(1);
            self.texts.insert(
                key,
                CachedText {
                    tick: self.tick,
                    layout: layout.clone(),
                    metrics,
                },
            );
            Some((layout, metrics))
        }

        fn set_color(&self, color: D2D1_COLOR_F) {
            // SAFETY: `self.brush` is owned and valid for the lifetime of `self`.
            unsafe { self.brush.SetColor(&raw const color) };
        }

        fn stroke_band(&self, spec: BoxSpec, inner_d: f32, outer_d: f32, color: D2D1_COLOR_F) {
            let width = outer_d - inner_d;
            if width <= 0.0 {
                return;
            }
            let mid = (inner_d + outer_d) * 0.5;
            let rect = rounded_rect(spec.hw + mid, spec.hy + mid, (spec.r + mid).max(0.0));
            self.set_color(color);
            // SAFETY: called within active `BeginDraw` / `EndDraw` pair.
            unsafe {
                self.d2d_context
                    .DrawRoundedRectangle(&raw const rect, &self.brush, width, None);
            }
        }

        fn draw_glow_bands(
            &self,
            spec: BoxSpec,
            inner_clip: f32,
            glow_radius: f32,
            peak_alpha: f32,
            colour: Rgba<u8>,
            steps: usize,
        ) {
            let mut accum = 0.0_f32;
            for k in (1..=steps).rev() {
                let d_outer = glow_radius * (k as f32 / steps as f32);
                let t_mid = (k as f32 - 0.5) / steps as f32;
                let target_a = glow_falloff(t_mid) * peak_alpha;
                if target_a <= accum + 0.001 {
                    continue;
                }
                let step_a = ((target_a - accum) / (1.0 - accum)).clamp(0.0, 1.0);
                accum = target_a;
                self.stroke_band(spec, inner_clip, d_outer, d2d_color_alpha(colour, step_a));
            }
        }

        fn fill_box(&self, spec: BoxSpec, colour: Rgba<u8>) {
            let xform = box_transform(spec);
            let rect = rounded_rect(spec.hw, spec.hy, spec.r);
            self.set_color(d2d_color(colour));
            // SAFETY: called within active `BeginDraw` / `EndDraw` pair.
            unsafe {
                self.d2d_context.SetTransform(&raw const xform);
                self.d2d_context
                    .FillRoundedRectangle(&raw const rect, &self.brush);
            }
        }

        fn stroke_box(&self, spec: BoxSpec, inner_d: f32, outer_d: f32, colour: Rgba<u8>) {
            let xform = box_transform(spec);
            // SAFETY: called within active `BeginDraw` / `EndDraw` pair.
            unsafe {
                self.d2d_context.SetTransform(&raw const xform);
            }
            self.stroke_band(spec, inner_d, outer_d, d2d_color(colour));
        }

        fn frame_box_with_fill(
            &self,
            spec: BoxSpec,
            colour: Rgba<u8>,
            thick: f32,
            s: f32,
            interior_fill: Option<Rgba<u8>>,
        ) {
            let t = (thick * s).max(2.0);
            let glow = (GLOW_RADIUS * s).max(4.0);
            let rim = (1.5 * s).max(1.0);
            let inner_clip = -t - rim;
            let outer_colour = 0.5 * s;
            let xform = box_transform(spec);
            // SAFETY: called within active `BeginDraw` / `EndDraw` pair.
            unsafe {
                self.d2d_context.SetTransform(&raw const xform);
            }
            if let Some(fill) = interior_fill {
                let rect = rounded_rect(spec.hw, spec.hy, spec.r);
                self.set_color(d2d_color(fill));
                // SAFETY: called within active `BeginDraw` / `EndDraw` pair.
                unsafe {
                    self.d2d_context
                        .FillRoundedRectangle(&raw const rect, &self.brush);
                }
            }
            self.draw_glow_bands(spec, inner_clip, glow, 0.50, colour, 6);
            self.stroke_band(spec, inner_clip, rim, d2d_color(BACKING));
            self.stroke_band(spec, -t, outer_colour, d2d_color(colour));
            self.stroke_band(spec, -t * 0.45, -t * 0.15, d2d_color(WHITE_CORE));
        }

        fn plate_box(
            &self,
            spec: BoxSpec,
            glow_radius: f32,
            fill: Rgba<u8>,
            stroke: Rgba<u8>,
            s: f32,
        ) {
            let inner_clip = -2.0 * s;
            let stroke_in = -2.2 * s;
            let stroke_out = 0.3 * s;
            let xform = box_transform(spec);
            let rect = rounded_rect(spec.hw, spec.hy, spec.r);
            // SAFETY: called within active `BeginDraw` / `EndDraw` pair.
            unsafe {
                self.d2d_context.SetTransform(&raw const xform);
            }
            self.draw_glow_bands(spec, inner_clip, glow_radius, 0.38, stroke, 5);
            self.set_color(d2d_color(fill));
            // SAFETY: called within active `BeginDraw` / `EndDraw` pair.
            unsafe {
                self.d2d_context
                    .FillRoundedRectangle(&raw const rect, &self.brush);
            }
            self.stroke_band(spec, stroke_in, stroke_out, d2d_color(stroke));
        }

        fn clipped_icon(&mut self, student: i64, spec: BoxSpec) {
            let icon = self.icon_bitmap(student);
            let rect = rounded_rect(spec.hw, spec.hy, spec.r);
            let Ok(geom) = (unsafe {
                self.d2d_factory
                    .CreateRoundedRectangleGeometry(&raw const rect)
            }) else {
                self.fill_box(spec, ICON_GROUND);
                return;
            };
            let side = ((spec.hw + spec.slant.abs() * spec.hy) * 2.0)
                .max(spec.hy * 2.0)
                .ceil()
                .max(1.0);
            let half = side * 0.5;
            let dest = D2D_RECT_F {
                left: spec.cx - half,
                top: spec.cy - half,
                right: spec.cx + half,
                bottom: spec.cy + half,
            };
            let bounds = D2D_RECT_F {
                left: spec.cx - spec.hw - spec.slant.abs() * spec.hy - 2.0,
                top: spec.cy - spec.hy - 2.0,
                right: spec.cx + spec.hw + spec.slant.abs() * spec.hy + 2.0,
                bottom: spec.cy + spec.hy + 2.0,
            };
            let geom_iface: ID2D1Geometry = geom.into();
            let mut layer = D2D1_LAYER_PARAMETERS1 {
                contentBounds: bounds,
                geometricMask: ManuallyDrop::new(Some(geom_iface)),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: box_transform(spec),
                opacity: 1.0,
                opacityBrush: ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS1_NONE,
            };
            let identity = Matrix3x2::identity();
            // SAFETY: `PushLayer` / `PopLayer` are balanced and `ManuallyDrop` mask is dropped once.
            unsafe {
                self.d2d_context.SetTransform(&raw const identity);
                self.d2d_context.PushLayer(&raw const layer, None);
                ManuallyDrop::drop(&mut layer.geometricMask);

                self.set_color(d2d_color(ICON_GROUND));
                self.d2d_context
                    .FillRectangle(&raw const bounds, &self.brush);
                if let Some(bitmap) = icon {
                    self.d2d_context.DrawBitmap(
                        &bitmap,
                        Some(&raw const dest),
                        1.0,
                        D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                        None,
                        None,
                    );
                }
                self.d2d_context.PopLayer();
            }
        }

        fn segment(&self, a: (f32, f32), b: (f32, f32), radius: f32, colour: Rgba<u8>) {
            let identity = Matrix3x2::identity();
            self.set_color(d2d_color(colour));
            // SAFETY: called within active `BeginDraw` / `EndDraw` pair.
            unsafe {
                self.d2d_context.SetTransform(&raw const identity);
                self.d2d_context.DrawLine(
                    Vector2::new(a.0, a.1),
                    Vector2::new(b.0, b.1),
                    &self.brush,
                    (radius * 2.0).max(1.0),
                    &self.round_stroke,
                );
            }
        }

        fn triangle(
            &self,
            p0: (f32, f32),
            p1: (f32, f32),
            p2: (f32, f32),
            round: f32,
            outline: Option<(f32, Rgba<u8>)>,
            fill: Rgba<u8>,
        ) {
            let Ok(path) = (unsafe { self.d2d_factory.CreatePathGeometry() }) else {
                return;
            };
            // SAFETY: geometry sink is opened, populated with a closed triangle, and closed.
            let closed = unsafe {
                path.Open().and_then(|sink| {
                    sink.BeginFigure(Vector2::new(p0.0, p0.1), D2D1_FIGURE_BEGIN_FILLED);
                    sink.AddLine(Vector2::new(p1.0, p1.1));
                    sink.AddLine(Vector2::new(p2.0, p2.1));
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                    sink.Close()
                })
            };
            if closed.is_err() {
                return;
            }
            let identity = Matrix3x2::identity();
            // SAFETY: called within active `BeginDraw` / `EndDraw` pair with a valid closed path.
            unsafe {
                self.d2d_context.SetTransform(&raw const identity);
                if let Some((ow, oc)) = outline {
                    self.set_color(d2d_color(oc));
                    self.d2d_context.DrawGeometry(
                        &path,
                        &self.brush,
                        ((round + ow) * 2.0).max(1.0),
                        &self.round_stroke,
                    );
                }
                self.set_color(d2d_color(fill));
                if round > 0.0 {
                    self.d2d_context.DrawGeometry(
                        &path,
                        &self.brush,
                        round * 2.0,
                        &self.round_stroke,
                    );
                }
                self.d2d_context.FillGeometry(&path, &self.brush, None);
            }
        }

        fn draw_text_centered(
            &self,
            layout: &IDWriteTextLayout,
            metrics: DWRITE_TEXT_METRICS,
            cx: f32,
            cy: f32,
        ) {
            let origin = Vector2::new(
                (cx - (metrics.left + metrics.width * 0.5)).round(),
                (cy - (metrics.top + metrics.height * 0.5)).round(),
            );
            let identity = Matrix3x2::identity();
            self.set_color(D2D1_COLOR_F {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 1.0,
            });
            // SAFETY: called within active `BeginDraw` / `EndDraw` pair.
            unsafe {
                self.d2d_context.SetTransform(&raw const identity);
                self.d2d_context.DrawTextLayout(
                    origin,
                    layout,
                    &self.brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
            }
        }

        fn draw_guess(
            &mut self,
            dims: (u32, u32),
            s: f32,
            student: i64,
            middle: (f32, f32),
            side: f32,
        ) {
            let (cx, cy) = spot(dims, s, middle);
            let (hw, hy) = (side * 0.53 * s, side * 0.50 * s);
            let r = (side * 0.08 * s).max(4.0 * s);
            let inset = 2.0 * s;
            let inner = BoxSpec {
                cx,
                cy,
                hw: (hw - inset).max(1.0),
                hy: (hy - inset).max(1.0),
                r: (r - 1.5 * s).max(2.0),
                slant: SLANT,
            };
            let outer = BoxSpec {
                cx,
                cy,
                hw,
                hy,
                r,
                slant: SLANT,
            };
            self.clipped_icon(student, inner);
            self.frame_box_with_fill(outer, GUESS, FRAME, s, None);
        }

        fn draw_drop(&self, dims: (u32, u32), s: f32, area: Area, shape: Shape) {
            let spec = BoxSpec::from_area(dims, s, area, shape);
            self.frame_box_with_fill(spec, DROP, FRAME, s, Some(VEIL));
            let cross = (spec.hw.min(spec.hy) * 0.36).min(32.0 * s);
            let glow_r = (6.5 * s).max(2.5);
            let core_r = (2.8 * s).max(1.5);
            let (cx, cy) = (spec.cx, spec.cy);
            let glow_col = Rgba([DROP.0[0], DROP.0[1], DROP.0[2], (255.0 * 0.38) as u8]);
            self.segment(
                (cx - cross, cy - cross),
                (cx + cross, cy + cross),
                glow_r,
                glow_col,
            );
            self.segment(
                (cx + cross, cy - cross),
                (cx - cross, cy + cross),
                glow_r,
                glow_col,
            );
            self.segment(
                (cx - cross, cy - cross),
                (cx + cross, cy + cross),
                core_r,
                DROP_CROSS,
            );
            self.segment(
                (cx + cross, cy - cross),
                (cx - cross, cy + cross),
                core_r,
                DROP_CROSS,
            );
        }

        fn draw_seek(
            &mut self,
            dims: (u32, u32),
            s: f32,
            student: i64,
            way: Way,
            middle: (f32, f32),
            has_rows: bool,
        ) {
            let (up, down) = (way != Way::Down, way != Way::Up);
            let icon_y = middle.1 - if has_rows { 6.0 } else { 0.0 };
            let top = middle.1 - if up { 100.0 } else { 60.0 };
            let bottom = middle.1 + if down { 102.0 } else { 60.0 };
            let (cx, panel_cy) = spot(dims, s, (middle.0, (top + bottom) / 2.0));
            let panel = BoxSpec {
                cx,
                cy: panel_cy,
                hw: (SEEK_SIDE / 2.0 + 20.0) * s,
                hy: (bottom - top) / 2.0 * s,
                r: 12.0 * s,
                slant: SLANT * 0.65,
            };
            self.frame_box_with_fill(panel, PICK, 4.5, s, Some(GLASS));

            let (_, icon_cy) = spot(dims, s, (middle.0, icon_y));
            let portrait = BoxSpec {
                cx,
                cy: icon_cy,
                hw: (SEEK_SIDE / 2.0) * s,
                hy: (SEEK_SIDE / 2.0 - 2.0) * s,
                r: 8.0 * s,
                slant: SLANT,
            };
            self.clipped_icon(student, portrait);
            self.stroke_box(portrait, -2.0 * s, 0.5 * s, Rgba([255, 255, 255, 195]));

            let draw_chevron = |renderer: &Self, measured_y: f32, dir: f32| {
                let (_, ay) = spot(dims, s, (middle.0, measured_y));
                let w = 20.0 * s;
                let h = 10.5 * s * dir;
                let glow_r = (5.5 * s).max(2.0);
                let core_r = (3.0 * s).max(1.4);
                let sub_r = (2.2 * s).max(1.1);
                let glow_c = Rgba([PICK.0[0], PICK.0[1], PICK.0[2], (255.0 * 0.35) as u8]);
                let sub_c = Rgba([PICK.0[0], PICK.0[1], PICK.0[2], (255.0 * 0.70) as u8]);
                let tip = (cx, ay + h * 0.5);
                renderer.segment((cx - w, ay - h), tip, glow_r, glow_c);
                renderer.segment((cx + w, ay - h), tip, glow_r, glow_c);
                renderer.segment((cx - w, ay - h), tip, core_r, PICK);
                renderer.segment((cx + w, ay - h), tip, core_r, PICK);
                let ay2 = ay + 11.5 * s * dir;
                let tip2 = (cx, ay2 + h * 0.36);
                renderer.segment((cx - w * 0.72, ay2 - h * 0.72), tip2, sub_r, sub_c);
                renderer.segment((cx + w * 0.72, ay2 - h * 0.72), tip2, sub_r, sub_c);
            };
            if up {
                draw_chevron(self, icon_y - 68.0, -1.0);
            }
            if down {
                draw_chevron(self, icon_y + if has_rows { 76.0 } else { 68.0 }, 1.0);
            }
        }

        fn draw_rows(&mut self, dims: (u32, u32), s: f32, rows: u8, middle: (f32, f32)) {
            let label = format!("{rows}{ROWS_UNIT}");
            let font_size = (ROWS_TALL * 0.78 * s).max(8.0);
            let Some((layout, metrics)) = self.text_layout(&label, font_size) else {
                return;
            };
            let (cx, cy) = spot(dims, s, (middle.0, middle.1 + 38.0));
            let hw = (metrics.width * 0.5 + 13.0 * s).max(38.0 * s);
            let hy = (ROWS_TALL / 2.0 + 3.0) * s;
            let pill = BoxSpec {
                cx,
                cy,
                hw,
                hy,
                r: 7.0 * s,
                slant: SLANT,
            };
            self.fill_box(pill, Rgba([20, 26, 46, 245]));
            self.stroke_box(pill, -1.8 * s, 0.2 * s, PICK);
            self.draw_text_centered(&layout, metrics, cx, cy);
        }

        fn draw_plate_text(
            &mut self,
            (dims, s): ((u32, u32), f32),
            text: &str,
            accent: Rgba<u8>,
            at: (f32, f32),
            tall: f32,
            about: bool,
        ) {
            let font_size = (tall * 0.56 * s).max(8.0);
            let Some((layout, metrics)) = self.text_layout(text, font_size) else {
                return;
            };
            let pad_x = tall * PLATE_PAD_X * s;
            let bar_shift = 10.0 * s;
            let plate_w = metrics.width + pad_x * 2.0 + bar_shift;
            let hw = plate_w * 0.5;
            let hy = tall * s * 0.5;
            let (ax, cy) = spot(dims, s, at);
            let cx = if about {
                ax
            } else {
                ax + hw + SLANT * hy + 1.0
            };
            let plate = BoxSpec {
                cx,
                cy,
                hw,
                hy,
                r: (8.0 * s).max(4.0),
                slant: SLANT,
            };
            self.plate_box(plate, (PLATE_GLOW_RADIUS * s).max(3.0), GLASS, accent, s);

            let bar = BoxSpec {
                cx: cx - hw + PLATE_BAR_INSET * s,
                cy,
                hw: (PLATE_BAR_HALF * s).max(1.5),
                hy: (hy - 7.0 * s).max(2.0),
                r: (2.0 * s).max(1.0),
                slant: SLANT,
            };
            self.fill_box(bar, accent);
            self.draw_text_centered(&layout, metrics, cx + bar_shift * 0.5, cy);
        }

        fn draw_say(
            &mut self,
            dims: (u32, u32),
            s: f32,
            words: Words,
            at: (f32, f32),
            tall: f32,
            about: bool,
        ) {
            self.draw_plate_text((dims, s), words.text(), role_accent(words), at, tall, about);
        }

        fn draw_progress(
            &mut self,
            dims: (u32, u32),
            s: f32,
            done: u8,
            total: u8,
            at: (f32, f32),
            tall: f32,
        ) {
            let accent = if done >= total && total > 0 {
                DONE
            } else {
                BEFORE
            };
            let label = format!("{done}/{total} 観測");
            self.draw_plate_text((dims, s), &label, accent, at, tall, false);
        }

        fn draw_swap(&self, dims: (u32, u32), s: f32, left: Area, right: Area) {
            let glow_bracket = Rgba([PICK.0[0], PICK.0[1], PICK.0[2], (255.0 * 0.32) as u8]);
            for area in [left, right] {
                let col_h = area.3 - area.1;
                let plate_top = area.3 - (col_h * 0.198).min(col_h);
                let plate = BoxSpec::from_area(
                    dims,
                    s,
                    (area.0, plate_top, area.2, area.3),
                    Shape::Rounded,
                );
                self.frame_box_with_fill(plate, PICK, 5.0, s, None);

                let top = area.1 + (col_h * 0.065).min(50.0);
                let inset = 14.0;
                let arm = 50.0 * s;
                let glow_r = (6.0 * s).max(2.5);
                let core_r = (2.8 * s).max(1.4);
                for (measured_x, dir) in [(area.0 + inset, 1.0_f32), (area.2 - inset, -1.0_f32)] {
                    let corner = spot(dims, s, (measured_x, top));
                    let horiz = (corner.0 + dir * arm, corner.1);
                    let vert = (corner.0, corner.1 + arm);
                    self.segment(corner, horiz, glow_r, glow_bracket);
                    self.segment(corner, vert, glow_r, glow_bracket);
                    self.segment(corner, horiz, core_r, PICK);
                    self.segment(corner, vert, core_r, PICK);
                }
            }

            let from = (left.0 + left.2) / 2.0;
            let to = (right.0 + right.2) / 2.0;
            let y_measured = left.1.min(right.1) - SWAP_OVER;
            let (x0, y) = spot(dims, s, (from, y_measured));
            let (x1, _) = spot(dims, s, (to, y_measured));
            let head_l = SWAP_HEAD_LONG * s;
            let head_h = SWAP_HEAD_HALF * s;
            let tip_pad = 4.0 * s;
            let shaft_l = x0 + head_l - 4.0 * s;
            let shaft_r = x1 - head_l + 4.0 * s;
            if shaft_r > shaft_l {
                self.segment(
                    (shaft_l, y),
                    (shaft_r, y),
                    (12.0 * s).max(3.0),
                    Rgba([PICK.0[0], PICK.0[1], PICK.0[2], (255.0 * 0.30) as u8]),
                );
                self.segment(
                    (shaft_l, y),
                    (shaft_r, y),
                    (SWAP_SHAFT_RADIUS * s).max(2.0),
                    PICK,
                );
                self.segment(
                    (shaft_l + 4.0 * s, y),
                    (shaft_r - 4.0 * s, y),
                    (1.8 * s).max(1.0),
                    Rgba([255, 255, 255, 195]),
                );
            }
            let round = (2.0 * s).max(1.0);
            let outline = Some(((2.5 * s).max(1.0), Rgba([16, 22, 38, 220])));
            self.triangle(
                (x0 + tip_pad, y),
                (x0 + tip_pad + head_l, y - head_h),
                (x0 + tip_pad + head_l, y + head_h),
                round,
                outline,
                PICK,
            );
            self.triangle(
                (x1 - tip_pad, y),
                (x1 - tip_pad - head_l, y - head_h),
                (x1 - tip_pad - head_l, y + head_h),
                round,
                outline,
                PICK,
            );
        }

        fn render_marks(
            &mut self,
            target: &ID2D1Bitmap1,
            width: u32,
            height: u32,
            marks: &[Mark],
        ) -> WinResult<()> {
            let clear = D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            };
            let identity = Matrix3x2::identity();
            // SAFETY: `target` belongs to this `d2d_context` and `BeginDraw`/`EndDraw` are paired.
            unsafe {
                self.d2d_context.SetTarget(target);
                self.d2d_context.BeginDraw();
                self.d2d_context.SetTransform(&raw const identity);
                self.d2d_context.Clear(Some(&raw const clear));
            }
            if let Some(s) = scale(width, height) {
                let dims = (width, height);
                for mark in marks {
                    match *mark {
                        Mark::Guess {
                            student,
                            middle,
                            side,
                        } => self.draw_guess(dims, s, student, middle, side),
                        Mark::Pick(area, shape) => {
                            let spec = BoxSpec::from_area(dims, s, area, shape);
                            self.frame_box_with_fill(spec, PICK, FRAME, s, None);
                        }
                        Mark::Drop(area, shape) => self.draw_drop(dims, s, area, shape),
                        Mark::Seek {
                            student,
                            way,
                            middle,
                        } => {
                            let has_rows = marks.iter().any(
                                |other| matches!(other, Mark::Rows { middle: at, .. } if *at == middle),
                            );
                            self.draw_seek(dims, s, student, way, middle, has_rows);
                        }
                        Mark::Rows { rows, middle } => self.draw_rows(dims, s, rows, middle),
                        Mark::Say { words, at, tall } => {
                            self.draw_say(dims, s, words, at, tall, false);
                        }
                        Mark::Note {
                            words,
                            middle,
                            tall,
                        } => self.draw_say(dims, s, words, middle, tall, true),
                        Mark::Swap(left, right) => self.draw_swap(dims, s, left, right),
                        Mark::Progress {
                            done,
                            total,
                            at,
                            tall,
                        } => self.draw_progress(dims, s, done, total, at, tall),
                    }
                }
            }
            // SAFETY: ends the draw batch and detaches the target so resize/readback stays safe.
            let res = unsafe { self.d2d_context.EndDraw(None, None) };
            unsafe { self.d2d_context.SetTarget(None) };
            res
        }
    }

    struct OffscreenTarget {
        texture: ID3D11Texture2D,
        d2d_target: ID2D1Bitmap1,
        staging: Option<ID3D11Texture2D>,
        width: u32,
        height: u32,
    }

    /// Offscreen Direct3D11 + Direct2D + DirectWrite renderer sharing the exact same
    /// `GpuRenderer` pipeline as the live DirectComposition `Overlay` window.
    struct OffscreenRenderer {
        renderer: GpuRenderer,
        target: Option<OffscreenTarget>,
    }

    // SAFETY: D3D11 + multi-threaded D2D1 + shared DWrite COM objects are thread-safe when
    // serialized through a `Mutex` or exclusive `&mut self`.
    unsafe impl Send for OffscreenRenderer {}

    impl OffscreenRenderer {
        fn new() -> WinResult<Self> {
            Ok(Self {
                renderer: GpuRenderer::new(D2D1_FACTORY_TYPE_MULTI_THREADED)?,
                target: None,
            })
        }

        fn ensure_target(&mut self, width: u32, height: u32) -> WinResult<()> {
            if self
                .target
                .as_ref()
                .is_some_and(|t| t.width == width && t.height == height)
            {
                return Ok(());
            }
            self.target = None;
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut texture = None;
            // SAFETY: valid BGRA8 render-target texture description.
            unsafe {
                self.renderer.d3d_device.CreateTexture2D(
                    &raw const desc,
                    None,
                    Some(&raw mut texture),
                )?;
            }
            let texture = texture.unwrap();
            let surface: IDXGISurface = texture.cast()?;
            let d2d_target = self.renderer.target_bitmap_from_surface(&surface)?;
            self.target = Some(OffscreenTarget {
                texture,
                d2d_target,
                staging: None,
                width,
                height,
            });
            Ok(())
        }

        fn render(&mut self, marks: &[Mark], width: u32, height: u32) -> WinResult<()> {
            if width == 0 || height == 0 {
                return Ok(());
            }
            self.ensure_target(width, height)?;
            let target = self.target.as_ref().unwrap().d2d_target.clone();
            self.renderer.render_marks(&target, width, height, marks)
        }

        fn readback_rgba(&mut self) -> WinResult<RgbaImage> {
            let target = self.target.as_mut().expect("offscreen target initialized");
            if target.staging.is_none() {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: target.width,
                    Height: target.height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut staging = None;
                // SAFETY: valid staging texture description matching the offscreen render target.
                unsafe {
                    self.renderer.d3d_device.CreateTexture2D(
                        &raw const desc,
                        None,
                        Some(&raw mut staging),
                    )?;
                }
                target.staging = staging;
            }
            let staging = target.staging.as_ref().unwrap();
            let (width, height) = (target.width, target.height);
            let mut out = RgbaImage::new(width, height);
            // SAFETY: `CopyResource` copies matching BGRA8 textures; `Map`/`Unmap` are paired.
            unsafe {
                self.renderer
                    .d3d_context
                    .CopyResource(staging, &target.texture);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.renderer.d3d_context.Map(
                    staging,
                    0,
                    D3D11_MAP_READ,
                    0,
                    Some(&raw mut mapped),
                )?;
                let src_base = mapped.pData.cast::<u8>();
                let src_pitch = mapped.RowPitch as usize;
                let dst_raw = out.as_mut();
                let row_bytes = width as usize * 4;
                for y in 0..height as usize {
                    let src_row =
                        std::slice::from_raw_parts(src_base.add(y * src_pitch), row_bytes);
                    let dst_row = &mut dst_raw[y * row_bytes..(y + 1) * row_bytes];
                    for (dst_px, src_px) in dst_row
                        .as_chunks_mut::<4>()
                        .0
                        .iter_mut()
                        .zip(src_row.as_chunks::<4>().0.iter())
                    {
                        *dst_px = from_premul_bgra(*src_px).0;
                    }
                }
                self.renderer.d3d_context.Unmap(staging, 0);
            }
            Ok(out)
        }

        fn release_all(&mut self) {
            self.target = None;
            self.renderer.clear_caches();
            self.renderer.trim_dxgi();
        }
    }

    static OFFSCREEN: LazyLock<Mutex<Option<OffscreenRenderer>>> = LazyLock::new(Mutex::default);

    pub fn clear_cache() {
        let mut guard = OFFSCREEN.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(offscreen) = guard.as_mut() {
            offscreen.release_all();
        }
    }

    pub fn cache_bytes() -> (usize, usize, usize) {
        (GPU_ICON_CACHE_BYTES.load(Ordering::Relaxed), 0, 0)
    }

    pub fn draw(marks: &[Mark], width: u32, height: u32) -> RgbaImage {
        if marks.is_empty() || width == 0 || height == 0 || scale(width, height).is_none() {
            return RgbaImage::new(width, height);
        }
        let mut guard = OFFSCREEN.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.is_none() {
            *guard = OffscreenRenderer::new().ok();
        }
        let Some(offscreen) = guard.as_mut() else {
            return RgbaImage::new(width, height);
        };
        if offscreen.render(marks, width, height).is_err() {
            // Re-initialize once on device loss.
            *guard = OffscreenRenderer::new().ok();
            let Some(retry) = guard.as_mut() else {
                return RgbaImage::new(width, height);
            };
            if retry.render(marks, width, height).is_err() {
                return RgbaImage::new(width, height);
            }
            return retry
                .readback_rgba()
                .unwrap_or_else(|_| RgbaImage::new(width, height));
        }
        offscreen
            .readback_rgba()
            .unwrap_or_else(|_| RgbaImage::new(width, height))
    }

    /// Reusable GPU Direct2D + DirectWrite offscreen surface for benchmarks and tests.
    pub struct Surface {
        width: u32,
        height: u32,
        offscreen: Option<OffscreenRenderer>,
    }

    impl Surface {
        pub fn new(width: u32, height: u32) -> Self {
            Self {
                width,
                height,
                offscreen: OffscreenRenderer::new().ok(),
            }
        }

        /// Clears the GPU surface to transparent and renders `marks` via Direct2D + DirectWrite.
        pub fn render(&mut self, marks: &[Mark]) -> bool {
            let Some(offscreen) = self.offscreen.as_mut() else {
                return false;
            };
            offscreen.render(marks, self.width, self.height).is_ok()
        }

        /// Reads the rendered GPU surface back to a straight-alpha `RgbaImage`.
        pub fn readback(&mut self) -> Option<RgbaImage> {
            self.offscreen.as_mut()?.readback_rgba().ok()
        }

        #[cfg(test)]
        pub(super) fn icon_cache_bytes(&self) -> usize {
            self.offscreen.as_ref().map_or(0, |o| o.renderer.icon_bytes)
        }

        #[cfg(test)]
        pub(super) fn clear_caches(&mut self) {
            if let Some(offscreen) = self.offscreen.as_mut() {
                offscreen.release_all();
            }
        }
    }

    struct SwapTarget {
        swapchain: IDXGISwapChain1,
        d2d_target: ID2D1Bitmap1,
        width: u32,
        height: u32,
    }

    struct GpuPipeline {
        renderer: GpuRenderer,
        dcomp_device: IDCompositionDevice,
        dcomp_target: IDCompositionTarget,
        dcomp_visual: IDCompositionVisual,
        swap: Option<SwapTarget>,
    }

    impl GpuPipeline {
        fn new(window: HWND) -> WinResult<Self> {
            let renderer = GpuRenderer::new(D2D1_FACTORY_TYPE_SINGLE_THREADED)?;
            // SAFETY: `window` is a valid HWND owned by `Overlay`; `dxgi_device` is valid.
            unsafe {
                let dcomp_device: IDCompositionDevice =
                    DCompositionCreateDevice(&renderer.dxgi_device)?;
                let dcomp_target = dcomp_device.CreateTargetForHwnd(WinHwnd(window), true)?;
                let dcomp_visual = dcomp_device.CreateVisual()?;
                dcomp_target.SetRoot(&dcomp_visual)?;
                dcomp_device.Commit()?;
                Ok(Self {
                    renderer,
                    dcomp_device,
                    dcomp_target,
                    dcomp_visual,
                    swap: None,
                })
            }
        }

        fn ensure_swapchain(&mut self, width: u32, height: u32) -> WinResult<()> {
            if let Some(swap) = self.swap.as_mut() {
                if swap.width == width && swap.height == height {
                    return Ok(());
                }
                // Release every backbuffer reference and flush D3D11 before `ResizeBuffers`.
                // SAFETY: detaches the D2D target prior to dropping `d2d_target`.
                unsafe { self.renderer.d2d_context.SetTarget(None) };
                let swapchain = swap.swapchain.clone();
                self.swap = None;
                // SAFETY: ensures the D3D11 context releases any deferred backbuffer refs.
                unsafe { self.renderer.d3d_context.Flush() };
                // SAFETY: no outstanding backbuffer references exist.
                unsafe {
                    swapchain.ResizeBuffers(
                        2,
                        width,
                        height,
                        DXGI_FORMAT_B8G8R8A8_UNORM,
                        DXGI_SWAP_CHAIN_FLAG(0),
                    )?;
                }
                let surface: IDXGISurface = unsafe { swapchain.GetBuffer(0)? };
                let d2d_target = self.renderer.target_bitmap_from_surface(&surface)?;
                self.swap = Some(SwapTarget {
                    swapchain,
                    d2d_target,
                    width,
                    height,
                });
                return Ok(());
            }

            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: FALSE,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };
            // SAFETY: creates a composition swapchain and binds it to the DirectComposition visual.
            unsafe {
                let adapter: IDXGIAdapter = self.renderer.dxgi_device.GetAdapter()?;
                let factory: IDXGIFactory2 = adapter.GetParent()?;
                let swapchain = factory.CreateSwapChainForComposition(
                    &self.renderer.d3d_device,
                    &raw const desc,
                    None,
                )?;
                let surface: IDXGISurface = swapchain.GetBuffer(0)?;
                let d2d_target = self.renderer.target_bitmap_from_surface(&surface)?;
                self.dcomp_visual.SetContent(&swapchain)?;
                self.dcomp_device.Commit()?;
                self.swap = Some(SwapTarget {
                    swapchain,
                    d2d_target,
                    width,
                    height,
                });
            }
            Ok(())
        }

        fn render_and_present(&mut self, marks: &[Mark], width: u32, height: u32) -> WinResult<()> {
            self.ensure_swapchain(width, height)?;
            let (target, swapchain) = {
                let swap = self.swap.as_ref().unwrap();
                (swap.d2d_target.clone(), swap.swapchain.clone())
            };
            self.renderer.render_marks(&target, width, height, marks)?;
            // SAFETY: presents the freshly drawn backbuffer immediately (`sync_interval = 0`).
            unsafe { swapchain.Present(0, DXGI_PRESENT(0)).ok()? };
            Ok(())
        }

        fn release_and_trim(&mut self) {
            // SAFETY: detaches targets and unbinds DirectComposition before releasing COM handles.
            unsafe {
                self.renderer.d2d_context.SetTarget(None);
                let _ = self.dcomp_visual.SetContent(None);
                let _ = self.dcomp_target.SetRoot(None);
                let _ = self.dcomp_device.Commit();
            }
            self.swap = None;
            self.renderer.clear_caches();
            self.renderer.trim_dxgi();
        }
    }

    /// What is shown: the marks, and where and how large the game's screen is.
    #[derive(PartialEq)]
    struct Shown {
        marks: Vec<Mark>,
        origin: (i32, i32),
        size: (u32, u32),
    }

    /// Click-through topmost transparent overlay window rendered on the GPU via
    /// DirectComposition + DXGI SwapChain + Direct2D + DirectWrite. It belongs to the
    /// thread that created it, which must call `pump` periodically.
    pub struct Overlay {
        window: HWND,
        shown: Option<Shown>,
        visible: bool,
        gpu: Option<GpuPipeline>,
    }

    /// Extended window styles for the live DirectComposition click-through overlay.
    ///
    /// `WS_EX_LAYERED | WS_EX_TRANSPARENT` is required by Windows for cross-process mouse
    /// hit-test pass-through (`WindowFromPoint` and clicks/drag/wheel reaching the game
    /// window), while `WS_EX_NOREDIRECTIONBITMAP` suppresses the legacy GDI redirection
    /// surface so DWM composites only the premultiplied-alpha DirectComposition SwapChain
    /// (without calling `SetLayeredWindowAttributes`).
    pub(super) const OVERLAY_EX_STYLE: u32 = WS_EX_TOPMOST
        | WS_EX_LAYERED
        | WS_EX_TRANSPARENT
        | WS_EX_NOACTIVATE
        | WS_EX_TOOLWINDOW
        | WS_EX_NOREDIRECTIONBITMAP;

    /// Returns the extended window style mask used to create the live overlay HWND.
    pub(super) const fn overlay_ex_style() -> u32 {
        OVERLAY_EX_STYLE
    }

    impl Overlay {
        /// `None` when Windows makes no window.
        pub fn new() -> Option<Self> {
            // SAFETY: uses Windows' built-in STATIC class with `OVERLAY_EX_STYLE`:
            // `WS_EX_LAYERED | WS_EX_TRANSPARENT` passes cross-process mouse input through
            // while `WS_EX_NOREDIRECTIONBITMAP` lets DWM composite only the DirectComposition
            // SwapChain.
            let window = unsafe {
                SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                CreateWindowExW(
                    overlay_ex_style(),
                    w!("STATIC"),
                    null(),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null(),
                )
            };
            (!window.is_null()).then_some(Self {
                window,
                shown: None,
                visible: false,
                gpu: None,
            })
        }

        /// Shows the marks over the game's screen, whose top left corner is at `origin` on
        /// the desktop and which is `size` large; hides the window for no marks.
        pub fn show(&mut self, marks: &[Mark], origin: (i32, i32), size: (u32, u32)) {
            if marks.is_empty() || size.0 == 0 || size.1 == 0 {
                return self.hide();
            }
            let next = Shown {
                marks: marks.to_vec(),
                origin,
                size,
            };
            if self.visible && self.shown.as_ref() == Some(&next) {
                return;
            }
            if !self.render_frame(marks, size.0, size.1) {
                return;
            }
            // SAFETY: `self.window` is owned by `self`; `SetWindowPos` updates bounds and
            // ensures topmost visibility without stealing focus.
            unsafe {
                SetWindowPos(
                    self.window,
                    HWND_TOPMOST,
                    origin.0,
                    origin.1,
                    size.0 as i32,
                    size.1 as i32,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
            self.visible = true;
            self.shown = Some(next);
        }

        /// Immediately hides the overlay window while keeping GPU DirectComposition,
        /// SwapChain, Direct2D, DirectWrite, and portrait caches warm for fast transitions.
        pub fn hide(&mut self) {
            if self.visible {
                // SAFETY: `self.window` is owned by `self`.
                unsafe { ShowWindow(self.window, SW_HIDE) };
                self.visible = false;
            }
            self.shown = None;
        }

        /// Hides the overlay and releases all GPU DirectComposition/SwapChain/Direct2D
        /// buffers and cached textures, trimming DXGI memory for idle/paused states.
        pub fn release_buffers(&mut self) {
            self.hide();
            if let Some(mut gpu) = self.gpu.take() {
                gpu.release_and_trim();
            }
            super::clear_cache();
        }

        /// Answers what Windows asks of the window.
        pub fn pump(&self) {
            // SAFETY: the message struct outlives the calls.
            unsafe {
                let mut message: MSG = std::mem::zeroed();
                while PeekMessageW(&raw mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    DispatchMessageW(&raw const message);
                }
            }
        }

        fn render_frame(&mut self, marks: &[Mark], width: u32, height: u32) -> bool {
            for attempt in 0..2 {
                if self.gpu.is_none() {
                    match GpuPipeline::new(self.window) {
                        Ok(pipe) => self.gpu = Some(pipe),
                        Err(_) => return false,
                    }
                }
                if let Some(pipe) = self.gpu.as_mut()
                    && pipe.render_and_present(marks, width, height).is_ok()
                {
                    return true;
                }
                // Recover once from DXGI device lost / reset.
                if let Some(mut old) = self.gpu.take() {
                    old.release_and_trim();
                }
                if attempt == 1 {
                    return false;
                }
            }
            false
        }

        #[cfg(test)]
        pub(super) fn has_gpu_buffers(&self) -> bool {
            self.gpu.as_ref().is_some_and(|g| g.swap.is_some())
        }

        #[cfg(test)]
        pub(super) fn swapchain_size(&self) -> Option<(u32, u32)> {
            self.gpu
                .as_ref()
                .and_then(|g| g.swap.as_ref().map(|s| (s.width, s.height)))
        }

        #[cfg(test)]
        pub(super) fn is_visible(&self) -> bool {
            self.visible
        }

        #[cfg(test)]
        pub(super) fn icon_cache_bytes(&self) -> usize {
            self.gpu.as_ref().map_or(0, |g| g.renderer.icon_bytes)
        }

        #[cfg(test)]
        pub(super) fn ex_style(&self) -> u32 {
            use windows_sys::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetWindowLongW};
            // SAFETY: `self.window` is owned by `self`.
            unsafe { GetWindowLongW(self.window, GWL_EXSTYLE) as u32 }
        }
    }

    impl Drop for Overlay {
        fn drop(&mut self) {
            self.release_buffers();
            // SAFETY: `self.window` is owned by `self` and will not be used again.
            unsafe { DestroyWindow(self.window) };
        }
    }
}

#[cfg(not(windows))]
mod cpu {
    use std::{
        collections::HashMap,
        sync::{Arc, LazyLock, Mutex, PoisonError},
    };

    use image::{
        GrayImage, Rgba, RgbaImage,
        imageops::{self, FilterType},
    };

    use super::{
        BACKING, BEFORE, BoxSpec, DONE, DROP, DROP_CROSS, FRAME, GLASS, GLOW_RADIUS, GUESS,
        ICON_GROUND, MAX_ICON_CACHE, PICK, PLATE_BAR_HALF, PLATE_BAR_INSET, PLATE_PAD_X, ROWS_TALL,
        SLANT, SWAP_HEAD_HALF, SWAP_HEAD_LONG, SWAP_OVER, SWAP_SHAFT_RADIUS, VEIL, WHITE_CORE,
        from_premul_bgra, glow_falloff, role_accent, to_premul_bgra,
    };
    use crate::{
        guide::{Mark, SEEK_SIDE, Shape, Way, Words},
        history::{scale, spot},
    };

    const WORDS: [&[u8]; 10] = [
        include_bytes!("../data/words/reading.png"),
        include_bytes!("../data/words/kept.png"),
        include_bytes!("../data/words/known.png"),
        include_bytes!("../data/words/read.png"),
        include_bytes!("../data/words/unread.png"),
        include_bytes!("../data/words/reopen.png"),
        include_bytes!("../data/words/swap.png"),
        include_bytes!("../data/words/change.png"),
        include_bytes!("../data/words/fits.png"),
        include_bytes!("../data/words/waiting-star.png"),
    ];

    const DIGITS: [&[u8]; 10] = [
        include_bytes!("../data/words/digit-0.png"),
        include_bytes!("../data/words/digit-1.png"),
        include_bytes!("../data/words/digit-2.png"),
        include_bytes!("../data/words/digit-3.png"),
        include_bytes!("../data/words/digit-4.png"),
        include_bytes!("../data/words/digit-5.png"),
        include_bytes!("../data/words/digit-6.png"),
        include_bytes!("../data/words/digit-7.png"),
        include_bytes!("../data/words/digit-8.png"),
        include_bytes!("../data/words/digit-9.png"),
    ];
    const ROWS_UNIT: &[u8] = include_bytes!("../data/words/rows.png");

    struct DecodedAssets {
        words: [Option<GrayImage>; 10],
        digits: [Option<GrayImage>; 10],
        rows_unit: Option<GrayImage>,
    }

    static DECODED_ASSETS: LazyLock<DecodedAssets> = LazyLock::new(|| {
        let load = |bytes: &[u8]| image::load_from_memory(bytes).ok().map(|i| i.to_luma8());
        DecodedAssets {
            words: WORDS.map(load),
            digits: DIGITS.map(load),
            rows_unit: load(ROWS_UNIT),
        }
    });

    struct CachedIcon {
        side: u32,
        bgra: Box<[[u8; 4]]>,
    }

    #[derive(Default)]
    struct AssetCache {
        tick: u64,
        icons: HashMap<(i64, u32), (u64, Arc<CachedIcon>)>,
    }

    static ASSET_CACHE: LazyLock<Mutex<AssetCache>> = LazyLock::new(Mutex::default);

    pub fn clear_cache() {
        let mut cache = ASSET_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        cache.icons.clear();
        cache.icons.shrink_to_fit();
    }

    pub fn cache_bytes() -> (usize, usize, usize) {
        let cache = ASSET_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        let icons: usize = cache.icons.values().map(|(_, v)| v.bgra.len() * 4).sum();
        (icons, 0, 0)
    }

    #[inline]
    fn with_alpha(colour: Rgba<u8>, factor: f32) -> Rgba<u8> {
        Rgba([
            colour.0[0],
            colour.0[1],
            colour.0[2],
            (f32::from(colour.0[3]) * factor.clamp(0.0, 1.0)).round() as u8,
        ])
    }

    #[inline]
    fn blend_straight(dst: &mut [u8; 4], src: Rgba<u8>) {
        let sa = src.0[3];
        if sa == 0 {
            return;
        }
        let da = dst[3];
        if da == 0 || sa == 255 {
            *dst = src.0;
            return;
        }
        let sa_f = f32::from(sa);
        let da_inv = f32::from(da) * (255.0 - sa_f) / 255.0;
        let out_a = sa_f + da_inv;
        let inv_out = 1.0 / out_a;
        dst[0] = ((f32::from(src.0[0]) * sa_f + f32::from(dst[0]) * da_inv) * inv_out + 0.5) as u8;
        dst[1] = ((f32::from(src.0[1]) * sa_f + f32::from(dst[1]) * da_inv) * inv_out + 0.5) as u8;
        dst[2] = ((f32::from(src.0[2]) * sa_f + f32::from(dst[2]) * da_inv) * inv_out + 0.5) as u8;
        dst[3] = (out_a + 0.5).min(255.0) as u8;
    }

    #[inline]
    fn stroke_cov(d: f32, inner_d: f32, outer_d: f32) -> f32 {
        let outer = (0.5 - (d - outer_d)).clamp(0.0, 1.0);
        let inner = (0.5 - (d - inner_d)).clamp(0.0, 1.0);
        (outer - inner).clamp(0.0, 1.0)
    }

    #[inline]
    fn sd_box(spec: BoxSpec, px: f32, py: f32) -> f32 {
        let r = spec.r.min(spec.hw).min(spec.hy).max(0.0);
        let dx = px - spec.cx;
        let dy = py - spec.cy;
        let ux = dx + spec.slant * dy;
        let qx = ux.abs() - (spec.hw - r);
        let qy = dy.abs() - (spec.hy - r);
        let d = if qx > 0.0 && qy > 0.0 {
            (qx * qx + qy * qy).sqrt() - r
        } else {
            qx.max(qy) - r
        };
        if qx > qy && spec.slant != 0.0 {
            d / (1.0 + spec.slant * spec.slant).sqrt()
        } else {
            d
        }
    }

    fn bounds(spec: BoxSpec, pad: f32, w: u32, h: u32) -> (u32, u32, u32, u32) {
        let pad_x = pad + spec.slant.abs() * spec.hy + 2.0;
        let pad_y = pad + 2.0;
        (
            (spec.cx - spec.hw - pad_x).floor().max(0.0) as u32,
            (spec.cy - spec.hy - pad_y).floor().max(0.0) as u32,
            (spec.cx + spec.hw + pad_x).ceil().min(w as f32) as u32,
            (spec.cy + spec.hy + pad_y).ceil().min(h as f32) as u32,
        )
    }

    fn cached_icon(student: i64, side: u32) -> Option<Arc<CachedIcon>> {
        {
            let mut cache = ASSET_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
            let AssetCache { tick, icons } = &mut *cache;
            if let Some((t, icon)) = icons.get_mut(&(student, side)) {
                *tick = tick.wrapping_add(1);
                *t = *tick;
                return Some(Arc::clone(icon));
            }
        }
        let bytes = crate::icon(student)?;
        let icon = image::load_from_memory(bytes).ok()?.to_rgba8();
        let resized = imageops::resize(&icon, side, side, FilterType::Lanczos3);
        let mut bgra = Vec::with_capacity((side as usize) * (side as usize));
        for px in resized.as_raw().as_chunks::<4>().0 {
            let mut composed = ICON_GROUND.0;
            blend_straight(&mut composed, Rgba(*px));
            bgra.push(to_premul_bgra(Rgba(composed)));
        }
        let entry = Arc::new(CachedIcon {
            side,
            bgra: bgra.into_boxed_slice(),
        });
        let mut cache = ASSET_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        if cache.icons.len() >= MAX_ICON_CACHE
            && let Some(oldest) = cache
                .icons
                .iter()
                .min_by_key(|(_, (t, _))| *t)
                .map(|(&k, _)| k)
        {
            cache.icons.remove(&oldest);
        }
        cache.tick = cache.tick.wrapping_add(1);
        let tick = cache.tick;
        cache
            .icons
            .insert((student, side), (tick, Arc::clone(&entry)));
        Some(entry)
    }

    fn fill_box(img: &mut RgbaImage, spec: BoxSpec, colour: Rgba<u8>) {
        let (w, h) = img.dimensions();
        let (x0, y0, x1, y1) = bounds(spec, 1.5, w, h);
        for y in y0..y1 {
            for x in x0..x1 {
                let cov = (0.5 - sd_box(spec, x as f32 + 0.5, y as f32 + 0.5)).clamp(0.0, 1.0);
                if cov > 0.0 {
                    blend_straight(&mut img.get_pixel_mut(x, y).0, with_alpha(colour, cov));
                }
            }
        }
    }

    fn stroke_box(
        img: &mut RgbaImage,
        spec: BoxSpec,
        inner_d: f32,
        outer_d: f32,
        colour: Rgba<u8>,
    ) {
        let (w, h) = img.dimensions();
        let (x0, y0, x1, y1) = bounds(spec, outer_d.max(0.0) + 2.0, w, h);
        for y in y0..y1 {
            for x in x0..x1 {
                let d = sd_box(spec, x as f32 + 0.5, y as f32 + 0.5);
                let cov = stroke_cov(d, inner_d, outer_d);
                if cov > 0.0 {
                    blend_straight(&mut img.get_pixel_mut(x, y).0, with_alpha(colour, cov));
                }
            }
        }
    }

    fn frame_box(
        img: &mut RgbaImage,
        spec: BoxSpec,
        colour: Rgba<u8>,
        thick: f32,
        s: f32,
        fill: Option<Rgba<u8>>,
    ) {
        let t = (thick * s).max(2.0);
        let glow = (GLOW_RADIUS * s).max(4.0);
        let rim = (1.5 * s).max(1.0);
        let inner_clip = -t - rim;
        let (w, h) = img.dimensions();
        let (x0, y0, x1, y1) = bounds(spec, glow + 2.0, w, h);
        for y in y0..y1 {
            for x in x0..x1 {
                let d = sd_box(spec, x as f32 + 0.5, y as f32 + 0.5);
                let dst = &mut img.get_pixel_mut(x, y).0;
                if let Some(f) = fill {
                    let cov = (0.5 - d).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        blend_straight(dst, with_alpha(f, cov));
                    }
                }
                if d >= inner_clip && d.abs() < glow {
                    let g = glow_falloff(d.abs() / glow) * 0.50;
                    if g > 0.002 {
                        blend_straight(dst, with_alpha(colour, g));
                    }
                }
                for (lo, hi, c) in [
                    (inner_clip, rim, BACKING),
                    (-t, 0.5 * s, colour),
                    (-t * 0.45, -t * 0.15, WHITE_CORE),
                ] {
                    let cov = stroke_cov(d, lo, hi);
                    if cov > 0.0 {
                        blend_straight(dst, with_alpha(c, cov));
                    }
                }
            }
        }
    }

    fn segment(img: &mut RgbaImage, a: (f32, f32), b: (f32, f32), radius: f32, colour: Rgba<u8>) {
        let (w, h) = img.dimensions();
        let pad = radius + 2.0;
        let x0 = (a.0.min(b.0) - pad).floor().max(0.0) as u32;
        let y0 = (a.1.min(b.1) - pad).floor().max(0.0) as u32;
        let x1 = (a.0.max(b.0) + pad).ceil().min(w as f32) as u32;
        let y1 = (a.1.max(b.1) + pad).ceil().min(h as f32) as u32;
        let (bax, bay) = (b.0 - a.0, b.1 - a.1);
        let denom = (bax * bax + bay * bay).max(1e-6);
        for y in y0..y1 {
            for x in x0..x1 {
                let (pax, pay) = (x as f32 + 0.5 - a.0, y as f32 + 0.5 - a.1);
                let t = ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0);
                let (dx, dy) = (pax - bax * t, pay - bay * t);
                let cov = (0.5 - ((dx * dx + dy * dy).sqrt() - radius)).clamp(0.0, 1.0);
                if cov > 0.0 {
                    blend_straight(&mut img.get_pixel_mut(x, y).0, with_alpha(colour, cov));
                }
            }
        }
    }

    fn ink(img: &mut RgbaImage, letters: &GrayImage, left: u32, top: u32) {
        let (w, h) = img.dimensions();
        let (lw, lh) = letters.dimensions();
        for y in 0..lh.min(h.saturating_sub(top)) {
            for x in 0..lw.min(w.saturating_sub(left)) {
                let a = letters.get_pixel(x, y).0[0];
                if a != 0 {
                    blend_straight(
                        &mut img.get_pixel_mut(left + x, top + y).0,
                        Rgba([255, 255, 255, a]),
                    );
                }
            }
        }
    }

    fn clipped_icon(img: &mut RgbaImage, student: i64, spec: BoxSpec) {
        let side = ((spec.hw + spec.slant.abs() * spec.hy) * 2.0)
            .max(spec.hy * 2.0)
            .ceil()
            .max(1.0) as u32;
        let Some(icon) = cached_icon(student, side) else {
            fill_box(img, spec, ICON_GROUND);
            return;
        };
        let ox = (spec.cx - side as f32 / 2.0).round() as i32;
        let oy = (spec.cy - side as f32 / 2.0).round() as i32;
        let (w, h) = img.dimensions();
        let (x0, y0, x1, y1) = bounds(spec, 1.5, w, h);
        for y in y0..y1 {
            for x in x0..x1 {
                let cov = (0.5 - sd_box(spec, x as f32 + 0.5, y as f32 + 0.5)).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let (sx, sy) = (x as i32 - ox, y as i32 - oy);
                    let src = if sx >= 0 && sy >= 0 && (sx as u32) < side && (sy as u32) < side {
                        from_premul_bgra(icon.bgra[sy as usize * icon.side as usize + sx as usize])
                    } else {
                        ICON_GROUND
                    };
                    blend_straight(&mut img.get_pixel_mut(x, y).0, with_alpha(src, cov));
                }
            }
        }
    }

    pub fn draw(marks: &[Mark], width: u32, height: u32) -> RgbaImage {
        let mut img = RgbaImage::new(width, height);
        let Some(s) = scale(width, height) else {
            return img;
        };
        let dims = (width, height);
        for mark in marks {
            match *mark {
                Mark::Guess {
                    student,
                    middle,
                    side,
                } => {
                    let (cx, cy) = spot(dims, s, middle);
                    let (hw, hy) = (side * 0.53 * s, side * 0.50 * s);
                    let r = (side * 0.08 * s).max(4.0 * s);
                    let inner = BoxSpec {
                        cx,
                        cy,
                        hw: (hw - 2.0 * s).max(1.0),
                        hy: (hy - 2.0 * s).max(1.0),
                        r: (r - 1.5 * s).max(2.0),
                        slant: SLANT,
                    };
                    clipped_icon(&mut img, student, inner);
                    frame_box(
                        &mut img,
                        BoxSpec {
                            cx,
                            cy,
                            hw,
                            hy,
                            r,
                            slant: SLANT,
                        },
                        GUESS,
                        FRAME,
                        s,
                        None,
                    );
                }
                Mark::Pick(area, shape) => {
                    let spec = BoxSpec::from_area(dims, s, area, shape);
                    frame_box(&mut img, spec, PICK, FRAME, s, None);
                }
                Mark::Drop(area, shape) => {
                    let spec = BoxSpec::from_area(dims, s, area, shape);
                    frame_box(&mut img, spec, DROP, FRAME, s, Some(VEIL));
                    let cross = (spec.hw.min(spec.hy) * 0.36).min(32.0 * s);
                    let (cx, cy) = (spec.cx, spec.cy);
                    segment(
                        &mut img,
                        (cx - cross, cy - cross),
                        (cx + cross, cy + cross),
                        (2.8 * s).max(1.5),
                        DROP_CROSS,
                    );
                    segment(
                        &mut img,
                        (cx + cross, cy - cross),
                        (cx - cross, cy + cross),
                        (2.8 * s).max(1.5),
                        DROP_CROSS,
                    );
                }
                Mark::Seek {
                    student,
                    way,
                    middle,
                } => {
                    let has_rows = marks
                        .iter()
                        .any(|o| matches!(o, Mark::Rows { middle: at, .. } if *at == middle));
                    let (up, down) = (way != Way::Down, way != Way::Up);
                    let icon_y = middle.1 - if has_rows { 6.0 } else { 0.0 };
                    let top = middle.1 - if up { 100.0 } else { 60.0 };
                    let bottom = middle.1 + if down { 102.0 } else { 60.0 };
                    let (cx, panel_cy) = spot(dims, s, (middle.0, (top + bottom) / 2.0));
                    let panel = BoxSpec {
                        cx,
                        cy: panel_cy,
                        hw: (SEEK_SIDE / 2.0 + 20.0) * s,
                        hy: (bottom - top) / 2.0 * s,
                        r: 12.0 * s,
                        slant: SLANT * 0.65,
                    };
                    frame_box(&mut img, panel, PICK, 4.5, s, Some(GLASS));
                    let (_, icon_cy) = spot(dims, s, (middle.0, icon_y));
                    let portrait = BoxSpec {
                        cx,
                        cy: icon_cy,
                        hw: (SEEK_SIDE / 2.0) * s,
                        hy: (SEEK_SIDE / 2.0 - 2.0) * s,
                        r: 8.0 * s,
                        slant: SLANT,
                    };
                    clipped_icon(&mut img, student, portrait);
                }
                Mark::Rows { rows, middle } => {
                    let digits = rows.to_string();
                    let mut glyphs = Vec::new();
                    for idx in digits.bytes().map(|d| usize::from(d - b'0')).chain([10]) {
                        let base = if idx < 10 {
                            DECODED_ASSETS.digits[idx].as_ref()
                        } else {
                            DECODED_ASSETS.rows_unit.as_ref()
                        };
                        let Some(pic) = base else { break };
                        let k = ROWS_TALL * s / pic.height() as f32;
                        let gw = (pic.width() as f32 * k).round().max(1.0) as u32;
                        let gh = (pic.height() as f32 * k).round().max(1.0) as u32;
                        glyphs.push(imageops::resize(pic, gw, gh, FilterType::Triangle));
                    }
                    let total_w: u32 = glyphs.iter().map(GrayImage::width).sum();
                    let (cx, cy) = spot(dims, s, (middle.0, middle.1 + 38.0));
                    let pill = BoxSpec {
                        cx,
                        cy,
                        hw: (total_w as f32 / 2.0 + 13.0 * s).max(38.0 * s),
                        hy: (ROWS_TALL / 2.0 + 3.0) * s,
                        r: 7.0 * s,
                        slant: SLANT,
                    };
                    fill_box(&mut img, pill, Rgba([20, 26, 46, 245]));
                    stroke_box(&mut img, pill, -1.8 * s, 0.2 * s, PICK);
                    let mut left = (cx - total_w as f32 / 2.0).round().max(0.0) as u32;
                    let top = (cy - (ROWS_TALL * s) / 2.0).round().max(0.0) as u32;
                    for g in &glyphs {
                        ink(&mut img, g, left, top);
                        left += g.width();
                    }
                }
                Mark::Say { words, at, tall }
                | Mark::Note {
                    words,
                    middle: at,
                    tall,
                } => {
                    let about = matches!(mark, Mark::Note { .. });
                    let idx = Words::ALL.iter().position(|&w| w == words).unwrap_or(0);
                    let Some(base) = DECODED_ASSETS.words[idx].as_ref() else {
                        continue;
                    };
                    let text_h = tall * 0.78 * s;
                    let k = text_h / base.height() as f32;
                    let gw = (base.width() as f32 * k).round().max(1.0) as u32;
                    let gh = (base.height() as f32 * k).round().max(1.0) as u32;
                    let letters = imageops::resize(base, gw, gh, FilterType::Triangle);
                    let pad_x = tall * PLATE_PAD_X * s;
                    let bar_shift = 10.0 * s;
                    let hw = (gw as f32 + pad_x * 2.0 + bar_shift) * 0.5;
                    let hy = tall * s * 0.5;
                    let (ax, cy) = spot(dims, s, at);
                    let cx = if about {
                        ax
                    } else {
                        ax + hw + SLANT * hy + 1.0
                    };
                    let accent = role_accent(words);
                    let plate = BoxSpec {
                        cx,
                        cy,
                        hw,
                        hy,
                        r: (8.0 * s).max(4.0),
                        slant: SLANT,
                    };
                    fill_box(&mut img, plate, GLASS);
                    stroke_box(&mut img, plate, -2.2 * s, 0.3 * s, accent);
                    let bar = BoxSpec {
                        cx: cx - hw + PLATE_BAR_INSET * s,
                        cy,
                        hw: (PLATE_BAR_HALF * s).max(1.5),
                        hy: (hy - 7.0 * s).max(2.0),
                        r: (2.0 * s).max(1.0),
                        slant: SLANT,
                    };
                    fill_box(&mut img, bar, accent);
                    let left = (cx - gw as f32 / 2.0 + bar_shift * 0.5).round().max(0.0) as u32;
                    let top = (cy - gh as f32 / 2.0).round().max(0.0) as u32;
                    ink(&mut img, &letters, left, top);
                }
                Mark::Swap(left, right) => {
                    for area in [left, right] {
                        let col_h = area.3 - area.1;
                        let plate_top = area.3 - (col_h * 0.198).min(col_h);
                        let plate = BoxSpec::from_area(
                            dims,
                            s,
                            (area.0, plate_top, area.2, area.3),
                            Shape::Rounded,
                        );
                        frame_box(&mut img, plate, PICK, 5.0, s, None);
                    }
                    let y_m = left.1.min(right.1) - SWAP_OVER;
                    let (x0, y) = spot(dims, s, ((left.0 + left.2) / 2.0, y_m));
                    let (x1, _) = spot(dims, s, ((right.0 + right.2) / 2.0, y_m));
                    let head_l = SWAP_HEAD_LONG * s;
                    let head_h = SWAP_HEAD_HALF * s;
                    segment(
                        &mut img,
                        (x0 + head_l, y),
                        (x1 - head_l, y),
                        (SWAP_SHAFT_RADIUS * s).max(2.0),
                        PICK,
                    );
                    segment(
                        &mut img,
                        (x0 + 4.0 * s, y),
                        (x0 + head_l, y - head_h),
                        (SWAP_SHAFT_RADIUS * s).max(2.0),
                        PICK,
                    );
                    segment(
                        &mut img,
                        (x0 + 4.0 * s, y),
                        (x0 + head_l, y + head_h),
                        (SWAP_SHAFT_RADIUS * s).max(2.0),
                        PICK,
                    );
                    segment(
                        &mut img,
                        (x1 - 4.0 * s, y),
                        (x1 - head_l, y - head_h),
                        (SWAP_SHAFT_RADIUS * s).max(2.0),
                        PICK,
                    );
                    segment(
                        &mut img,
                        (x1 - 4.0 * s, y),
                        (x1 - head_l, y + head_h),
                        (SWAP_SHAFT_RADIUS * s).max(2.0),
                        PICK,
                    );
                }
                Mark::Progress {
                    done,
                    total,
                    at,
                    tall,
                } => {
                    let accent = if done >= total && total > 0 {
                        DONE
                    } else {
                        BEFORE
                    };
                    let text_h = tall * 0.72 * s;
                    let text_str = format!("{done}/{total}");
                    let mut glyphs: Vec<Option<GrayImage>> = Vec::new();
                    let mut total_w = 0.0f32;
                    let slash_w = (text_h * 0.42).max(6.0);
                    for ch in text_str.chars() {
                        if let Some(d) = ch.to_digit(10) {
                            if let Some(base) = DECODED_ASSETS.digits[d as usize].as_ref() {
                                let k = text_h / base.height() as f32;
                                let gw = (base.width() as f32 * k).round().max(1.0) as u32;
                                let gh = (base.height() as f32 * k).round().max(1.0) as u32;
                                total_w += gw as f32;
                                glyphs.push(Some(imageops::resize(
                                    base,
                                    gw,
                                    gh,
                                    FilterType::Triangle,
                                )));
                            }
                        } else {
                            total_w += slash_w;
                            glyphs.push(None);
                        }
                    }
                    let pad_x = tall * PLATE_PAD_X * s;
                    let bar_shift = 10.0 * s;
                    let hw = (total_w + pad_x * 2.0 + bar_shift) * 0.5;
                    let hy = tall * s * 0.5;
                    let (ax, cy) = spot(dims, s, at);
                    let cx = ax + hw + SLANT * hy + 1.0;
                    let plate = BoxSpec {
                        cx,
                        cy,
                        hw,
                        hy,
                        r: (8.0 * s).max(4.0),
                        slant: SLANT,
                    };
                    fill_box(&mut img, plate, GLASS);
                    stroke_box(&mut img, plate, -2.2 * s, 0.3 * s, accent);
                    let bar = BoxSpec {
                        cx: cx - hw + PLATE_BAR_INSET * s,
                        cy,
                        hw: (PLATE_BAR_HALF * s).max(1.5),
                        hy: (hy - 7.0 * s).max(2.0),
                        r: (2.0 * s).max(1.0),
                        slant: SLANT,
                    };
                    fill_box(&mut img, bar, accent);
                    let mut cursor = cx - total_w * 0.5 + bar_shift * 0.5;
                    for g in glyphs {
                        if let Some(g) = g {
                            let top = (cy - g.height() as f32 * 0.5).round().max(0.0) as u32;
                            ink(&mut img, &g, cursor.round().max(0.0) as u32, top);
                            cursor += g.width() as f32;
                        } else {
                            segment(
                                &mut img,
                                (cursor + slash_w * 0.25, cy + text_h * 0.32),
                                (cursor + slash_w * 0.75, cy - text_h * 0.32),
                                (1.6 * s).max(1.0),
                                Rgba([255, 255, 255, 230]),
                            );
                            cursor += slash_w;
                        }
                    }
                }
            }
        }
        img
    }

    /// Reusable offscreen overlay surface (non-Windows CPU fallback).
    pub struct Surface {
        width: u32,
        height: u32,
        last: RgbaImage,
    }

    impl Surface {
        pub fn new(width: u32, height: u32) -> Self {
            Self {
                width,
                height,
                last: RgbaImage::new(width, height),
            }
        }

        pub fn render(&mut self, marks: &[Mark]) -> bool {
            self.last = draw(marks, self.width, self.height);
            true
        }

        pub fn readback(&mut self) -> Option<RgbaImage> {
            Some(self.last.clone())
        }

        #[cfg(test)]
        pub(super) fn icon_cache_bytes(&self) -> usize {
            cache_bytes().0
        }

        #[cfg(test)]
        pub(super) fn clear_caches(&mut self) {
            clear_cache();
        }
    }
}

#[cfg(test)]
mod tests {
    use image::Rgba;

    use super::{BEFORE, DONE, DROP, GLASS, GUESS, NEUTRAL, PICK, draw};
    use crate::guide::{Mark, Shape, Way, Words};

    const CARD: Mark = Mark::Pick((1000.0, 400.0, 1200.0, 600.0), Shape::Rounded);

    fn near_colour(pixel: &Rgba<u8>, target: Rgba<u8>, tolerance: u8) -> bool {
        pixel.0[3] >= 200 && (0..3).all(|i| pixel.0[i].abs_diff(target.0[i]) <= tolerance)
    }

    #[test]
    fn a_card_to_pick_is_framed_and_left_clear() {
        let picture = draw(&[CARD], 2370, 1333);
        let left_edge = (1000..1008).any(|x| near_colour(picture.get_pixel(x, 500), PICK, 40));
        assert!(left_edge, "the frame's left side carries the pick colour");
        assert_eq!(
            picture.get_pixel(1100, 500).0[3],
            0,
            "the card interior stays completely transparent"
        );
        assert_eq!(
            picture.get_pixel(970, 500).0[3],
            0,
            "nothing far outside the glow"
        );
    }

    #[test]
    fn slanted_marks_tilt_top_right_and_bottom_left() {
        let mark = Mark::Drop((451.5, 1027.5, 628.5, 1190.5), Shape::Slanted);
        let picture = draw(&[mark], 2370, 1333);
        // Near the top edge (y=1038), the card shifts right by ~13 px relative to centre,
        // so x=445 lies outside the slanted left edge while x=470 lies on/inside it.
        assert!(
            picture.get_pixel(445, 1038).0[3] < 40,
            "top-left outside slanted edge is clear"
        );
        assert!(
            picture.get_pixel(470, 1038).0[3] >= 140,
            "top-left along slanted edge is drawn"
        );
        // Near the bottom edge (y=1180), the card shifts left by ~13 px, so x=448 is
        // drawn while x=632 on the bottom-right lies outside.
        assert!(
            picture.get_pixel(448, 1180).0[3] >= 140,
            "bottom-left along slanted edge is drawn"
        );
        assert!(
            picture.get_pixel(632, 1180).0[3] < 40,
            "bottom-right outside slanted edge is clear"
        );
        // Centre carries the bright drop cross over the dark veil.
        let mid = picture.get_pixel(540, 1109);
        assert!(
            mid.0[3] >= 200 && mid.0[0] >= 200,
            "centred drop cross: {mid:?}"
        );
        // Frame carries the red drop colour.
        let red_edge = (440..465).any(|x| near_colour(picture.get_pixel(x, 1109), DROP, 50));
        assert!(red_edge, "slanted drop frame carries the drop colour");
    }

    #[test]
    fn the_marks_follow_the_windows_size() {
        // On a Full HD screen the measured (1000..1008, 500) lies near (810..817, 405).
        let picture = draw(&[CARD], 1920, 1080);
        let scaled_edge = (808..820).any(|x| near_colour(picture.get_pixel(x, 405), PICK, 50));
        assert!(scaled_edge, "the frame's left side scales to Full HD");
        assert_eq!(
            picture.get_pixel(1002, 500).0[3],
            0,
            "not where 2370 wide draws it"
        );
        let small = draw(&[CARD], 800, 450);
        assert!(
            small.pixels().all(|pixel| pixel.0[3] == 0),
            "a screen too small to read is not marked"
        );
    }

    #[test]
    fn a_student_expected_is_drawn_as_the_icon_in_a_slanted_frame() {
        let guess = Mark::Guess {
            student: 10005,
            middle: (365.0, 875.0),
            side: 116.0,
        };
        let picture = draw(&[guess], 2370, 1333);
        let gold_edge = (300..312).any(|x| near_colour(picture.get_pixel(x, 875), GUESS, 55));
        assert!(gold_edge, "the slanted frame carries the gold guess colour");
        assert_eq!(
            picture.get_pixel(365, 875).0[3],
            255,
            "the icon covers the \"?\""
        );
        // Outside the slanted top-left corner is transparent (clipped, not an upright square).
        assert!(
            picture.get_pixel(300, 822).0[3] < 40,
            "top-left outside slanted card is clipped"
        );
        assert_eq!(picture.get_pixel(365, 700).0[3], 0, "nothing above");
    }

    /// The rows to a student sought stand in a dark slanted pill at the foot of its
    /// portrait: white letters on dark ground, the portrait above and chevron below intact.
    #[test]
    fn the_rows_to_a_student_are_written_at_the_foot_of_its_icon() {
        let middle = (2232.0, 918.0);
        let seek = Mark::Seek {
            student: 10005,
            way: Way::Down,
            middle,
        };
        let with = |rows| draw(&[seek, Mark::Rows { rows, middle }], 2370, 1333);
        let (plain, two) = (draw(&[seek], 2370, 1333), with(2));
        let white = |picture: &image::RgbaImage| {
            let strip = (2185..2280).flat_map(|x| (936..976).map(move |y| (x, y)));
            strip
                .filter(|&(x, y)| {
                    let p = picture.get_pixel(x, y).0;
                    p[3] >= 240 && p[0] >= 230 && p[1] >= 230 && p[2] >= 230
                })
                .count()
        };
        assert!(white(&two) > 40, "letters: {} white pixels", white(&two));
        assert_eq!(
            two.get_pixel(2232, 900).0[3],
            255,
            "the portrait above the pill stays opaque"
        );
        assert!(
            plain.get_pixel(2232, 990).0[3] > 0 && two.get_pixel(2232, 995).0[3] > 0,
            "the chevron below stays visible"
        );
        // Another number draws different letters; two digits take more white ink.
        assert_ne!(two, with(3));
        let twelve = with(12);
        assert!(white(&twelve) > white(&two));
        // Scales down cleanly to Full HD.
        let small = draw(&[seek, Mark::Rows { rows: 2, middle }], 1920, 1080);
        assert_ne!(small.get_pixel(1808, 744).0[3], 0, "the icon's place");
    }

    fn say(words: Words) -> Mark {
        Mark::Say {
            words,
            at: (1322.0, 226.0),
            tall: 56.0,
        }
    }

    #[test]
    fn words_stand_on_a_dark_glass_plate_with_role_accent() {
        let kept = draw(&[say(Words::Kept)], 2370, 1333);
        // Plate stays to the right of `at.0` (only faint glow may touch immediately left).
        assert_eq!(kept.get_pixel(1305, 226).0[3], 0, "nothing far left of it");
        assert_eq!(kept.get_pixel(1380, 180).0[3], 0, "nothing above it");
        assert_eq!(kept.get_pixel(1380, 272).0[3], 0, "nothing under it");
        // Dark glass interior + white letters.
        let has_glass = (1340..1500).any(|x| near_colour(kept.get_pixel(x, 208), GLASS, 25));
        assert!(has_glass, "plate uses dark glass ground");
        let has_white = (1322..1720).any(|x| {
            (198..254).any(|y| {
                let p = kept.get_pixel(x, y).0;
                p[3] >= 240 && p[0] >= 230 && p[1] >= 230 && p[2] >= 230
            })
        });
        assert!(has_white, "the letters are white on the plate");
        // Role accent bar distinguishes Kept (DONE), Known (BEFORE), and Reading (NEUTRAL).
        for (words, accent) in [
            (Words::Kept, DONE),
            (Words::Known, BEFORE),
            (Words::Reading, NEUTRAL),
        ] {
            let pic = draw(&[say(words)], 2370, 1333);
            let has_accent = (1322..1355).any(|x| near_colour(pic.get_pixel(x, 226), accent, 45));
            assert!(has_accent, "{words:?} carries its role accent bar");
        }
    }

    #[test]
    fn the_ground_is_as_wide_as_the_words() {
        let at = |words| Mark::Say {
            words,
            at: (1635.0, 420.0),
            tall: 40.0,
        };
        let (read, unread) = (
            draw(&[at(Words::Read)], 2370, 1333),
            draw(&[at(Words::Unread)], 2370, 1333),
        );
        assert!(
            read.get_pixel(1795, 420).0[3] > 200,
            "six letters reach here"
        );
        assert!(unread.get_pixel(1795, 420).0[3] == 0, "two do not");
        assert!(unread.get_pixel(1660, 420).0[3] > 200);
    }

    #[test]
    fn words_follow_the_windows_size() {
        // On a Full HD screen the measured (1360, 226) lies near (1102, 183).
        let picture = draw(&[say(Words::Kept)], 1920, 1080);
        assert!(picture.get_pixel(1102, 183).0[3] >= 200);
        assert_eq!(
            picture.get_pixel(1420, 226).0[3],
            0,
            "not where 2370 wide draws it"
        );
    }

    #[test]
    fn words_about_a_middle_lie_as_far_to_either_side() {
        let note = |words| Mark::Note {
            words,
            middle: (1185.0, 196.0),
            tall: 52.0,
        };
        let picture = draw(&[note(Words::Fits)], 2370, 1333);
        let opaque: Vec<u32> = (0..2370)
            .filter(|&x| picture.get_pixel(x, 196).0[3] >= 200)
            .collect();
        let (left, right) = (opaque[0], opaque[opaque.len() - 1]);
        assert!(
            (1185 - left).abs_diff(right - 1185) <= 2,
            "{left} to {right}"
        );
        assert!(right - left > 260, "nine letters wide");
        assert!(
            (left..left + 20).any(|x| near_colour(picture.get_pixel(x, 196), DONE, 45)),
            "Fits carries DONE accent"
        );
        assert_eq!(picture.get_pixel(1185, 155).0[3], 0, "nothing far above");
        assert_eq!(picture.get_pixel(1185, 237).0[3], 0, "nothing far below");
        for words in [Words::Swap, Words::Change] {
            let picture = draw(&[note(words)], 2370, 1333);
            let left = (0..2370)
                .find(|&x| picture.get_pixel(x, 196).0[3] >= 200)
                .unwrap();
            assert!(
                (left..left + 20).any(|x| near_colour(picture.get_pixel(x, 196), PICK, 45)),
                "{words:?} carries PICK accent"
            );
        }
    }

    #[test]
    fn two_students_to_change_places_have_plate_frames_brackets_and_arrow() {
        let (left, right) = (
            (400.0, 300.0, 800.0, 1000.0),
            (1200.0, 300.0, 1600.0, 1000.0),
        );
        let picture = draw(&[Mark::Swap(left, right)], 2370, 1333);
        // Bottom name plate frames are pink while their interiors remain transparent.
        for x_edge in [402, 798, 1202, 1598] {
            let has_pink =
                (x_edge - 4..=x_edge + 4).any(|x| near_colour(picture.get_pixel(x, 930), PICK, 50));
            assert!(has_pink, "plate frame near x={x_edge}");
        }
        // Interiors of both the figures and the plates stay completely clear.
        for (x, y) in [
            (600, 600),
            (1000, 600),
            (1400, 600),
            (600, 930),
            (1400, 930),
        ] {
            assert_eq!(
                picture.get_pixel(x, y).0[3],
                0,
                "clear interior at ({x}, {y})"
            );
        }
        // Horizontal glowing double-headed arrow lies above the columns (y = 276).
        let pink_rows = |x: u32| {
            (240..310)
                .filter(|&y| {
                    let p = picture.get_pixel(x, y);
                    p.0[3] >= 180 && p.0[0] >= 180 && p.0[2] >= 120
                })
                .count()
        };
        assert!(pink_rows(1000) >= 8, "shaft at centre: {}", pink_rows(1000));
        assert!(pink_rows(610) > 0 && pink_rows(1390) > 0, "arrow tips");
        assert!(
            pink_rows(636) > pink_rows(1000) && pink_rows(1364) > pink_rows(1000),
            "arrowheads are wider than the shaft"
        );
        assert_eq!(
            pink_rows(580) + pink_rows(1420),
            0,
            "nothing past the middles"
        );
    }

    #[test]
    fn surface_clears_previous_dirty_regions_without_ghosting() {
        let mut surface = super::Surface::new(2370, 1333);
        let mark_a = Mark::Pick((400.0, 300.0, 600.0, 500.0), Shape::Rounded);
        let mark_b = Mark::Pick((1400.0, 700.0, 1600.0, 900.0), Shape::Rounded);

        assert!(surface.render(&[mark_a]), "first GPU render succeeds");
        let img_a = surface.readback().expect("first readback");
        assert!(
            (398..408).any(|x| img_a.get_pixel(x, 400).0[3] >= 200),
            "mark_a drawn"
        );

        // Move to mark_b: mark_a's previous pixels must be completely cleared.
        assert!(surface.render(&[mark_b]), "second GPU render succeeds");
        let img_b = surface.readback().expect("second readback");
        for y in 280..520 {
            for x in 380..620 {
                assert_eq!(img_b.get_pixel(x, y).0, [0, 0, 0, 0], "ghost at ({x}, {y})");
            }
        }
        assert!(
            (1398..1408).any(|x| img_b.get_pixel(x, 800).0[3] >= 200),
            "mark_b drawn"
        );
    }

    #[test]
    fn asset_cache_stays_bounded_by_lru_and_clears_on_release() {
        let mut surface = super::Surface::new(2370, 1333);
        let students = crate::cached_students();
        // Exercise the GPU portrait cache across 60 distinct students on an isolated Surface.
        for chunk in students.chunks(6).take(10) {
            let batch: Vec<Mark> = chunk
                .iter()
                .enumerate()
                .map(|(i, s)| Mark::Guess {
                    student: s.id,
                    middle: (365.0 + i as f32 * 133.0, 875.0),
                    side: 116.0,
                })
                .collect();
            assert!(surface.render(&batch));
        }
        let icon_bytes = surface.icon_cache_bytes();
        // At most MAX_ICON_CACHE (24) GPU bitmaps (each <= 256x256x4 = 256 KB -> <= 6 MB).
        let ceiling = super::MAX_ICON_CACHE * 256 * 256 * 4;
        assert!(
            icon_bytes > 0 && icon_bytes <= ceiling,
            "icon cache bytes {icon_bytes} exceeded LRU ceiling {ceiling}"
        );
        surface.clear_caches();
        assert_eq!(surface.icon_cache_bytes(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn overlay_ex_style_includes_click_through_and_dcomp_flags() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
            WS_EX_TOPMOST, WS_EX_TRANSPARENT,
        };

        let ex = super::d2d::overlay_ex_style();
        for (name, flag) in [
            ("WS_EX_TOPMOST", WS_EX_TOPMOST),
            ("WS_EX_LAYERED", WS_EX_LAYERED),
            ("WS_EX_TRANSPARENT", WS_EX_TRANSPARENT),
            ("WS_EX_NOACTIVATE", WS_EX_NOACTIVATE),
            ("WS_EX_TOOLWINDOW", WS_EX_TOOLWINDOW),
            ("WS_EX_NOREDIRECTIONBITMAP", WS_EX_NOREDIRECTIONBITMAP),
        ] {
            assert_ne!(ex & flag, 0, "overlay_ex_style must include {name}");
        }
        assert_eq!(ex, super::d2d::OVERLAY_EX_STYLE);
    }

    #[cfg(windows)]
    #[test]
    fn live_dcomp_overlay_passes_hit_test_through_to_underlying_window() {
        use std::{
            ptr::{null, null_mut},
            sync::mpsc,
            thread,
            time::Duration,
        };
        use windows_sys::{
            Win32::{
                Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
                UI::{
                    HiDpi::{
                        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
                    },
                    WindowsAndMessaging::{
                        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
                        HWND_TOPMOST, LWA_ALPHA, MSG, PM_REMOVE, PeekMessageW, RegisterClassW,
                        SWP_NOACTIVATE, SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetWindowPos,
                        UnregisterClassW, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
                        WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
                        WS_EX_TRANSPARENT, WS_POPUP, WindowFromPoint,
                    },
                },
            },
            w,
        };

        unsafe extern "system" fn solid_wndproc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            // SAFETY: delegates all messages to the default window procedure (`HTCLIENT`).
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }

        // Tiny on-screen rect where `bg` has LWA_ALPHA=1 (imperceptible, still hit-testable)
        // and `overlay` is below minimum scale (clears swapchain to alpha=0): zero flicker.
        const ORIGIN: (i32, i32) = (0, 0);
        const SIZE: (u32, u32) = (4, 4);
        const PROBE: POINT = POINT { x: 2, y: 2 };

        let (ready_tx, ready_rx) = mpsc::channel::<isize>();
        let (cmd_tx, cmd_rx) = mpsc::channel::<bool>();
        let (hit_tx, hit_rx) = mpsc::channel::<isize>();
        let bg_thread = thread::spawn(move || {
            // SAFETY: manages a temporary imperceptible hit-testable window owned by this thread.
            unsafe {
                SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                let cls_name = w!("RioOverlayHitTestTarget");
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(solid_wndproc),
                    lpszClassName: cls_name,
                    ..std::mem::zeroed()
                };
                RegisterClassW(&raw const wc);
                let bg = CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    cls_name,
                    null(),
                    WS_POPUP,
                    ORIGIN.0,
                    ORIGIN.1,
                    SIZE.0 as i32,
                    SIZE.1 as i32,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null(),
                );
                assert!(!bg.is_null(), "create underlying test window");
                SetLayeredWindowAttributes(bg, 0, 1, LWA_ALPHA);
                SetWindowPos(
                    bg,
                    HWND_TOPMOST,
                    ORIGIN.0,
                    ORIGIN.1,
                    SIZE.0 as i32,
                    SIZE.1 as i32,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                let mut msg: MSG = std::mem::zeroed();
                while PeekMessageW(&raw mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    DispatchMessageW(&raw const msg);
                }
                ready_tx.send(bg as isize).unwrap();
                while let Ok(probe) = cmd_rx.recv() {
                    while PeekMessageW(&raw mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                        DispatchMessageW(&raw const msg);
                    }
                    if !probe {
                        break;
                    }
                    let hit = WindowFromPoint(PROBE);
                    hit_tx.send(hit as isize).unwrap();
                }
                DestroyWindow(bg);
                UnregisterClassW(cls_name, null_mut());
            }
        });

        let bg_hwnd = ready_rx.recv().unwrap() as HWND;
        let mut overlay = super::Overlay::new().expect("create DirectComposition overlay window");
        let mark = vec![Mark::Pick((400.0, 300.0, 1200.0, 900.0), Shape::Rounded)];
        overlay.show(&mark, ORIGIN, SIZE);
        overlay.pump();
        thread::sleep(Duration::from_millis(20));
        overlay.pump();

        cmd_tx.send(true).unwrap();
        let hit = hit_rx.recv().unwrap() as HWND;
        assert_eq!(
            hit, bg_hwnd,
            "DirectComposition overlay must pass cross-thread WindowFromPoint through to the underlying window"
        );

        overlay.release_buffers();

        // Negative control: omitting `WS_EX_LAYERED` causes a cross-thread `WindowFromPoint`
        // probe to hit the overlay instead of the underlying window.
        // SAFETY: creates and destroys a temporary invisible control window on this thread.
        let non_layered = unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOREDIRECTIONBITMAP,
                w!("STATIC"),
                null(),
                WS_POPUP,
                ORIGIN.0,
                ORIGIN.1,
                SIZE.0 as i32,
                SIZE.1 as i32,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            );
            assert!(!hwnd.is_null(), "create non-layered control window");
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                ORIGIN.0,
                ORIGIN.1,
                SIZE.0 as i32,
                SIZE.1 as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            hwnd
        };
        overlay.pump();
        thread::sleep(Duration::from_millis(20));
        cmd_tx.send(true).unwrap();
        let blocked_hit = hit_rx.recv().unwrap() as HWND;
        // SAFETY: destroys the temporary control window created above.
        unsafe { DestroyWindow(non_layered) };
        assert_eq!(
            blocked_hit, non_layered,
            "without WS_EX_LAYERED, cross-thread WindowFromPoint is captured by the overlay"
        );

        let _ = cmd_tx.send(false);
        bg_thread.join().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn live_dcomp_overlay_handles_multiframe_resize_hide_and_release() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
            WS_EX_TOPMOST, WS_EX_TRANSPARENT,
        };

        let mut overlay = super::Overlay::new().expect("create DirectComposition overlay window");
        let ex = overlay.ex_style();
        for flag in [
            WS_EX_TOPMOST,
            WS_EX_LAYERED,
            WS_EX_TRANSPARENT,
            WS_EX_NOACTIVATE,
            WS_EX_TOOLWINDOW,
            WS_EX_NOREDIRECTIONBITMAP,
        ] {
            assert_ne!(
                ex & flag,
                0,
                "expected extended window style flag {flag:#x}"
            );
        }
        assert!(
            !overlay.has_gpu_buffers(),
            "GPU resources stay lazy until first show"
        );

        // Multi-frame updates simulating rapid battle-history scrolling (frame 1 -> 2 -> 3).
        let frame1 = vec![
            Mark::Pick((1600.0, 398.0, 2100.0, 520.0), Shape::Rounded),
            Mark::Say {
                words: Words::Unread,
                at: (1610.0, 420.0),
                tall: 40.0,
            },
        ];
        let frame2 = vec![
            Mark::Pick((1600.0, 573.0, 2100.0, 695.0), Shape::Rounded),
            Mark::Say {
                words: Words::Read,
                at: (1610.0, 595.0),
                tall: 40.0,
            },
        ];
        let frame3 = vec![
            Mark::Guess {
                student: 10005,
                middle: (365.0, 875.0),
                side: 116.0,
            },
            Mark::Rows {
                rows: 4,
                middle: (2232.0, 918.0),
            },
        ];

        // Position off-screen so live window test never visually flickers over user windows.
        let offscreen_origin = (-32000, -32000);
        overlay.show(&frame1, offscreen_origin, (1920, 1080));
        assert!(overlay.is_visible());
        assert!(overlay.has_gpu_buffers());
        assert_eq!(overlay.swapchain_size(), Some((1920, 1080)));

        overlay.show(&frame2, offscreen_origin, (1920, 1080));
        assert!(overlay.is_visible());
        assert_eq!(overlay.swapchain_size(), Some((1920, 1080)));

        overlay.show(&frame3, offscreen_origin, (1920, 1080));
        assert!(overlay.is_visible());
        assert_eq!(overlay.swapchain_size(), Some((1920, 1080)));

        // Resize triggers swapchain ResizeBuffers + D2D target bitmap recreation cleanly.
        overlay.show(&frame1, offscreen_origin, (2370, 1333));
        assert!(overlay.is_visible());
        assert_eq!(overlay.swapchain_size(), Some((2370, 1333)));

        // hide() hides the window WITHOUT tearing down GPU/SwapChain/DComp buffers or caches.
        let cached_before_hide = overlay.icon_cache_bytes();
        assert!(
            cached_before_hide > 0,
            "student portrait bitmap should be cached on GPU"
        );
        overlay.hide();
        assert!(!overlay.is_visible());
        assert!(
            overlay.has_gpu_buffers(),
            "hide() must preserve GPU/SwapChain buffers across transient transitions"
        );
        assert_eq!(
            overlay.icon_cache_bytes(),
            cached_before_hide,
            "hide() must preserve GPU portrait bitmap cache"
        );
        assert_eq!(overlay.swapchain_size(), Some((2370, 1333)));

        // Showing again reuses the warm swapchain immediately.
        overlay.show(&frame2, offscreen_origin, (2370, 1333));
        assert!(overlay.is_visible());
        assert!(overlay.has_gpu_buffers());

        // release_buffers() hides and tears down GPU/SwapChain/DComp/cache resources.
        overlay.release_buffers();
        assert!(!overlay.is_visible());
        assert!(
            !overlay.has_gpu_buffers(),
            "release_buffers() must drop GPU/SwapChain/DComp resources"
        );
        assert_eq!(overlay.icon_cache_bytes(), 0);
        assert_eq!(overlay.swapchain_size(), None);

        // Showing after release_buffers() cleanly re-initializes the pipeline.
        overlay.show(&frame3, offscreen_origin, (1920, 1080));
        assert!(overlay.is_visible());
        assert!(overlay.has_gpu_buffers());
        assert_eq!(overlay.swapchain_size(), Some((1920, 1080)));
        overlay.release_buffers();
    }

    #[test]
    fn ranking_progress_and_waiting_star_marks_render_non_empty() {
        use crate::{guide, ranking::RowStatus};
        let marks = guide::for_ranking(
            &[(390.6, RowStatus::Unread), (683.6, RowStatus::WaitingStar)],
            37,
        );
        let picture = draw(&marks, 1920, 1080);
        let opaque = picture.pixels().filter(|px| px.0[3] > 200).count();
        assert!(
            opaque > 500,
            "ranking progress and row badges must draw visible HUD pixels"
        );
    }
}
