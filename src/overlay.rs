//! The marks of `guide` drawn over the game in a Tactical HUD style: 10-degree slanted
//! rounded parallelograms matching Blue Archive's character cards and tabs, anti-aliased
//! SDF strokes with soft outer glow and dark contrast backing, dark-glass slanted word
//! plates with role-colored accent bars, and glowing tactical arrows. Shown in a click-
//! through layered window over the game (`Overlay`, on Windows).

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, PoisonError},
};

use image::{
    GrayImage, Rgba, RgbaImage,
    imageops::{self, FilterType},
};

use crate::{
    guide::{Mark, SEEK_SIDE, Shape, Way, Words},
    history::{Area, scale, spot},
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
const PLATE_GLOW_RADIUS: f32 = 10.0;
const PLATE_PAD_X: f32 = 0.44;
const PLATE_BAR_HALF: f32 = 4.0;
const PLATE_BAR_INSET: f32 = 10.0;

/// Swap arrow dimensions above two striker columns, on the measured screen.
const SWAP_OVER: f32 = 24.0;
const SWAP_HEAD_LONG: f32 = 40.0;
const SWAP_HEAD_HALF: f32 = 22.0;
const SWAP_SHAFT_RADIUS: f32 = 5.5;

/// The words' pictures (`data/words`, drawn by `make_refs`), in the order of `Words::ALL`.
const WORDS: [&[u8]; 9] = [
    include_bytes!("../data/words/reading.png"),
    include_bytes!("../data/words/kept.png"),
    include_bytes!("../data/words/known.png"),
    include_bytes!("../data/words/read.png"),
    include_bytes!("../data/words/unread.png"),
    include_bytes!("../data/words/reopen.png"),
    include_bytes!("../data/words/swap.png"),
    include_bytes!("../data/words/change.png"),
    include_bytes!("../data/words/fits.png"),
];

/// The digits and unit for the row distance badge (`data/words`, drawn by `make_refs`).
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
const ROWS_TALL: f32 = 30.0;

/// Precomputed lookup table for `(1.0 - t).powf(2.1)` across `t in [0, 1]`.
static GLOW_LUT: LazyLock<[f32; 257]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let t = i as f32 / 256.0;
        (1.0 - t).max(0.0).powf(2.1)
    })
});

#[inline]
fn glow_falloff(t: f32) -> f32 {
    let scaled = (t * 256.0).clamp(0.0, 256.0);
    let idx = scaled as usize;
    if idx >= 256 {
        return 0.0;
    }
    let frac = scaled - idx as f32;
    let a = GLOW_LUT[idx];
    let b = GLOW_LUT[idx + 1];
    a + (b - a) * frac
}

/// Decoded static PNG masks (9 words, 10 digits, 1 rows unit) loaded once.
struct DecodedAssets {
    words: [Option<GrayImage>; 9],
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

/// Cached portrait already composited over `ICON_GROUND` in premultiplied BGRA8.
/// Keeping only one pixel format halves icon cache memory; `PremulBgraTarget` copies
/// interior spans directly and scales premultiplied alpha along anti-aliased edges.
struct CachedIcon {
    side: u32,
    bgra: Box<[[u8; 4]]>,
}

/// Bounded LRU caps for overlay asset caches (at most ~10 student icons appear on one
/// frame, and only 9 HUD words + 11 digit/unit glyphs exist).
const MAX_ICON_CACHE: usize = 24;
const MAX_WORD_CACHE: usize = 12;
const MAX_DIGIT_CACHE: usize = 16;

struct LruEntry<V> {
    tick: u64,
    value: Arc<V>,
}

/// Cache for decoded/resized student portraits and resized HUD word/digit masks.
#[derive(Default)]
struct AssetCache {
    tick: u64,
    icons: HashMap<(i64, u32), LruEntry<CachedIcon>>,
    words: HashMap<(usize, u32, u32), LruEntry<GrayImage>>,
    digits: HashMap<(usize, u32, u32), LruEntry<GrayImage>>,
}

impl AssetCache {
    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn get<K: Eq + std::hash::Hash, V>(
        tick: &mut u64,
        map: &mut HashMap<K, LruEntry<V>>,
        key: &K,
    ) -> Option<Arc<V>> {
        let entry = map.get_mut(key)?;
        *tick = tick.wrapping_add(1);
        entry.tick = *tick;
        Some(Arc::clone(&entry.value))
    }

    fn insert<K: Eq + std::hash::Hash + Copy, V>(
        tick: &mut u64,
        map: &mut HashMap<K, LruEntry<V>>,
        key: K,
        value: Arc<V>,
        limit: usize,
    ) {
        if !map.contains_key(&key)
            && map.len() >= limit
            && let Some(oldest) = map.iter().min_by_key(|(_, e)| e.tick).map(|(k, _)| *k)
        {
            map.remove(&oldest);
        }
        *tick = tick.wrapping_add(1);
        map.insert(key, LruEntry { tick: *tick, value });
    }

    fn clear(&mut self) {
        self.icons.clear();
        self.icons.shrink_to_fit();
        self.words.clear();
        self.words.shrink_to_fit();
        self.digits.clear();
        self.digits.shrink_to_fit();
    }
}

static ASSET_CACHE: LazyLock<Mutex<AssetCache>> = LazyLock::new(Mutex::default);

/// Clears the decoded overlay asset caches (called when the overlay hides).
pub fn clear_cache() {
    let mut cache = ASSET_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    cache.clear();
}

/// Approximate heap bytes currently held by overlay decoded caches (icons, words, digits).
pub fn cache_bytes() -> (usize, usize, usize) {
    let cache = ASSET_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let icons: usize = cache.icons.values().map(|e| e.value.bgra.len() * 4).sum();
    let words: usize = cache
        .words
        .values()
        .map(|e| e.value.as_raw().capacity())
        .sum();
    let digits: usize = cache
        .digits
        .values()
        .map(|e| e.value.as_raw().capacity())
        .sum();
    (icons, words, digits)
}

fn cached_icon(student: i64, side: u32) -> Option<Arc<CachedIcon>> {
    {
        let mut cache = ASSET_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        let AssetCache { tick, icons, .. } = &mut *cache;
        if let Some(img) = AssetCache::get(tick, icons, &(student, side)) {
            return Some(img);
        }
    }
    let bytes = crate::icon(student)?;
    let icon = image::load_from_memory(bytes).ok()?.to_rgba8();
    let resized = imageops::resize(&icon, side, side, FilterType::Lanczos3);
    let n = (side as usize) * (side as usize);
    let mut bgra = Vec::with_capacity(n);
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
    let _ = cache.next_tick();
    let AssetCache { tick, icons, .. } = &mut *cache;
    AssetCache::insert(
        tick,
        icons,
        (student, side),
        Arc::clone(&entry),
        MAX_ICON_CACHE,
    );
    Some(entry)
}

fn cached_word(index: usize, wide: u32, high: u32) -> Option<Arc<GrayImage>> {
    {
        let mut cache = ASSET_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        let AssetCache { tick, words, .. } = &mut *cache;
        if let Some(img) = AssetCache::get(tick, words, &(index, wide, high)) {
            return Some(img);
        }
    }
    let base = DECODED_ASSETS.words[index].as_ref()?;
    let resized = Arc::new(imageops::resize(base, wide, high, FilterType::Triangle));
    let mut cache = ASSET_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let AssetCache { tick, words, .. } = &mut *cache;
    AssetCache::insert(
        tick,
        words,
        (index, wide, high),
        Arc::clone(&resized),
        MAX_WORD_CACHE,
    );
    Some(resized)
}

/// `index` 0..10 for digits '0'..='9', `10` for `ROWS_UNIT`.
fn cached_digit(index: usize, wide: u32, high: u32) -> Option<Arc<GrayImage>> {
    {
        let mut cache = ASSET_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        let AssetCache { tick, digits, .. } = &mut *cache;
        if let Some(img) = AssetCache::get(tick, digits, &(index, wide, high)) {
            return Some(img);
        }
    }
    let base = if index < 10 {
        DECODED_ASSETS.digits[index].as_ref()?
    } else {
        DECODED_ASSETS.rows_unit.as_ref()?
    };
    let resized = Arc::new(imageops::resize(base, wide, high, FilterType::Triangle));
    let mut cache = ASSET_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let AssetCache { tick, digits, .. } = &mut *cache;
    AssetCache::insert(
        tick,
        digits,
        (index, wide, high),
        Arc::clone(&resized),
        MAX_DIGIT_CACHE,
    );
    Some(resized)
}

/// Inclusive-start, exclusive-end pixel bounding box touched by rendered marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirtyRect {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

impl DirtyRect {
    fn union(a: Option<Self>, b: Option<Self>) -> Option<Self> {
        match (a, b) {
            (Some(a), Some(b)) => Some(Self {
                x0: a.x0.min(b.x0),
                y0: a.y0.min(b.y0),
                x1: a.x1.max(b.x1),
                y1: a.y1.max(b.y1),
            }),
            (a, b) => a.or(b),
        }
    }
}

/// Exact division by 255 with rounding for `v in 0..=65025`.
#[inline]
fn div255(v: u32) -> u8 {
    ((v + 128 + ((v + 128) >> 8)) >> 8) as u8
}

/// Straight-alpha Porter-Duff "source over" pixel compositing with fast paths for
/// transparent destinations and opaque sources.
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

/// Premultiplied BGRA8 source-over on two already-premultiplied `[b, g, r, a]` pixels.
#[inline]
fn over_premul_bgra(dst: &mut [u8; 4], src: [u8; 4]) {
    let sa = u32::from(src[3]);
    if sa == 0 {
        return;
    }
    if dst[3] == 0 || sa == 255 {
        *dst = src;
        return;
    }
    let inv_sa = 255 - sa;
    dst[0] = (u32::from(src[0]) + u32::from(div255(u32::from(dst[0]) * inv_sa))).min(255) as u8;
    dst[1] = (u32::from(src[1]) + u32::from(div255(u32::from(dst[1]) * inv_sa))).min(255) as u8;
    dst[2] = (u32::from(src[2]) + u32::from(div255(u32::from(dst[2]) * inv_sa))).min(255) as u8;
    dst[3] = (sa + u32::from(div255(u32::from(dst[3]) * inv_sa))).min(255) as u8;
}

/// Premultiplied BGRA8 Porter-Duff "source over" from straight RGBA8 source.
#[inline]
fn blend_premul_bgra(dst: &mut [u8; 4], src: Rgba<u8>) {
    over_premul_bgra(dst, to_premul_bgra(src));
}

/// Converts a premultiplied BGRA8 pixel back to straight RGBA8 (used only by the CPU
/// `RgbaTarget` path in tests/CLI so `CachedIcon` does not store a second RGBA buffer).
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

/// Scales a premultiplied BGRA8 pixel by coverage `factor in [0, 1]`.
#[inline]
fn scale_premul_bgra(p: [u8; 4], factor: f32) -> [u8; 4] {
    let m = (factor.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    [
        div255(u32::from(p[0]) * m),
        div255(u32::from(p[1]) * m),
        div255(u32::from(p[2]) * m),
        div255(u32::from(p[3]) * m),
    ]
}

/// Abstract pixel target allowing the Tactical HUD rasterizer to draw directly into
/// either an `RgbaImage` (`overlay::draw`) or a persistent Windows BGRA8 DIBSection
/// (`Overlay::show`) with zero intermediate copies.
trait PixelTarget {
    fn dimensions(&self) -> (u32, u32);
    fn mark_dirty(&mut self, rect: DirtyRect);
    fn finish_mark(&mut self);
    fn row_mut(&mut self, y: u32) -> &mut [[u8; 4]];
    fn blend_px(dst: &mut [u8; 4], src: Rgba<u8>);
    fn blend_premul_px(dst: &mut [u8; 4], src_bgra: [u8; 4], src_straight: Rgba<u8>);
    fn blend_premul_only(dst: &mut [u8; 4], src_bgra: [u8; 4]);
    fn blend_premul_masked(dst: &mut [u8; 4], src_bgra: [u8; 4], mask: f32);
}

struct RgbaTarget<'a> {
    width: u32,
    height: u32,
    raw: &'a mut [u8],
}

impl PixelTarget for RgbaTarget<'_> {
    #[inline]
    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    #[inline]
    fn mark_dirty(&mut self, _rect: DirtyRect) {}

