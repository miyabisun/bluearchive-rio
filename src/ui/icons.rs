//! What the window draws from pictures, served to GPUI as assets: the students' icons built
//! into the program (`student/<id>.webp`), the marks SchaleDB shows the classes and the types
//! with (`mark/<name>.png`, white) and the line icons drawn in the text colour
//! (`glyph/<name>.svg`).

use std::{borrow::Cow, collections::HashMap, sync::Arc};

use gpui::{
    App, AppContext as _, AssetSource, Entity, Hsla, ImageCache, ImageCacheError, ImageCacheItem,
    Img, Pixels, RenderImage, Resource, SharedString, Styled, Svg, Window, hash, img, svg,
};
use image::{
    Frame, RgbaImage,
    imageops::{self, FilterType},
};

/// Maximum number of decoded `RenderImage`s kept simultaneously in `BoundedImageCache`.
/// Covers a full screen of virtualized tiles/rows while fitting well within a single
/// 1024x1024 GPUI `DirectXAtlas` texture page (~1 MiB CPU at 64x64).
pub const MAX_IMAGE_CACHE: usize = 64;

/// Maximum logical display size of a student portrait in the Rio window (`SEAT.0 = 64 px`).
const MAX_STUDENT_LOGICAL_PX: f32 = 64.0;

/// A line icon, drawn in the text colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glyph {
    /// The game's window: where the frames read come from.
    Window,
    Menu,
    /// A stroke across an icon, from its upper left to its lower right: not to be taken.
    Slash,
}

impl Glyph {
    fn name(self) -> &'static str {
        match self {
            Self::Window => "window",
            Self::Menu => "menu",
            Self::Slash => "slash",
        }
    }

    fn svg(self) -> &'static str {
        match self {
            Self::Window => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="black" stroke-width="1.5" stroke-linecap="round"><rect x="1.25" y="2.25" width="13.5" height="9" rx="1"/><path d="M8 11.25v3M5 14.5h6"/></svg>"#
            }
            Self::Menu => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M4 7h16M4 12h16M4 17h16" stroke="black" stroke-width="2" stroke-linecap="round"/></svg>"#
            }
            Self::Slash => {
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M2 2L14 14" stroke="black" stroke-width="1.75" stroke-linecap="round"/></svg>"#
            }
        }
    }

    const ALL: [Self; 3] = [Self::Window, Self::Menu, Self::Slash];
}

/// `glyph` at `size`, in `color`.
pub fn glyph(glyph: Glyph, size: Pixels, color: Hsla) -> Svg {
    svg()
        .path(format!("glyph/{}.svg", glyph.name()))
        .size(size)
        .flex_none()
        .text_color(color)
}

/// A student's icon, `size` square.
pub fn student(id: i64, size: Pixels) -> Img {
    img(SharedString::from(format!("student/{id}.webp")))
        .size(size)
        .flex_none()
}

/// The mark of a class or of the types (see `crate::mark`), `size` square.
pub fn mark(name: &str, size: Pixels) -> Img {
    img(SharedString::from(format!("mark/{name}.png")))
        .size(size)
        .flex_none()
}

/// Converts an `RgbaImage` in-place to BGRA8 and wraps it in GPUI's `RenderImage`.
pub(super) fn rgba_to_render_image(mut rgba: RgbaImage) -> Arc<RenderImage> {
    for px in rgba.as_mut().as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Arc::new(RenderImage::new([Frame::new(rgba)]))
}

/// Decodes an embedded `student/<id>.webp` or `mark/<name>.png` directly into a
/// display-sized `RenderImage` without copying the compressed bytes or spawning worker tasks.
fn decode_embedded(
    path: &str,
    scale_factor: f32,
) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
    if let Some(id_str) = path
        .strip_prefix("student/")
        .and_then(|name| name.strip_suffix(".webp"))
    {
        let id: i64 = id_str.parse().ok()?;
        let bytes = crate::icon(id)?;
        let decoded = match image::load_from_memory(bytes) {
            Ok(img) => img.to_rgba8(),
            Err(err) => return Some(Err(ImageCacheError::Image(Arc::new(err)))),
        };
        let target = (MAX_STUDENT_LOGICAL_PX * scale_factor)
            .round()
            .clamp(MAX_STUDENT_LOGICAL_PX, 120.0) as u32;
        let sized = if decoded.width() > target || decoded.height() > target {
            imageops::resize(&decoded, target, target, FilterType::Triangle)
        } else {
            decoded
        };
        return Some(Ok(rgba_to_render_image(sized)));
    }
    if let Some(name) = path
        .strip_prefix("mark/")
        .and_then(|name| name.strip_suffix(".png"))
    {
        let bytes = crate::mark(name)?;
        let decoded = match image::load_from_memory(bytes) {
            Ok(img) => img.to_rgba8(),
            Err(err) => return Some(Err(ImageCacheError::Image(Arc::new(err)))),
        };
        return Some(Ok(rgba_to_render_image(decoded)));
    }
    None
}

