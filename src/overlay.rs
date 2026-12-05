//! The marks of `guide` drawn over the game in a Tactical HUD style: 10-degree slanted
//! rounded parallelograms matching Blue Archive's character cards and tabs, anti-aliased
//! SDF strokes with soft outer glow and dark contrast backing, dark-glass slanted word
//! plates with role-colored accent bars, and glowing tactical arrows. Shown in a click-
//! through layered window over the game (`Overlay`, on Windows).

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

/// Straight-alpha Porter-Duff "source over" pixel compositing.
#[inline]
fn blend_pixel(dst: &mut Rgba<u8>, src: Rgba<u8>) {
    let sa = f32::from(src.0[3]) / 255.0;
    if sa <= 0.0 {
        return;
    }
    let da = f32::from(dst.0[3]) / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 0.0 {
        *dst = Rgba([0, 0, 0, 0]);
        return;
    }
    let inv_sa = 1.0 - sa;
    for i in 0..3 {
        let c = (f32::from(src.0[i]) * sa + f32::from(dst.0[i]) * da * inv_sa) / out_a;
        dst.0[i] = c.round().clamp(0.0, 255.0) as u8;
    }
    dst.0[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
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
    #[inline]
    fn sd(&self, px: f32, py: f32) -> f32 {
        let dx = px - self.cx;
        let dy = py - self.cy;
        let ux = dx + self.slant * dy;
        let r = self.r.min(self.hw).min(self.hy).max(0.0);
        let qx = ux.abs() - (self.hw - r);
        let qy = dy.abs() - (self.hy - r);
        let ox = qx.max(0.0);
        let oy = qy.max(0.0);
        let d = (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r;
        // Compensate horizontal shear on slanted side edges so stroke thickness stays uniform.
        if qx > qy && self.slant != 0.0 {
            d / (1.0 + self.slant * self.slant).sqrt()
        } else {
            d
        }
    }
}

struct Canvas {
    picture: RgbaImage,
    scale: f32,
}

impl Canvas {
    #[inline]
    fn pt(&self, point: (f32, f32)) -> (f32, f32) {
        spot(self.picture.dimensions(), self.scale, point)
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
        let (w, h) = self.picture.dimensions();
        let (x0, y0, x1, y1) = spec.bounds(1.5, w, h);
        for y in y0..y1 {
            for x in x0..x1 {
                let cov = (0.5 - spec.sd(x as f32 + 0.5, y as f32 + 0.5)).clamp(0.0, 1.0);
                if cov > 0.0 {
                    blend_pixel(self.picture.get_pixel_mut(x, y), with_alpha(colour, cov));
                }
            }
        }
    }

    /// Draws an anti-aliased stroke spanning `[inner_d, outer_d]` relative to the box contour.
    fn stroke_box(&mut self, spec: BoxSpec, inner_d: f32, outer_d: f32, colour: Rgba<u8>) {
        let (w, h) = self.picture.dimensions();
        let (x0, y0, x1, y1) = spec.bounds(outer_d.max(0.0) + 2.0, w, h);
        for y in y0..y1 {
            for x in x0..x1 {
                let d = spec.sd(x as f32 + 0.5, y as f32 + 0.5);
                let outer = (0.5 - (d - outer_d)).clamp(0.0, 1.0);
                let inner = (0.5 - (d - inner_d)).clamp(0.0, 1.0);
                let cov = (outer - inner).clamp(0.0, 1.0);
                if cov > 0.0 {
                    blend_pixel(self.picture.get_pixel_mut(x, y), with_alpha(colour, cov));
                }
            }
        }
    }

    /// Draws a soft outer glow around the box contour while leaving the interior clear.
    fn glow_ring(
        &mut self,
        spec: BoxSpec,
        radius: f32,
        colour: Rgba<u8>,
        strength: f32,
        inside_clip: f32,
    ) {
        let (w, h) = self.picture.dimensions();
        let (x0, y0, x1, y1) = spec.bounds(radius + 2.0, w, h);
        for y in y0..y1 {
            for x in x0..x1 {
                let d = spec.sd(x as f32 + 0.5, y as f32 + 0.5);
                if d < inside_clip {
                    continue;
                }
                let ad = d.abs();
                if ad < radius {
                    let t = (1.0 - ad / radius).powf(2.1) * strength;
                    if t > 0.002 {
                        blend_pixel(self.picture.get_pixel_mut(x, y), with_alpha(colour, t));
                    }
                }
            }
        }
    }

    /// Tactical HUD frame: soft outer glow, dark contrast backing, vivid role stroke, and
    /// bright white inner core highlight. Interior stays completely transparent.
    fn frame_box(&mut self, spec: BoxSpec, colour: Rgba<u8>, thick: f32) {
        let t = (thick * self.scale).max(2.0);
        let glow = (GLOW_RADIUS * self.scale).max(4.0);
        let rim = (1.5 * self.scale).max(1.0);
        self.glow_ring(spec, glow, colour, 0.50, -t - rim);
        self.stroke_box(spec, -t - rim, rim, BACKING);
        self.stroke_box(spec, -t, 0.5 * self.scale, colour);
        self.stroke_box(spec, -t * 0.45, -t * 0.15, WHITE_CORE);
    }

    /// Student portrait clipped cleanly inside a slanted rounded box.
    fn clipped_icon(&mut self, student: i64, spec: BoxSpec) {
        self.fill_box(spec, ICON_GROUND);
        let Some(bytes) = crate::icon(student) else {
            return;
        };
        let Ok(icon) = image::load_from_memory(bytes) else {
            return;
        };
        let side = ((spec.hw + spec.slant.abs() * spec.hy) * 2.0)
            .max(spec.hy * 2.0)
            .ceil()
            .max(1.0) as u32;
        let resized = imageops::resize(&icon.to_rgba8(), side, side, FilterType::Lanczos3);
        let ox = (spec.cx - side as f32 / 2.0).round() as i32;
        let oy = (spec.cy - side as f32 / 2.0).round() as i32;
        let (w, h) = self.picture.dimensions();
        for sy in 0..side {
            let py = oy + sy as i32;
            if py < 0 || py >= h as i32 {
                continue;
            }
            for sx in 0..side {
                let px = ox + sx as i32;
                if px < 0 || px >= w as i32 {
                    continue;
                }
                let mask = (0.5 - spec.sd(px as f32 + 0.5, py as f32 + 0.5)).clamp(0.0, 1.0);
                if mask > 0.0 {
                    let pixel = *resized.get_pixel(sx, sy);
                    blend_pixel(
                        self.picture.get_pixel_mut(px as u32, py as u32),
                        with_alpha(pixel, mask),
                    );
                }
            }
        }
    }

    fn segment(&mut self, a: (f32, f32), b: (f32, f32), radius: f32, colour: Rgba<u8>) {
        let (w, h) = self.picture.dimensions();
        let pad = radius + 2.0;
        let x0 = (a.0.min(b.0) - pad).floor().max(0.0) as u32;
        let y0 = (a.1.min(b.1) - pad).floor().max(0.0) as u32;
        let x1 = (a.0.max(b.0) + pad).ceil().min(w as f32) as u32;
        let y1 = (a.1.max(b.1) + pad).ceil().min(h as f32) as u32;
        for y in y0..y1 {
            for x in x0..x1 {
                let d = sd_segment(x as f32 + 0.5, y as f32 + 0.5, a.0, a.1, b.0, b.1) - radius;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    blend_pixel(self.picture.get_pixel_mut(x, y), with_alpha(colour, cov));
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
        let (w, h) = self.picture.dimensions();
        let pad = round + outline.map_or(0.0, |(o, _)| o) + 3.0;
        let x0 = (p0.0.min(p1.0).min(p2.0) - pad).floor().max(0.0) as u32;
        let y0 = (p0.1.min(p1.1).min(p2.1) - pad).floor().max(0.0) as u32;
        let x1 = (p0.0.max(p1.0).max(p2.0) + pad).ceil().min(w as f32) as u32;
        let y1 = (p0.1.max(p1.1).max(p2.1) + pad).ceil().min(h as f32) as u32;
        for y in y0..y1 {
            for x in x0..x1 {
                let d = sd_triangle(x as f32 + 0.5, y as f32 + 0.5, p0, p1, p2) - round;
                if let Some((ow, oc)) = outline {
                    let ocov = (0.5 - (d - ow)).clamp(0.0, 1.0);
                    if ocov > 0.0 {
                        blend_pixel(self.picture.get_pixel_mut(x, y), with_alpha(oc, ocov));
                    }
                }
                let fcov = (0.5 - d).clamp(0.0, 1.0);
                if fcov > 0.0 {
                    blend_pixel(self.picture.get_pixel_mut(x, y), with_alpha(fill, fcov));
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
        let inset = 2.0 * self.scale;
        let veil_box = BoxSpec {
            hw: (spec.hw - inset).max(1.0),
            hy: (spec.hy - inset).max(1.0),
            r: (spec.r - 1.5 * self.scale).max(2.0),
            ..spec
        };
        self.fill_box(veil_box, VEIL);
        let cross = (spec.hw.min(spec.hy) * 0.36).min(32.0 * self.scale);
        let glow_r = (6.5 * self.scale).max(2.5);
        let core_r = (2.8 * self.scale).max(1.5);
        let (cx, cy) = (spec.cx, spec.cy);
        self.segment(
            (cx - cross, cy - cross),
            (cx + cross, cy + cross),
            glow_r,
            with_alpha(DROP, 0.38),
        );
        self.segment(
            (cx + cross, cy - cross),
            (cx - cross, cy + cross),
            glow_r,
            with_alpha(DROP, 0.38),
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
        self.frame_box(spec, DROP, FRAME);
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
        self.fill_box(panel, GLASS);
        self.frame_box(panel, PICK, 4.5);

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
        let mut letters = Vec::new();
        for bytes in digits
            .bytes()
            .map(|digit| DIGITS[usize::from(digit - b'0')])
            .chain([ROWS_UNIT])
        {
            let Ok(picture) = image::load_from_memory(bytes) else {
                return;
            };
            let picture = picture.to_luma8();
            let drawn = ROWS_TALL * self.scale / picture.height() as f32;
            let wide = (picture.width() as f32 * drawn).round().max(1.0) as u32;
            let high = (picture.height() as f32 * drawn).round().max(1.0) as u32;
            letters.push(imageops::resize(&picture, wide, high, FilterType::Triangle));
        }
        let total_w: u32 = letters.iter().map(GrayImage::width).sum();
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
    fn written(&self, words: Words, tall: f32) -> Option<(GrayImage, Rgba<u8>)> {
        let (letters, accent) = match words {
            Words::Reading => (WORDS[0], NEUTRAL),
            Words::Kept => (WORDS[1], DONE),
            Words::Known => (WORDS[2], BEFORE),
            Words::Read => (WORDS[3], DONE),
            Words::Unread => (WORDS[4], PICK),
            Words::Reopen => (WORDS[5], NEUTRAL),
            Words::Swap => (WORDS[6], PICK),
            Words::Change => (WORDS[7], PICK),
            Words::Fits => (WORDS[8], DONE),
        };
        let letters = image::load_from_memory(letters).ok()?.to_luma8();
        let text_h = tall * 0.78 * self.scale;
        let drawn = text_h / letters.height() as f32;
        let (wide, high) = (
            (letters.width() as f32 * drawn).round().max(1.0) as u32,
            (letters.height() as f32 * drawn).round().max(1.0) as u32,
        );
        Some((
            imageops::resize(&letters, wide, high, FilterType::Triangle),
            accent,
        ))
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
        self.glow_ring(
            plate,
            (PLATE_GLOW_RADIUS * self.scale).max(3.0),
            accent,
            0.38,
            -2.0 * self.scale,
        );
        self.fill_box(plate, GLASS);
        self.stroke_box(plate, -2.2 * self.scale, 0.3 * self.scale, accent);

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
        let (w, h) = self.picture.dimensions();
        for (x, y, cover) in letters.enumerate_pixels() {
            let alpha = cover.0[0];
            if alpha == 0 {
                continue;
            }
            let (px, py) = (left + x, top + y);
            if px < w && py < h {
                blend_pixel(
                    self.picture.get_pixel_mut(px, py),
                    Rgba([255, 255, 255, alpha]),
                );
            }
        }
    }
}

/// The marks as a picture of a screen `width` by `height`: clear wherever nothing is
/// marked, and all clear for a screen too small to read.
pub fn draw(marks: &[Mark], width: u32, height: u32) -> RgbaImage {
    let mut canvas = Canvas {
        picture: RgbaImage::new(width, height),
        scale: 0.0,
    };
    let Some(scale) = scale(width, height) else {
        return canvas.picture;
    };
    canvas.scale = scale;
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
    }
    canvas.picture
}

#[cfg(windows)]
pub use window::Overlay;

#[cfg(windows)]
mod window {
    use std::ptr::{null, null_mut};

    use image::RgbaImage;
    use windows_sys::{
        Win32::{
            Foundation::{HWND, POINT, SIZE},
            Graphics::Gdi::{
                AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
                CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject,
                GetDC, RGBQUAD, ReleaseDC, SelectObject,
            },
            UI::{
                HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
                WindowsAndMessaging::{
                    CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
                    SW_HIDE, SW_SHOWNOACTIVATE, ShowWindow, ULW_ALPHA, UpdateLayeredWindow,
                    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
                    WS_EX_TRANSPARENT, WS_POPUP,
                },
            },
        },
        w,
    };

    use super::draw;
    use crate::guide::Mark;

    /// A window over the game's screen that shows the marks and takes no click: every click
    /// goes to the window under it. It belongs to the thread that made it, which must call
    /// `pump` now and then.
    pub struct Overlay {
        window: HWND,
        shown: Option<Shown>,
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
            if self.put(&draw(marks, size.0, size.1), origin) {
                // SAFETY: the window is this overlay's.
                unsafe { ShowWindow(self.window, SW_SHOWNOACTIVATE) };
                self.shown = Some(next);
            }
        }

        pub fn hide(&mut self) {
            if self.shown.take().is_some() {
                // SAFETY: the window is this overlay's.
                unsafe { ShowWindow(self.window, SW_HIDE) };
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

        /// Makes the window the picture, at `origin`.
        fn put(&self, picture: &RgbaImage, origin: (i32, i32)) -> bool {
            let (width, height) = picture.dimensions();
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
            let (position, size, source) = (
                POINT {
                    x: origin.0,
                    y: origin.1,
                },
                SIZE {
                    cx: width as i32,
                    cy: height as i32,
                },
                POINT { x: 0, y: 0 },
            );
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            // SAFETY: every handle is checked or released here; `bits` is the bitmap's
            // memory, `width * height` pixels of four bytes, while the bitmap lives.
            unsafe {
                let screen = GetDC(null_mut());
                let memory = CreateCompatibleDC(screen);
                let mut bits = null_mut();
                let bitmap = CreateDIBSection(
                    memory,
                    &raw const info,
                    DIB_RGB_COLORS,
                    &raw mut bits,
                    null_mut(),
                    0,
                );
                let mut put = false;
                if !bitmap.is_null() && !bits.is_null() {
                    let pixels = std::slice::from_raw_parts_mut(
                        bits.cast::<u8>(),
                        width as usize * height as usize * 4,
                    );
                    // Windows takes blue first, and each colour times its alpha.
                    let quads = pixels.as_chunks_mut::<4>().0.iter_mut();
                    for (to, from) in quads.zip(picture.pixels()) {
                        let [r, g, b, alpha] = from.0.map(u32::from);
                        let lit = |colour: u32| (colour * alpha / 255) as u8;
                        *to = [lit(b), lit(g), lit(r), alpha as u8];
                    }
                    let before = SelectObject(memory, bitmap);
                    put = UpdateLayeredWindow(
                        self.window,
                        screen,
                        &raw const position,
                        &raw const size,
                        memory,
                        &raw const source,
                        0,
                        &raw const blend,
                        ULW_ALPHA,
                    ) != 0;
                    SelectObject(memory, before);
                    DeleteObject(bitmap);
                }
                DeleteDC(memory);
                ReleaseDC(null_mut(), screen);
                put
            }
        }
    }

    impl Drop for Overlay {
        fn drop(&mut self) {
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
}