    #[inline]
    fn finish_mark(&mut self) {}

    #[inline]
    fn row_mut(&mut self, y: u32) -> &mut [[u8; 4]] {
        let w = self.width as usize;
        let off = y as usize * w * 4;
        self.raw[off..off + w * 4].as_chunks_mut::<4>().0
    }

    #[inline]
    fn blend_px(dst: &mut [u8; 4], src: Rgba<u8>) {
        blend_straight(dst, src);
    }

    #[inline]
    fn blend_premul_px(dst: &mut [u8; 4], _src_bgra: [u8; 4], src_straight: Rgba<u8>) {
        blend_straight(dst, src_straight);
    }

    #[inline]
    fn blend_premul_only(dst: &mut [u8; 4], src_bgra: [u8; 4]) {
        blend_straight(dst, from_premul_bgra(src_bgra));
    }

    #[inline]
    fn blend_premul_masked(dst: &mut [u8; 4], src_bgra: [u8; 4], mask: f32) {
        blend_straight(dst, with_alpha(from_premul_bgra(src_bgra), mask));
    }
}

struct PremulBgraTarget<'a> {
    width: u32,
    height: u32,
    raw: &'a mut [u8],
    current_mark: Option<DirtyRect>,
    dirty: Vec<DirtyRect>,
}

impl PremulBgraTarget<'_> {
    fn dirty_union(&self) -> Option<DirtyRect> {
        self.dirty
            .iter()
            .copied()
            .fold(None, |acc, r| DirtyRect::union(acc, Some(r)))
    }
}

impl PixelTarget for PremulBgraTarget<'_> {
    #[inline]
    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    #[inline]
    fn mark_dirty(&mut self, rect: DirtyRect) {
        if rect.x0 < rect.x1 && rect.y0 < rect.y1 {
            self.current_mark = DirtyRect::union(self.current_mark, Some(rect));
        }
    }

    #[inline]
    fn finish_mark(&mut self) {
        if let Some(rect) = self.current_mark.take() {
            self.dirty.push(rect);
        }
    }

    #[inline]
    fn row_mut(&mut self, y: u32) -> &mut [[u8; 4]] {
        let w = self.width as usize;
        let off = y as usize * w * 4;
        self.raw[off..off + w * 4].as_chunks_mut::<4>().0
    }

    #[inline]
    fn blend_px(dst: &mut [u8; 4], src: Rgba<u8>) {
        blend_premul_bgra(dst, src);
    }

    #[inline]
    fn blend_premul_px(dst: &mut [u8; 4], src_bgra: [u8; 4], _src_straight: Rgba<u8>) {
        over_premul_bgra(dst, src_bgra);
    }

    #[inline]
    fn blend_premul_only(dst: &mut [u8; 4], src_bgra: [u8; 4]) {
        over_premul_bgra(dst, src_bgra);
    }

    #[inline]
    fn blend_premul_masked(dst: &mut [u8; 4], src_bgra: [u8; 4], mask: f32) {
        over_premul_bgra(dst, scale_premul_bgra(src_bgra, mask));
    }
}

/// Clears only `rects` inside a `width`-wide 32-bit pixel buffer.
fn clear_rects_bgra(raw: &mut [u8], width: u32, height: u32, rects: &[DirtyRect]) {
    let stride = width as usize * 4;
    for &rect in rects {
        let x0 = rect.x0.min(width) as usize;
        let x1 = rect.x1.min(width) as usize;
        let y0 = rect.y0.min(height) as usize;
        let y1 = rect.y1.min(height) as usize;
        if x0 >= x1 || y0 >= y1 {
            continue;
        }
        let row_len = (x1 - x0) * 4;
        for y in y0..y1 {
            let off = y * stride + x0 * 4;
            raw[off..off + row_len].fill(0);
        }
    }
}

/// Reusable premultiplied BGRA8 overlay surface with per-mark dirty-rectangle clearing,
/// matching the exact persistent DIBSection rendering path used by `Overlay` on Windows.
pub struct Surface {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    prev_dirty: Vec<DirtyRect>,
}

impl Surface {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![0u8; width as usize * height as usize * 4],
            prev_dirty: Vec::new(),
        }
    }

    /// Clears only the previous frame's per-mark dirty regions and renders `marks`
    /// directly in premultiplied BGRA8, returning the union dirty rectangle to upload.
    pub fn render(&mut self, marks: &[Mark]) -> Option<DirtyRect> {
        let prev_union = self
            .prev_dirty
            .iter()
            .copied()
            .fold(None, |acc, r| DirtyRect::union(acc, Some(r)));
        clear_rects_bgra(&mut self.pixels, self.width, self.height, &self.prev_dirty);
        let mut target = PremulBgraTarget {
            width: self.width,
            height: self.height,
            raw: &mut self.pixels,
            current_mark: None,
            dirty: Vec::with_capacity(marks.len()),
        };
        draw_into(marks, &mut target);
        let new_union = target.dirty_union();
        self.prev_dirty = target.dirty;
        DirtyRect::union(prev_union, new_union)
    }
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
fn stroke_cov(d: f32, inner_d: f32, outer_d: f32) -> f32 {
    let outer = (0.5 - (d - outer_d)).clamp(0.0, 1.0);
    let inner = (0.5 - (d - inner_d)).clamp(0.0, 1.0);
    (outer - inner).clamp(0.0, 1.0)
}

/// Signed distance to a line segment `a`..`b`.
#[inline]
fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let (pax, pay) = (px - ax, py - ay);
    let (bax, bay) = (bx - ax, by - ay);
    let denom = bax * bax + bay * bay;
    let h = if denom > 1e-6 {
        ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (dx, dy) = (pax - bax * h, pay - bay * h);
    (dx * dx + dy * dy).sqrt()
}