enum CacheSlot {
    Ready(Result<Arc<RenderImage>, ImageCacheError>),
    Async(ImageCacheItem),
}

impl CacheSlot {
    fn image(&self) -> Option<Arc<RenderImage>> {
        match self {
            Self::Ready(Ok(img)) => Some(Arc::clone(img)),
            Self::Ready(Err(_)) => None,
            Self::Async(item) => item.get().and_then(Result::ok),
        }
    }
}

struct LruSlot {
    tick: u64,
    last_frame: u64,
    slot: CacheSlot,
}

/// Bounded LRU GPUI `ImageCache` that downsamples embedded student portraits to display
/// resolution and evicts least-recently-used textures from both CPU RAM and GPUI's GPU
/// atlas so memory stays flat across tab switches and full-roster scrolling.
pub struct BoundedImageCache {
    tick: u64,
    frame: u64,
    max_entries: usize,
    entries: HashMap<u64, LruSlot>,
}

impl BoundedImageCache {
    pub fn new(max_entries: usize, cx: &mut App) -> Entity<Self> {
        let entity = cx.new(|_| Self {
            tick: 0,
            frame: 0,
            max_entries: max_entries.max(1),
            entries: HashMap::new(),
        });
        cx.observe_release(&entity, |cache, cx| {
            for (_, entry) in std::mem::take(&mut cache.entries) {
                if let Some(image) = entry.slot.image() {
                    cx.drop_image(image, None);
                }
            }
        })
        .detach();
        entity
    }

    /// Advances the render-frame generation so entries from earlier frames can be evicted
    /// while entries touched during the current frame stay pinned.
    pub fn begin_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1);
    }

    pub fn clear(&mut self, window: &mut Window, cx: &mut App) {
        for (_, entry) in std::mem::take(&mut self.entries) {
            if let Some(image) = entry.slot.image() {
                cx.drop_image(image, Some(window));
            }
        }
        self.entries.shrink_to_fit();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn evict_if_full(&mut self, window: &mut Window, cx: &mut App) {
        while self.entries.len() >= self.max_entries {
            let Some(oldest) = self
                .entries
                .iter()
                .filter(|(_, e)| e.last_frame != self.frame)
                .min_by_key(|(_, e)| e.tick)
                .map(|(k, _)| *k)
            else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest)
                && let Some(image) = evicted.slot.image()
            {
                cx.drop_image(image, Some(window));
            }
        }
    }
}

impl ImageCache for BoundedImageCache {
    fn load(
        &mut self,
        resource: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        let key = hash(resource);
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let frame = self.frame;
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.tick = tick;
            entry.last_frame = frame;
            return match &entry.slot {
                CacheSlot::Ready(res) => Some(res.clone()),
                CacheSlot::Async(item) => item.use_image(window),
            };
        }

        self.evict_if_full(window, cx);
        if let Resource::Embedded(path) = resource
            && let Some(result) = decode_embedded(path, window.scale_factor())
        {
            self.entries.insert(
                key,
                LruSlot {
                    tick,
                    last_frame: frame,
                    slot: CacheSlot::Ready(result.clone()),
                },
            );
            return Some(result);
        }