/// Signed distance to a triangle (negative inside, positive outside).
#[inline]
fn sd_triangle(px: f32, py: f32, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32)) -> f32 {
    let (e0x, e0y) = (p1.0 - p0.0, p1.1 - p0.1);
    let (e1x, e1y) = (p2.0 - p1.0, p2.1 - p1.1);
    let (e2x, e2y) = (p0.0 - p2.0, p0.1 - p2.1);
    let (v0x, v0y) = (px - p0.0, py - p0.1);
    let (v1x, v1y) = (px - p1.0, py - p1.1);
    let (v2x, v2y) = (px - p2.0, py - p2.1);
    let proj = |vx: f32, vy: f32, ex: f32, ey: f32| {
        let h = ((vx * ex + vy * ey) / (ex * ex + ey * ey).max(1e-6)).clamp(0.0, 1.0);
        let (dx, dy) = (vx - ex * h, vy - ey * h);
        dx * dx + dy * dy
    };
    let s = (e0x * e2y - e0y * e2x).signum();
    let d0 = (proj(v0x, v0y, e0x, e0y), s * (v0x * e0y - v0y * e0x));
    let d1 = (proj(v1x, v1y, e1x, e1y), s * (v1x * e1y - v1y * e1x));
    let d2 = (proj(v2x, v2y, e2x, e2y), s * (v2x * e2y - v2y * e2x));
    -d0.0.min(d1.0).min(d2.0).sqrt() * d0.1.min(d1.1).min(d2.1).signum()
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
    fn bounds(&self, pad: f32, width: u32, height: u32) -> (u32, u32, u32, u32) {
        let pad_x = pad + self.slant.abs() * self.hy + 2.0;
        let pad_y = pad + 2.0;
        let x0 = (self.cx - self.hw - pad_x).floor().max(0.0) as u32;
        let y0 = (self.cy - self.hy - pad_y).floor().max(0.0) as u32;
        let x1 = (self.cx + self.hw + pad_x).ceil().min(width as f32) as u32;
        let y1 = (self.cy + self.hy + pad_y).ceil().min(height as f32) as u32;
        (x0, y0, x1, y1)
    }

    /// Signed distance from `(px, py)` to this rounded parallelogram (0 slant = upright rect).
    /// Avoids `sqrt()` for all straight-edge and interior pixels (only the 4 rounded corner
    /// quadrants evaluate `sqrt`).
    #[inline]
    fn sd_fast(&self, px: f32, py: f32, r: f32, inv_hypot: f32) -> f32 {
        let dx = px - self.cx;
        let dy = py - self.cy;
        let ux = dx + self.slant * dy;
        let qx = ux.abs() - (self.hw - r);
        let qy = dy.abs() - (self.hy - r);
        let d = if qx > 0.0 && qy > 0.0 {
            (qx * qx + qy * qy).sqrt() - r
        } else {
            qx.max(qy) - r
        };
        // Compensate horizontal shear on slanted side edges so stroke thickness stays uniform.
        if qx > qy && self.slant != 0.0 {
            d * inv_hypot
        } else {
            d
        }
    }

    #[inline]
    fn precompute(&self) -> (f32, f32, f32) {
        let r = self.r.min(self.hw).min(self.hy).max(0.0);
        let hypot = (1.0 + self.slant * self.slant).sqrt();
        (r, hypot, 1.0 / hypot)
    }

    /// Horizontal range `[skip_x0, skip_x1)` on scanline `y` guaranteed to satisfy
    /// `sd(x + 0.5, y + 0.5) < -margin`, allowing ring/stroke passes to skip empty interiors.
    #[inline]
    fn inner_skip(&self, y: u32, margin: f32, r: f32, hypot: f32, x0: u32, x1: u32) -> (u32, u32) {
        let dy = (y as f32 + 0.5) - self.cy;
        if dy.abs() >= self.hy - r - margin {
            return (x1, x1);
        }
        let inner_hx = self.hw - r - margin * hypot;
        if inner_hx <= 1.0 {
            return (x1, x1);
        }
        let mid_x = self.cx - self.slant * dy;
        let sx0 = ((mid_x - inner_hx).ceil() as i32).clamp(x0 as i32, x1 as i32) as u32;
        let sx1 = ((mid_x + inner_hx - 1.0).floor() as i32).clamp(sx0 as i32, x1 as i32) as u32;
        (sx0, sx1)
    }
}

struct Canvas<'a, T: PixelTarget> {
    target: &'a mut T,
    scale: f32,
}

impl<T: PixelTarget> Canvas<'_, T> {
    #[inline]
    fn pt(&self, point: (f32, f32)) -> (f32, f32) {
        spot(self.target.dimensions(), self.scale, point)
    }

    /// Converts a measured `Area` and `Shape` into a pixel-space `BoxSpec`.
    fn box_of(&self, (left, top, right, bottom): Area, shape: Shape) -> BoxSpec {
        let (x0, y0) = self.pt((left, top));
        let (x1, y1) = self.pt((right, bottom));
        let (hw, hy) = (((x1 - x0) / 2.0).max(1.0), ((y1 - y0) / 2.0).max(1.0));
        let (slant, r) = match shape {
            Shape::Slanted => (
                SLANT,
                (hy * 0.24).clamp(5.0 * self.scale, 12.0 * self.scale),
            ),
            Shape::Rounded => (
                0.0,
                (hw.min(hy) * 0.16).clamp(8.0 * self.scale, 16.0 * self.scale),
            ),
        };
        BoxSpec {
            cx: (x0 + x1) / 2.0,
            cy: (y0 + y1) / 2.0,
            hw,
            hy,
            r,
            slant,
        }
    }

    fn fill_box(&mut self, spec: BoxSpec, colour: Rgba<u8>) {
        let (w, h) = self.target.dimensions();
        let (x0, y0, x1, y1) = spec.bounds(1.5, w, h);
        self.target.mark_dirty(DirtyRect { x0, y0, x1, y1 });
        let (r, hypot, inv_hypot) = spec.precompute();
        let premul = to_premul_bgra(colour);
        for y in y0..y1 {
            let py = y as f32 + 0.5;
            let (sx0, sx1) = spec.inner_skip(y, 1.5, r, hypot, x0, x1);
            let row = self.target.row_mut(y);
            for x in x0..sx0 {
                let cov = (0.5 - spec.sd_fast(x as f32 + 0.5, py, r, inv_hypot)).clamp(0.0, 1.0);
                if cov > 0.0 {
                    T::blend_px(&mut row[x as usize], with_alpha(colour, cov));
                }
            }
            for px in &mut row[sx0 as usize..sx1 as usize] {
                T::blend_premul_px(px, premul, colour);
            }
            for x in sx1..x1 {
                let cov = (0.5 - spec.sd_fast(x as f32 + 0.5, py, r, inv_hypot)).clamp(0.0, 1.0);
                if cov > 0.0 {
                    T::blend_px(&mut row[x as usize], with_alpha(colour, cov));
                }
            }
        }
    }

    /// Draws an anti-aliased stroke spanning `[inner_d, outer_d]` relative to the box contour.
    fn stroke_box(&mut self, spec: BoxSpec, inner_d: f32, outer_d: f32, colour: Rgba<u8>) {
        let (w, h) = self.target.dimensions();
        let (x0, y0, x1, y1) = spec.bounds(outer_d.max(0.0) + 2.0, w, h);
        self.target.mark_dirty(DirtyRect { x0, y0, x1, y1 });
        let (r, hypot, inv_hypot) = spec.precompute();
        let skip_margin = (-inner_d).max(0.0) + 1.5;
        let d_min = inner_d - 0.5;
        let d_max = outer_d + 0.5;
        for y in y0..y1 {
            let py = y as f32 + 0.5;
            let (sx0, sx1) = spec.inner_skip(y, skip_margin, r, hypot, x0, x1);
            let row = self.target.row_mut(y);
            for x in x0..sx0 {
                let d = spec.sd_fast(x as f32 + 0.5, py, r, inv_hypot);
                if d > d_min && d < d_max {
                    let cov = stroke_cov(d, inner_d, outer_d);
                    if cov > 0.0 {
                        T::blend_px(&mut row[x as usize], with_alpha(colour, cov));
                    }
                }
            }
            for x in sx1..x1 {
                let d = spec.sd_fast(x as f32 + 0.5, py, r, inv_hypot);
                if d > d_min && d < d_max {
                    let cov = stroke_cov(d, inner_d, outer_d);
                    if cov > 0.0 {
                        T::blend_px(&mut row[x as usize], with_alpha(colour, cov));
                    }
                }
            }
        }
    }

    /// Tactical HUD frame in a single fused SDF pass backed by a precomputed 1D distance
    /// LUT (soft outer glow, dark contrast backing, vivid role stroke, and white core).
    /// When `interior_fill` is `Some(fill)`, fills the box interior (`d <= inner_clip`) in
    /// the same pass with zero extra SDF evaluations.
    fn frame_box_with_fill(
        &mut self,
        spec: BoxSpec,
        colour: Rgba<u8>,
        thick: f32,
        interior_fill: Option<Rgba<u8>>,
    ) {
        const LUT_N: usize = 256;
        let t = (thick * self.scale).max(2.0);
        let glow = (GLOW_RADIUS * self.scale).max(4.0);
        let rim = (1.5 * self.scale).max(1.0);
        let inner_clip = -t - rim;
        let outer_colour = 0.5 * self.scale;
        let core_in = -t * 0.45;
        let core_out = -t * 0.15;

        let d_min = inner_clip - 0.75;
        let d_max = glow + 0.25;
        let span = d_max - d_min;
        let inv_span = (LUT_N - 1) as f32 / span;
        let mut lut_straight = [Rgba([0u8, 0, 0, 0]); LUT_N];
        let mut lut_bgra = [[0u8; 4]; LUT_N];
        for i in 0..LUT_N {
            let d = d_min + (i as f32) * (span / (LUT_N - 1) as f32);
            let mut acc = [0u8; 4];
            if let Some(fill) = interior_fill {
                let fcov = (0.5 - d).clamp(0.0, 1.0);
                if fcov > 0.0 {
                    blend_straight(&mut acc, with_alpha(fill, fcov));
                }
            }
            if d >= inner_clip {
                let ad = d.abs();
                if ad < glow {
                    let g = glow_falloff(ad / glow) * 0.50;
                    if g > 0.002 {
                        blend_straight(&mut acc, with_alpha(colour, g));
                    }
                }
            }
            let back_cov = stroke_cov(d, inner_clip, rim);
            if back_cov > 0.0 {
                blend_straight(&mut acc, with_alpha(BACKING, back_cov));
            }
            let col_cov = stroke_cov(d, -t, outer_colour);
            if col_cov > 0.0 {
                blend_straight(&mut acc, with_alpha(colour, col_cov));
            }
            let core_cov = stroke_cov(d, core_in, core_out);
            if core_cov > 0.0 {
                blend_straight(&mut acc, with_alpha(WHITE_CORE, core_cov));
            }
            lut_straight[i] = Rgba(acc);
            lut_bgra[i] = to_premul_bgra(Rgba(acc));
        }

        let (w, h) = self.target.dimensions();
        let (x0, y0, x1, y1) = spec.bounds(glow + 2.0, w, h);
        self.target.mark_dirty(DirtyRect { x0, y0, x1, y1 });
        let (r, hypot, inv_hypot) = spec.precompute();
        let skip_margin = (-d_min) + 0.5;
        let fill_bgra = interior_fill.map(to_premul_bgra);

        for y in y0..y1 {
            let py = y as f32 + 0.5;
            let (sx0, sx1) = spec.inner_skip(y, skip_margin, r, hypot, x0, x1);
            let row = self.target.row_mut(y);
            for x in x0..sx0 {
                let d = spec.sd_fast(x as f32 + 0.5, py, r, inv_hypot);
                if d <= d_min {
                    if let (Some(fill), Some(bgra)) = (interior_fill, fill_bgra) {
                        T::blend_premul_px(&mut row[x as usize], bgra, fill);
                    }
                } else if d < d_max {
                    let idx = ((d - d_min) * inv_span + 0.5) as usize;
                    T::blend_premul_px(&mut row[x as usize], lut_bgra[idx], lut_straight[idx]);
                }
            }
            if let (Some(fill), Some(bgra)) = (interior_fill, fill_bgra) {
                for px in &mut row[sx0 as usize..sx1 as usize] {
                    T::blend_premul_px(px, bgra, fill);
                }
            }
            for x in sx1..x1 {
                let d = spec.sd_fast(x as f32 + 0.5, py, r, inv_hypot);
                if d <= d_min {
                    if let (Some(fill), Some(bgra)) = (interior_fill, fill_bgra) {
                        T::blend_premul_px(&mut row[x as usize], bgra, fill);
                    }
                } else if d < d_max {
                    let idx = ((d - d_min) * inv_span + 0.5) as usize;
                    T::blend_premul_px(&mut row[x as usize], lut_bgra[idx], lut_straight[idx]);
                }
            }
        }
    }

    fn frame_box(&mut self, spec: BoxSpec, colour: Rgba<u8>, thick: f32) {
        self.frame_box_with_fill(spec, colour, thick, None);
    }

    /// Fused single-pass dark-glass plate with outer glow and crisp border stroke,
    /// using a 1D distance LUT for the border/glow and direct span fill for the interior.
    fn plate_box(&mut self, spec: BoxSpec, glow_radius: f32, fill: Rgba<u8>, stroke: Rgba<u8>) {
        const LUT_N: usize = 256;
        let inner_clip = -2.0 * self.scale;
        let stroke_in = -2.2 * self.scale;
        let stroke_out = 0.3 * self.scale;
        let d_min = stroke_in.min(inner_clip) - 0.75;
        let d_max = glow_radius + 0.25;
        let span = d_max - d_min;
        let inv_span = (LUT_N - 1) as f32 / span;
        let mut lut_straight = [Rgba([0u8, 0, 0, 0]); LUT_N];
        let mut lut_bgra = [[0u8; 4]; LUT_N];
        for i in 0..LUT_N {
            let d = d_min + (i as f32) * (span / (LUT_N - 1) as f32);
            let mut acc = [0u8; 4];
            if d >= inner_clip {
                let ad = d.abs();
                if ad < glow_radius {
                    let g = glow_falloff(ad / glow_radius) * 0.38;
                    if g > 0.002 {
                        blend_straight(&mut acc, with_alpha(stroke, g));
                    }
                }
            }
            let fill_cov = (0.5 - d).clamp(0.0, 1.0);
            if fill_cov > 0.0 {
                blend_straight(&mut acc, with_alpha(fill, fill_cov));
            }
            let scov = stroke_cov(d, stroke_in, stroke_out);
            if scov > 0.0 {
                blend_straight(&mut acc, with_alpha(stroke, scov));
            }
            lut_straight[i] = Rgba(acc);
            lut_bgra[i] = to_premul_bgra(Rgba(acc));
        }

        let (w, h) = self.target.dimensions();
        let (x0, y0, x1, y1) = spec.bounds(glow_radius + 2.0, w, h);
        self.target.mark_dirty(DirtyRect { x0, y0, x1, y1 });
        let (r, hypot, inv_hypot) = spec.precompute();
        let skip_margin = (-d_min) + 0.5;
        let fill_bgra = to_premul_bgra(fill);

        for y in y0..y1 {
            let py = y as f32 + 0.5;
            let (sx0, sx1) = spec.inner_skip(y, skip_margin, r, hypot, x0, x1);
            let row = self.target.row_mut(y);
            for x in x0..sx0 {
                let d = spec.sd_fast(x as f32 + 0.5, py, r, inv_hypot);
                if d <= d_min {
                    T::blend_premul_px(&mut row[x as usize], fill_bgra, fill);
                } else if d < d_max {
                    let idx = ((d - d_min) * inv_span + 0.5) as usize;
                    T::blend_premul_px(&mut row[x as usize], lut_bgra[idx], lut_straight[idx]);
                }
            }
            for px in &mut row[sx0 as usize..sx1 as usize] {
                T::blend_premul_px(px, fill_bgra, fill);
            }
            for x in sx1..x1 {
                let d = spec.sd_fast(x as f32 + 0.5, py, r, inv_hypot);
                if d <= d_min {
                    T::blend_premul_px(&mut row[x as usize], fill_bgra, fill);
                } else if d < d_max {
                    let idx = ((d - d_min) * inv_span + 0.5) as usize;
                    T::blend_premul_px(&mut row[x as usize], lut_bgra[idx], lut_straight[idx]);
                }
            }
        }
    }

    /// Student portrait clipped cleanly inside a slanted rounded box using pre-composited
    /// cached portrait textures.
    fn clipped_icon(&mut self, student: i64, spec: BoxSpec) {
        let side = ((spec.hw + spec.slant.abs() * spec.hy) * 2.0)
            .max(spec.hy * 2.0)
            .ceil()
            .max(1.0) as u32;
        let Some(icon) = cached_icon(student, side) else {
            self.fill_box(spec, ICON_GROUND);
            return;
        };
        let ox = (spec.cx - side as f32 / 2.0).round() as i32;
        let oy = (spec.cy - side as f32 / 2.0).round() as i32;
        let (w, h) = self.target.dimensions();
        let (bx0, by0, bx1, by1) = spec.bounds(1.5, w, h);
        self.target.mark_dirty(DirtyRect {
            x0: bx0,
            y0: by0,
            x1: bx1,
            y1: by1,
        });
        let (r, hypot, inv_hypot) = spec.precompute();
        let stride = icon.side as usize;
        let ground_bgra = to_premul_bgra(ICON_GROUND);

        for py in by0..by1 {
            let sy = py as i32 - oy;
            let row_off = if sy >= 0 && (sy as u32) < side {
                Some(sy as usize * stride)
            } else {
                None
            };
            let py_f = py as f32 + 0.5;
            let (sx0, sx1) = spec.inner_skip(py, 1.5, r, hypot, bx0, bx1);
            let row = self.target.row_mut(py);
            for px in bx0..sx0 {
                let mask =
                    (0.5 - spec.sd_fast(px as f32 + 0.5, py_f, r, inv_hypot)).clamp(0.0, 1.0);
                if mask > 0.0 {
                    let bgra = match row_off {
                        Some(ro) => {
                            let sx = px as i32 - ox;
                            if sx >= 0 && (sx as u32) < side {
                                icon.bgra[ro + sx as usize]
                            } else {
                                ground_bgra
                            }
                        }
                        None => ground_bgra,
                    };
                    T::blend_premul_masked(&mut row[px as usize], bgra, mask);
                }
            }
            if let Some(ro) = row_off {
                let copy_x0 = (ox.max(sx0 as i32)).min(sx1 as i32) as u32;
                let copy_x1 = ((ox + side as i32).max(copy_x0 as i32)).min(sx1 as i32) as u32;
                for px in sx0..copy_x0 {
                    T::blend_premul_px(&mut row[px as usize], ground_bgra, ICON_GROUND);
                }
                let src_start = ro + (copy_x0 as i32 - ox) as usize;
                for (dst_px, &bgra) in row[copy_x0 as usize..copy_x1 as usize]
                    .iter_mut()
                    .zip(&icon.bgra[src_start..])
                {
                    T::blend_premul_only(dst_px, bgra);
                }
                for px in copy_x1..sx1 {
                    T::blend_premul_px(&mut row[px as usize], ground_bgra, ICON_GROUND);
                }
            } else {
                for px in &mut row[sx0 as usize..sx1 as usize] {
                    T::blend_premul_px(px, ground_bgra, ICON_GROUND);
                }
            }
            for px in sx1..bx1 {
                let mask =
                    (0.5 - spec.sd_fast(px as f32 + 0.5, py_f, r, inv_hypot)).clamp(0.0, 1.0);
                if mask > 0.0 {
                    let bgra = match row_off {
                        Some(ro) => {
                            let sx = px as i32 - ox;
                            if sx >= 0 && (sx as u32) < side {
                                icon.bgra[ro + sx as usize]
                            } else {
                                ground_bgra
                            }
                        }
                        None => ground_bgra,
                    };
                    T::blend_premul_masked(&mut row[px as usize], bgra, mask);
                }
            }
        }
    }

    fn segment(&mut self, a: (f32, f32), b: (f32, f32), radius: f32, colour: Rgba<u8>) {
        let (w, h) = self.target.dimensions();
        let pad = radius + 2.0;
        let x0 = (a.0.min(b.0) - pad).floor().max(0.0) as u32;
        let y0 = (a.1.min(b.1) - pad).floor().max(0.0) as u32;
        let x1 = (a.0.max(b.0) + pad).ceil().min(w as f32) as u32;
        let y1 = (a.1.max(b.1) + pad).ceil().min(h as f32) as u32;
        self.target.mark_dirty(DirtyRect { x0, y0, x1, y1 });
        // Fast path for axis-aligned horizontal segments (swap shaft & corner arms):
        // interior columns have constant `|py - a.1|` with zero `sqrt()`.
        if (a.1 - b.1).abs() < 1e-4 {
            let (lx, rx) = (a.0.min(b.0), a.0.max(b.0));
            let mid_x0 = (lx.ceil() as i32).clamp(x0 as i32, x1 as i32) as u32;
            let mid_x1 = (rx.floor() as i32).clamp(mid_x0 as i32, x1 as i32) as u32;
            for y in y0..y1 {
                let py = y as f32 + 0.5;
                let dy = (py - a.1).abs();
                let cov_mid = (0.5 - (dy - radius)).clamp(0.0, 1.0);
                let row = self.target.row_mut(y);
                for x in x0..mid_x0 {
                    let d = sd_segment(x as f32 + 0.5, py, a.0, a.1, b.0, b.1) - radius;
                    let cov = (0.5 - d).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        T::blend_px(&mut row[x as usize], with_alpha(colour, cov));
                    }
                }
                if cov_mid > 0.0 {
                    let c = with_alpha(colour, cov_mid);
                    let p = to_premul_bgra(c);
                    for px in &mut row[mid_x0 as usize..mid_x1 as usize] {
                        T::blend_premul_px(px, p, c);
                    }
                }
                for x in mid_x1..x1 {
                    let d = sd_segment(x as f32 + 0.5, py, a.0, a.1, b.0, b.1) - radius;
                    let cov = (0.5 - d).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        T::blend_px(&mut row[x as usize], with_alpha(colour, cov));
                    }
                }
            }
            return;
        }
        let max_d_sq = (radius + 0.75) * (radius + 0.75);
        let (bax, bay) = (b.0 - a.0, b.1 - a.1);
        let inv_denom = 1.0 / (bax * bax + bay * bay).max(1e-6);
        for y in y0..y1 {
            let py = y as f32 + 0.5;
            let pay = py - a.1;
            let row = self.target.row_mut(y);
            for x in x0..x1 {
                let pax = (x as f32 + 0.5) - a.0;
                let h = ((pax * bax + pay * bay) * inv_denom).clamp(0.0, 1.0);
                let (dx, dy) = (pax - bax * h, pay - bay * h);
                let d_sq = dx * dx + dy * dy;
                if d_sq < max_d_sq {
                    let cov = (0.5 - (d_sq.sqrt() - radius)).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        T::blend_px(&mut row[x as usize], with_alpha(colour, cov));
                    }
                }
            }
        }
    }

    fn triangle(
        &mut self,
        p0: (f32, f32),
        p1: (f32, f32),
        p2: (f32, f32),
        round: f32,
        outline: Option<(f32, Rgba<u8>)>,
        fill: Rgba<u8>,
    ) {
        let (w, h) = self.target.dimensions();
        let pad = round + outline.map_or(0.0, |(o, _)| o) + 3.0;
        let x0 = (p0.0.min(p1.0).min(p2.0) - pad).floor().max(0.0) as u32;
        let y0 = (p0.1.min(p1.1).min(p2.1) - pad).floor().max(0.0) as u32;
        let x1 = (p0.0.max(p1.0).max(p2.0) + pad).ceil().min(w as f32) as u32;
        let y1 = (p0.1.max(p1.1).max(p2.1) + pad).ceil().min(h as f32) as u32;
        self.target.mark_dirty(DirtyRect { x0, y0, x1, y1 });
        for y in y0..y1 {
            let py = y as f32 + 0.5;
            let row = self.target.row_mut(y);
            for x in x0..x1 {
                let d = sd_triangle(x as f32 + 0.5, py, p0, p1, p2) - round;
                if let Some((ow, oc)) = outline {
                    let ocov = (0.5 - (d - ow)).clamp(0.0, 1.0);
                    if ocov > 0.0 {
                        T::blend_px(&mut row[x as usize], with_alpha(oc, ocov));
                    }
                }
                let fcov = (0.5 - d).clamp(0.0, 1.0);
                if fcov > 0.0 {
                    T::blend_px(&mut row[x as usize], with_alpha(fill, fcov));
                }
            }
        }
    }

    /// Guessed hidden student: portrait clipped inside a 10-degree slanted card with a
    /// glowing gold Tactical HUD frame.
    fn guess(&mut self, student: i64, middle: (f32, f32), side: f32) {
        let (cx, cy) = self.pt(middle);
        let (hw, hy) = (side * 0.53 * self.scale, side * 0.50 * self.scale);
        let r = (side * 0.08 * self.scale).max(4.0 * self.scale);
        let inset = 2.0 * self.scale;
        let inner = BoxSpec {
            cx,
            cy,
            hw: (hw - inset).max(1.0),
            hy: (hy - inset).max(1.0),
            r: (r - 1.5 * self.scale).max(2.0),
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
        self.frame_box(outer, GUESS, FRAME);
    }

    /// Card or figure to drop: crimson-tinted dark veil clipped to the contour, glowing
    /// tactical `X` at its centre, and a glowing red Tactical HUD frame.
    fn drop_area(&mut self, area: Area, shape: Shape) {
        let spec = self.box_of(area, shape);
        self.frame_box_with_fill(spec, DROP, FRAME, Some(VEIL));
        let cross = (spec.hw.min(spec.hy) * 0.36).min(32.0 * self.scale);
        let glow_r = (6.5 * self.scale).max(2.5);
        let core_r = (2.8 * self.scale).max(1.5);
        let (cx, cy) = (spec.cx, spec.cy);
        let glow_col = with_alpha(DROP, 0.38);
        // Single fused pass for both diagonals (glow + core) using squared-distance culling.
        let (w, h) = self.target.dimensions();
        let pad = glow_r + 2.0;
        let x0 = (cx - cross - pad).floor().max(0.0) as u32;
        let y0 = (cy - cross - pad).floor().max(0.0) as u32;
        let x1 = (cx + cross + pad).ceil().min(w as f32) as u32;
        let y1 = (cy + cross + pad).ceil().min(h as f32) as u32;
        self.target.mark_dirty(DirtyRect { x0, y0, x1, y1 });
        let max_sq = (glow_r + 0.75) * (glow_r + 0.75);
        let half_len = cross * 2.0;
        let inv_denom = 1.0 / (2.0 * half_len * half_len).max(1e-6);
        let (ax0, ay0) = (cx - cross, cy - cross);
        let (ax1, ay1) = (cx + cross, cy - cross);
        for y in y0..y1 {
            let py = y as f32 + 0.5;
            let pay0 = py - ay0;
            let pay1 = py - ay1;
            let row = self.target.row_mut(y);
            for x in x0..x1 {
                let px = x as f32 + 0.5;
                let pax0 = px - ax0;
                let h0 = ((pax0 * half_len + pay0 * half_len) * inv_denom).clamp(0.0, 1.0);
                let (dx0, dy0) = (pax0 - half_len * h0, pay0 - half_len * h0);
                let sq0 = dx0 * dx0 + dy0 * dy0;

                let pax1 = px - ax1;
                let h1 = ((-pax1 * half_len + pay1 * half_len) * inv_denom).clamp(0.0, 1.0);
                let (dx1, dy1) = (pax1 + half_len * h1, pay1 - half_len * h1);
                let sq1 = dx1 * dx1 + dy1 * dy1;

                if sq0 >= max_sq && sq1 >= max_sq {
                    continue;
                }
                let dst = &mut row[x as usize];
                let d0 = if sq0 < max_sq { sq0.sqrt() } else { f32::MAX };
                let d1 = if sq1 < max_sq { sq1.sqrt() } else { f32::MAX };
                if d0 < glow_r + 0.5 {
                    let cov = (0.5 - (d0 - glow_r)).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        T::blend_px(dst, with_alpha(glow_col, cov));
                    }
                }
                if d1 < glow_r + 0.5 {
                    let cov = (0.5 - (d1 - glow_r)).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        T::blend_px(dst, with_alpha(glow_col, cov));
                    }
                }
                if d0 < core_r + 0.5 {
                    let cov = (0.5 - (d0 - core_r)).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        T::blend_px(dst, with_alpha(DROP_CROSS, cov));
                    }
                }
                if d1 < core_r + 0.5 {
                    let cov = (0.5 - (d1 - core_r)).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        T::blend_px(dst, with_alpha(DROP_CROSS, cov));
                    }
                }
            }
        }
    }

    /// Off-screen student scroll guide: slanted dark HUD card, clipped portrait, and
    /// glowing pink double-chevron arrows pointing up and/or down.
    fn seek(&mut self, student: i64, way: Way, middle: (f32, f32), has_rows: bool) {
        let (up, down) = (way != Way::Down, way != Way::Up);
        let icon_y = middle.1 - if has_rows { 6.0 } else { 0.0 };
        let top = middle.1 - if up { 100.0 } else { 60.0 };
        let bottom = middle.1 + if down { 102.0 } else { 60.0 };
        let (cx, panel_cy) = self.pt((middle.0, (top + bottom) / 2.0));
        let panel = BoxSpec {
            cx,
            cy: panel_cy,
            hw: (SEEK_SIDE / 2.0 + 20.0) * self.scale,
            hy: (bottom - top) / 2.0 * self.scale,
            r: 12.0 * self.scale,
            slant: SLANT * 0.65,
        };
        self.frame_box_with_fill(panel, PICK, 4.5, Some(GLASS));

        let (_, icon_cy) = self.pt((middle.0, icon_y));
        let portrait = BoxSpec {
            cx,
            cy: icon_cy,
            hw: (SEEK_SIDE / 2.0) * self.scale,
            hy: (SEEK_SIDE / 2.0 - 2.0) * self.scale,
            r: 8.0 * self.scale,
            slant: SLANT,
        };
        self.clipped_icon(student, portrait);
        self.stroke_box(
            portrait,
            -2.0 * self.scale,
            0.5 * self.scale,
            Rgba([255, 255, 255, 195]),
        );

        let draw_chevron = |canvas: &mut Self, measured_y: f32, dir: f32| {
            let (_, ay) = canvas.pt((middle.0, measured_y));
            let w = 20.0 * canvas.scale;
            let h = 10.5 * canvas.scale * dir;
            let glow_r = (5.5 * canvas.scale).max(2.0);
            let core_r = (3.0 * canvas.scale).max(1.4);
            let sub_r = (2.2 * canvas.scale).max(1.1);
            let tip = (cx, ay + h * 0.5);
            canvas.segment((cx - w, ay - h), tip, glow_r, with_alpha(PICK, 0.35));
            canvas.segment((cx + w, ay - h), tip, glow_r, with_alpha(PICK, 0.35));
            canvas.segment((cx - w, ay - h), tip, core_r, PICK);
            canvas.segment((cx + w, ay - h), tip, core_r, PICK);
            let ay2 = ay + 11.5 * canvas.scale * dir;
            let tip2 = (cx, ay2 + h * 0.36);
            canvas.segment(
                (cx - w * 0.72, ay2 - h * 0.72),
                tip2,
                sub_r,
                with_alpha(PICK, 0.70),
            );
            canvas.segment(
                (cx + w * 0.72, ay2 - h * 0.72),
                tip2,
                sub_r,
                with_alpha(PICK, 0.70),
            );
        };
        if up {
            draw_chevron(self, icon_y - 68.0, -1.0);
        }
        if down {
            draw_chevron(self, icon_y + if has_rows { 76.0 } else { 68.0 }, 1.0);
        }
    }

    /// Row count badge at the foot of a sought student's portrait: dark slanted HUD pill
    /// rimmed in pink with white letters.
    fn rows(&mut self, rows: u8, middle: (f32, f32)) {
        let digits = rows.to_string();
        let mut letters: Vec<Arc<GrayImage>> = Vec::with_capacity(digits.len() + 1);
        for index in digits
            .bytes()
            .map(|digit| usize::from(digit - b'0'))
            .chain([10])
        {
            let base = if index < 10 {
                DECODED_ASSETS.digits[index].as_ref()
            } else {
                DECODED_ASSETS.rows_unit.as_ref()
            };
            let Some(picture) = base else {
                return;
            };
            let drawn = ROWS_TALL * self.scale / picture.height() as f32;
            let wide = (picture.width() as f32 * drawn).round().max(1.0) as u32;
            let high = (picture.height() as f32 * drawn).round().max(1.0) as u32;
            let Some(resized) = cached_digit(index, wide, high) else {
                return;
            };
            letters.push(resized);
        }
        let total_w: u32 = letters.iter().map(|g| g.width()).sum();
        let (cx, cy) = self.pt((middle.0, middle.1 + 38.0));
        let hw = (total_w as f32 / 2.0 + 13.0 * self.scale).max(38.0 * self.scale);
        let hy = (ROWS_TALL / 2.0 + 3.0) * self.scale;
        let pill = BoxSpec {
            cx,
            cy,
            hw,
            hy,
            r: 7.0 * self.scale,
            slant: SLANT,
        };
        self.fill_box(pill, Rgba([20, 26, 46, 245]));
        self.stroke_box(pill, -1.8 * self.scale, 0.2 * self.scale, PICK);
        let mut left = (cx - total_w as f32 / 2.0).round().max(0.0) as u32;
        let top = (cy - (ROWS_TALL * self.scale) / 2.0).round().max(0.0) as u32;
        for glyph in &letters {
            self.ink(glyph, left, top);
            left += glyph.width();
        }
    }

    /// Words as a scaled grayscale alpha mask paired with their Tactical HUD role accent.
    fn written(&self, words: Words, tall: f32) -> Option<(Arc<GrayImage>, Rgba<u8>)> {
        let (index, accent) = match words {
            Words::Reading => (0, NEUTRAL),
            Words::Kept => (1, DONE),
            Words::Known => (2, BEFORE),
            Words::Read => (3, DONE),
            Words::Unread => (4, PICK),
            Words::Reopen => (5, NEUTRAL),
            Words::Swap => (6, PICK),
            Words::Change => (7, PICK),
            Words::Fits => (8, DONE),
        };
        let base = DECODED_ASSETS.words[index].as_ref()?;
        let text_h = tall * 0.78 * self.scale;
        let drawn = text_h / base.height() as f32;
        let (wide, high) = (
            (base.width() as f32 * drawn).round().max(1.0) as u32,
            (base.height() as f32 * drawn).round().max(1.0) as u32,
        );
        Some((cached_word(index, wide, high)?, accent))
    }

    /// Dark-glass slanted Tactical HUD plate with a glowing role-coloured border, a left
    /// slanted accent bar, and crisp white text.
    fn say(&mut self, words: Words, at: (f32, f32), tall: f32, about: bool) {
        let Some((letters, accent)) = self.written(words, tall) else {
            return;
        };
        let (text_w, text_h) = (letters.width() as f32, letters.height() as f32);
        let pad_x = tall * PLATE_PAD_X * self.scale;
        let bar_shift = 10.0 * self.scale;
        let plate_w = text_w + pad_x * 2.0 + bar_shift;
        let hw = plate_w / 2.0;
        let hy = tall * self.scale / 2.0;
        let (ax, cy) = self.pt(at);
        // For left-anchored labels, shift past the bottom-left slant overhang so nothing
        // bleeds to the left of `at.0`.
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
            r: (8.0 * self.scale).max(4.0),
            slant: SLANT,
        };
        self.plate_box(
            plate,
            (PLATE_GLOW_RADIUS * self.scale).max(3.0),
            GLASS,
            accent,
        );

        let bar = BoxSpec {
            cx: cx - hw + PLATE_BAR_INSET * self.scale,
            cy,
            hw: (PLATE_BAR_HALF * self.scale).max(1.5),
            hy: (hy - 7.0 * self.scale).max(2.0),
            r: (2.0 * self.scale).max(1.0),
            slant: SLANT,
        };
        self.fill_box(bar, accent);

        let left = (cx - text_w / 2.0 + bar_shift * 0.5).round().max(0.0) as u32;
        let top = (cy - text_h / 2.0).round().max(0.0) as u32;
        self.ink(&letters, left, top);
    }

    /// Two strikers to swap by dragging: glowing Tactical HUD frame around each name plate,
    /// subtle glowing upper corner brackets over the figure zone, and a luminous horizontal
    /// double-headed arrow connecting their centres above.
    fn swap(&mut self, left: Area, right: Area) {
        for area in [left, right] {
            // Frame the bottom name plate band (~19.8% of the column height) so the 3D
            // figure above stays unobstructed.
            let col_h = area.3 - area.1;
            let plate_top = area.3 - (col_h * 0.198).min(col_h);
            let plate = self.box_of((area.0, plate_top, area.2, area.3), Shape::Rounded);
            self.frame_box(plate, PICK, 5.0);

            // Subtle glowing upper corner L-brackets marking the drag zone.
            let top = area.1 + (col_h * 0.065).min(50.0);
            let inset = 14.0;
            let arm = 50.0 * self.scale;
            let glow_r = (6.0 * self.scale).max(2.5);
            let core_r = (2.8 * self.scale).max(1.4);
            for (measured_x, dir) in [(area.0 + inset, 1.0_f32), (area.2 - inset, -1.0_f32)] {
                let corner = self.pt((measured_x, top));
                let horiz = (corner.0 + dir * arm, corner.1);
                let vert = (corner.0, corner.1 + arm);
                self.segment(corner, horiz, glow_r, with_alpha(PICK, 0.32));
                self.segment(corner, vert, glow_r, with_alpha(PICK, 0.32));
                self.segment(corner, horiz, core_r, PICK);
                self.segment(corner, vert, core_r, PICK);
            }
        }

        let from = (left.0 + left.2) / 2.0;
        let to = (right.0 + right.2) / 2.0;
        let y_measured = left.1.min(right.1) - SWAP_OVER;
        let (x0, y) = self.pt((from, y_measured));
        let (x1, _) = self.pt((to, y_measured));
        let head_l = SWAP_HEAD_LONG * self.scale;
        let head_h = SWAP_HEAD_HALF * self.scale;
        let tip_pad = 4.0 * self.scale;
        let shaft_l = x0 + head_l - 4.0 * self.scale;
        let shaft_r = x1 - head_l + 4.0 * self.scale;
        if shaft_r > shaft_l {
            self.segment(
                (shaft_l, y),
                (shaft_r, y),
                (12.0 * self.scale).max(3.0),
                with_alpha(PICK, 0.30),
            );
            self.segment(
                (shaft_l, y),
                (shaft_r, y),
                (SWAP_SHAFT_RADIUS * self.scale).max(2.0),
                PICK,
            );
            self.segment(
                (shaft_l + 4.0 * self.scale, y),
                (shaft_r - 4.0 * self.scale, y),
                (1.8 * self.scale).max(1.0),
                Rgba([255, 255, 255, 195]),
            );
        }
        let round = (2.0 * self.scale).max(1.0);
        let outline = Some(((2.5 * self.scale).max(1.0), Rgba([16, 22, 38, 220])));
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

    /// Blends white anti-aliased text glyphs onto the canvas at pixel (`left`, `top`).
    fn ink(&mut self, letters: &GrayImage, left: u32, top: u32) {
        let (w, h) = self.target.dimensions();
        let (lw, lh) = letters.dimensions();
        let x1 = (left + lw).min(w);
        let y1 = (top + lh).min(h);
        if left >= x1 || top >= y1 {
            return;
        }
        self.target.mark_dirty(DirtyRect {
            x0: left,
            y0: top,
            x1,
            y1,
        });
        let raw = letters.as_raw();
        let stride = lw as usize;
        for y in 0..(y1 - top) {
            let srow = &raw[y as usize * stride..];
            let drow = self.target.row_mut(top + y);
            for x in 0..(x1 - left) {
                let alpha = srow[x as usize];
                if alpha != 0 {
                    T::blend_px(&mut drow[(left + x) as usize], Rgba([255, 255, 255, alpha]));
                }
            }
        }
    }
}