        let item = ImageCacheItem::new(resource, cx);
        let out = item.use_image(window);
        self.entries.insert(
            key,
            LruSlot {
                tick,
                last_frame: frame,
                slot: CacheSlot::Async(item),
            },
        );
        out
    }
}

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        if let Some(id) = path
            .strip_prefix("student/")
            .and_then(|name| name.strip_suffix(".webp"))
        {
            let icon = id.parse().ok().and_then(crate::icon);
            return Ok(icon.map(Cow::Borrowed));
        }
        if let Some(name) = path
            .strip_prefix("mark/")
            .and_then(|name| name.strip_suffix(".png"))
        {
            return Ok(crate::mark(name).map(Cow::Borrowed));
        }
        let Some(name) = path
            .strip_prefix("glyph/")
            .and_then(|path| path.strip_suffix(".svg"))
        else {
            return Ok(None);
        };
        Ok(Glyph::ALL
            .into_iter()
            .find(|glyph| glyph.name() == name)
            .map(|glyph| Cow::Borrowed(glyph.svg().as_bytes())))
    }

    fn list(&self, _path: &str) -> anyhow::Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui::{ImageCache as _, Resource, SharedString, TestAppContext};

    use super::{BoundedImageCache, MAX_IMAGE_CACHE};

    #[gpui::test]
    fn bounded_image_cache_evicts_lru_and_scales_student_icons(cx: &mut TestAppContext) {
        let cache = cx.update(|cx| BoundedImageCache::new(8, cx));
        let window = cx.add_empty_window();
        let students = crate::cached_students();
        window.update(|window, cx| {
            for student in students.iter().take(20) {
                let resource =
                    Resource::Embedded(SharedString::from(format!("student/{}.webp", student.id)));
                let loaded = cache
                    .update(cx, |c, cx| {
                        c.begin_frame();
                        c.load(&resource, window, cx)
                    })
                    .expect("embedded student icon decodes synchronously")
                    .expect("valid student webp");
                let size = loaded.size(0);
                assert!(
                    size.width.0 <= 120 && size.height.0 <= 120,
                    "icon fits display cap: {size:?}"
                );
            }
            assert_eq!(cache.read(cx).len(), 8, "LRU cap keeps entry count bounded");
            cache.update(cx, |c, cx| c.clear(window, cx));
            assert!(cache.read(cx).is_empty());
        });
    }

    #[gpui::test]
    fn bounded_image_cache_preserves_current_frame_and_evicts_next_frame(cx: &mut TestAppContext) {
        let cache = cx.update(|cx| BoundedImageCache::new(MAX_IMAGE_CACHE, cx));
        let window = cx.add_empty_window();
        let students = crate::cached_students();
        let over = MAX_IMAGE_CACHE + 10;
        assert!(
            students.len() > over,
            "need more than MAX_IMAGE_CACHE + 10 students"
        );
        window.update(|window, cx| {
            cache.update(cx, |c, _| c.begin_frame());
            let first_res = Resource::Embedded(SharedString::from(format!(
                "student/{}.webp",
                students[0].id
            )));
            let first_img = cache
                .update(cx, |c, cx| c.load(&first_res, window, cx))
                .expect("first icon decodes")
                .expect("valid student webp");

            for student in students.iter().take(over).skip(1) {
                let resource =
                    Resource::Embedded(SharedString::from(format!("student/{}.webp", student.id)));
                cache
                    .update(cx, |c, cx| c.load(&resource, window, cx))
                    .expect("embedded student icon decodes")
                    .expect("valid student webp");
            }
            assert_eq!(
                cache.read(cx).len(),
                over,
                "current-frame entries must not be evicted mid-frame"
            );
            let first_again = cache
                .update(cx, |c, cx| c.load(&first_res, window, cx))
                .expect("first icon still cached")
                .expect("valid student webp");
            assert!(
                Arc::ptr_eq(&first_img, &first_again),
                "first entry stayed pinned within the same frame"
            );

            // Next frame: loading a new entry evicts stale entries from the previous frame
            // back down to the configured cap.
            cache.update(cx, |c, _| c.begin_frame());
            let next_res = Resource::Embedded(SharedString::from(format!(
                "student/{}.webp",
                students[over].id
            )));
            cache
                .update(cx, |c, cx| c.load(&next_res, window, cx))
                .expect("next icon decodes")
                .expect("valid student webp");
            assert_eq!(
                cache.read(cx).len(),
                MAX_IMAGE_CACHE,
                "previous-frame entries are evicted down to MAX_IMAGE_CACHE on the next frame"
            );
            cache.update(cx, |c, cx| c.clear(window, cx));
        });
    }
}