fn draw_into<T: PixelTarget>(marks: &[Mark], target: &mut T) {
    let (width, height) = target.dimensions();
    let Some(scale) = scale(width, height) else {
        return;
    };
    let mut canvas = Canvas { target, scale };
    for mark in marks {
        match *mark {
            Mark::Guess {
                student,
                middle,
                side,
            } => canvas.guess(student, middle, side),
            Mark::Pick(area, shape) => {
                let spec = canvas.box_of(area, shape);
                canvas.frame_box(spec, PICK, FRAME);
            }
            Mark::Drop(area, shape) => canvas.drop_area(area, shape),
            Mark::Seek {
                student,
                way,
                middle,
            } => {
                let has_rows = marks
                    .iter()
                    .any(|other| matches!(other, Mark::Rows { middle: at, .. } if *at == middle));
                canvas.seek(student, way, middle, has_rows);
            }
            Mark::Rows { rows, middle } => canvas.rows(rows, middle),
            Mark::Say { words, at, tall } => canvas.say(words, at, tall, false),
            Mark::Note {
                words,
                middle,
                tall,
            } => canvas.say(words, middle, tall, true),
            Mark::Swap(left, right) => canvas.swap(left, right),
        }
        canvas.target.finish_mark();
    }
}

/// The marks as a picture of a screen `width` by `height`: clear wherever nothing is
/// marked, and all clear for a screen too small to read.
pub fn draw(marks: &[Mark], width: u32, height: u32) -> RgbaImage {
    let mut picture = RgbaImage::new(width, height);
    let mut target = RgbaTarget {
        width,
        height,
        raw: picture.as_mut(),
    };
    draw_into(marks, &mut target);
    picture
}

#[cfg(windows)]
pub use window::Overlay;

#[cfg(windows)]
mod window {
    use std::ptr::{null, null_mut};

    use windows_sys::{
        Win32::{
            Foundation::{HWND, POINT, RECT, SIZE},
            Graphics::Gdi::{
                AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
                CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject,
                GetDC, HBITMAP, HDC, HGDIOBJ, RGBQUAD, ReleaseDC, SelectObject,
            },
            UI::{
                HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
                WindowsAndMessaging::{
                    CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
                    SW_HIDE, SW_SHOWNOACTIVATE, ShowWindow, ULW_ALPHA, UPDATELAYEREDWINDOWINFO,
                    UpdateLayeredWindowIndirect, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
                    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
                },
            },
        },
        w,
    };

    use super::{DirtyRect, PremulBgraTarget, clear_rects_bgra, draw_into};
    use crate::guide::Mark;

    /// Persistent 32-bit premultiplied BGRA DIBSection reused across overlay updates,
    /// eliminating per-frame 12.6 MB allocations and full-screen pixel copies.
    struct DibSurface {
        screen: HDC,
        memory: HDC,
        bitmap: HBITMAP,
        prev_obj: HGDIOBJ,
        bits: *mut u8,
        width: u32,
        height: u32,
        prev_dirty: Vec<DirtyRect>,
    }

    impl DibSurface {
        fn new(width: u32, height: u32) -> Option<Self> {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    // Rows from the top.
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
            // SAFETY: all GDI handles are checked and released on failure or in `Drop`.
            unsafe {
                let screen = GetDC(null_mut());
                if screen.is_null() {
                    return None;
                }
                let memory = CreateCompatibleDC(screen);
                if memory.is_null() {
                    ReleaseDC(null_mut(), screen);
                    return None;
                }
                let mut bits = null_mut();
                let bitmap = CreateDIBSection(
                    memory,
                    &raw const info,
                    DIB_RGB_COLORS,
                    &raw mut bits,
                    null_mut(),
                    0,
                );
                if bitmap.is_null() || bits.is_null() {
                    if !bitmap.is_null() {
                        DeleteObject(bitmap);
                    }
                    DeleteDC(memory);
                    ReleaseDC(null_mut(), screen);
                    return None;
                }
                let prev_obj = SelectObject(memory, bitmap);
                Some(Self {
                    screen,
                    memory,
                    bitmap,
                    prev_obj,
                    bits: bits.cast::<u8>(),
                    width,
                    height,
                    prev_dirty: Vec::new(),
                })
            }
        }

        fn pixels_mut(&mut self) -> &mut [u8] {
            let len = self.width as usize * self.height as usize * 4;
            // SAFETY: `self.bits` points to `width * height * 4` bytes owned by `self.bitmap`
            // for the entire lifetime of `self`.
            unsafe { std::slice::from_raw_parts_mut(self.bits, len) }
        }
    }

    impl Drop for DibSurface {
        fn drop(&mut self) {
            // SAFETY: handles were created in `DibSurface::new` and are released once here.
            unsafe {
                SelectObject(self.memory, self.prev_obj);
                DeleteObject(self.bitmap);
                DeleteDC(self.memory);
                ReleaseDC(null_mut(), self.screen);
            }
        }
    }

    /// A window over the game's screen that shows the marks and takes no click: every click
    /// goes to the window under it. It belongs to the thread that made it, which must call
    /// `pump` now and then.
    pub struct Overlay {
        window: HWND,
        shown: Option<Shown>,
        surface: Option<DibSurface>,
    }

    /// What is shown: the marks, and where and how large the game's screen is.
    #[derive(PartialEq)]
    struct Shown {
        marks: Vec<Mark>,
        origin: (i32, i32),
        size: (u32, u32),
    }

    impl Overlay {
        /// `None` when Windows makes no window.
        pub fn new() -> Option<Self> {
            // SAFETY: the class is Windows' own, the title and the parents are null; the
            // thread measures in the screen's pixels from here on, as the capture does.
            let window = unsafe {
                SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                CreateWindowExW(
                    WS_EX_LAYERED
                        | WS_EX_TRANSPARENT
                        | WS_EX_TOPMOST
                        | WS_EX_NOACTIVATE
                        | WS_EX_TOOLWINDOW,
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
                surface: None,
            })
        }

        /// Shows the marks over the game's screen, whose top left corner is at `origin` on
        /// the desktop and which is `size` large; hides the window for no marks.
        pub fn show(&mut self, marks: &[Mark], origin: (i32, i32), size: (u32, u32)) {
            if marks.is_empty() {
                return self.hide();
            }
            let next = Shown {
                marks: marks.to_vec(),
                origin,
                size,
            };
            if self.shown.as_ref() == Some(&next) {
                return;
            }
            let same_geometry = self
                .shown
                .as_ref()
                .is_some_and(|prev| prev.origin == origin && prev.size == size);
            let same_marks = self
                .shown
                .as_ref()
                .is_some_and(|prev| prev.size == size && prev.marks == next.marks);
            if self.update_surface(marks, origin, size, same_geometry, same_marks) {
                // SAFETY: the window is this overlay's.
                unsafe { ShowWindow(self.window, SW_SHOWNOACTIVATE) };
                self.shown = Some(next);
            }
        }

        pub fn hide(&mut self) {
            let was_shown = self.shown.take().is_some();
            if was_shown {
                // SAFETY: the window is this overlay's.
                unsafe { ShowWindow(self.window, SW_HIDE) };
            }
            // Release the full-screen DIBSection (~12.6 MB at 2370x1333) and decoded HUD
            // caches whenever the overlay hides so idle memory drops to zero.
            if self.surface.take().is_some() || was_shown {
                super::clear_cache();
            }
        }

        /// Answers what Windows asks of the window.
        pub fn pump(&self) {
            // SAFETY: the message outlives the calls.
            unsafe {
                let mut message: MSG = std::mem::zeroed();
                while PeekMessageW(&raw mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    DispatchMessageW(&raw const message);
                }
            }
        }

        /// Rasterizes `marks` directly into the persistent DIBSection (clearing only the
        /// previous dirty rectangle) and commits via `UpdateLayeredWindowIndirect`.
        fn update_surface(
            &mut self,
            marks: &[Mark],
            origin: (i32, i32),
            size: (u32, u32),
            same_geometry: bool,
            same_marks: bool,
        ) -> bool {
            let need_new = self
                .surface
                .as_ref()
                .is_none_or(|s| s.width != size.0 || s.height != size.1);
            if need_new {
                self.surface = DibSurface::new(size.0, size.1);
            }
            let Some(surface) = self.surface.as_mut() else {
                return false;
            };

            let dirty_union = if same_marks && !need_new {
                surface
                    .prev_dirty
                    .iter()
                    .copied()
                    .fold(None, |acc, r| DirtyRect::union(acc, Some(r)))
            } else {
                let prev = std::mem::take(&mut surface.prev_dirty);
                let prev_union = prev
                    .iter()
                    .copied()
                    .fold(None, |acc, r| DirtyRect::union(acc, Some(r)));
                let (w, h) = (surface.width, surface.height);
                clear_rects_bgra(surface.pixels_mut(), w, h, &prev);
                let mut target = PremulBgraTarget {
                    width: w,
                    height: h,
                    raw: surface.pixels_mut(),
                    current_mark: None,
                    dirty: Vec::with_capacity(marks.len()),
                };
                draw_into(marks, &mut target);
                let new_union = target.dirty_union();
                surface.prev_dirty = target.dirty;
                DirtyRect::union(prev_union, new_union)
            };

            let position = POINT {
                x: origin.0,
                y: origin.1,
            };
            let win_size = SIZE {
                cx: size.0 as i32,
                cy: size.1 as i32,
            };
            let source = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let dirty_rc = dirty_union.map(|r| RECT {
                left: r.x0 as i32,
                top: r.y0 as i32,
                right: r.x1 as i32,
                bottom: r.y1 as i32,
            });
            let partial = same_geometry && !need_new && dirty_rc.is_some();
            let info = UPDATELAYEREDWINDOWINFO {
                cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
                hdcDst: surface.screen,
                pptDst: if partial { null() } else { &raw const position },
                psize: if partial { null() } else { &raw const win_size },
                hdcSrc: surface.memory,
                pptSrc: &raw const source,
                crKey: 0,
                pblend: &raw const blend,
                dwFlags: ULW_ALPHA,
                prcDirty: match &dirty_rc {
                    Some(rc) if partial => rc as *const RECT,
                    _ => null(),
                },
            };
            // SAFETY: all pointers in `info` point to live stack locals or owned GDI handles.
            unsafe { UpdateLayeredWindowIndirect(self.window, &raw const info) != 0 }
        }
    }

    impl Drop for Overlay {
        fn drop(&mut self) {
            self.surface = None;
            // SAFETY: the window is this overlay's, and is not used again.
            unsafe { DestroyWindow(self.window) };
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
        // so x=454 lies outside the slanted left edge while x=470 lies on/inside it.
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

        let dirty_a = surface.render(&[mark_a]).expect("first render dirty");
        assert!(dirty_a.x0 <= 400 && dirty_a.x1 >= 600);
        let px = |s: &super::Surface, x: u32, y: u32| -> [u8; 4] {
            let off = ((y as usize) * (s.width as usize) + (x as usize)) * 4;
            s.pixels[off..off + 4].try_into().unwrap()
        };
        assert!(
            (398..408).any(|x| px(&surface, x, 400)[3] >= 200),
            "mark_a drawn"
        );

        // Move to mark_b: mark_a's previous pixels must be completely cleared.
        let _ = surface.render(&[mark_b]).expect("second render dirty");
        for y in 280..520 {
            for x in 380..620 {
                assert_eq!(px(&surface, x, y), [0, 0, 0, 0], "ghost at ({x}, {y})");
            }
        }
        assert!(
            (1398..1408).any(|x| px(&surface, x, 800)[3] >= 200),
            "mark_b drawn"
        );
    }

    #[test]
    fn asset_cache_stays_bounded_by_lru_and_clears_on_hide() {
        super::clear_cache();
        let students = crate::cached_students();
        for student in students.iter().take(60) {
            let _ = super::cached_icon(student.id, 144);
        }
        let (icon_bytes, _, _) = super::cache_bytes();
        // At most MAX_ICON_CACHE (24) icons * 144 * 144 * 4 bytes (~1.99 MB).
        let ceiling = super::MAX_ICON_CACHE * 144 * 144 * 4;
        assert!(
            icon_bytes > 0 && icon_bytes <= ceiling,
            "icon cache bytes {icon_bytes} exceeded LRU ceiling {ceiling}"
        );
        super::clear_cache();
        assert_eq!(super::cache_bytes(), (0, 0, 0));
    }
}
