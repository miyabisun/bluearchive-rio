//! The battle record (戦闘履歴) of the tactical challenge, read from a frame of the game:
//! who attacked whom, who won, and each team's six students with the damage they dealt.
//!
//! Every part is read right or the record is not read at all: a record is kept for good,
//! so a guess would stay. The parts lie where they were measured on a 2370×1333 window
//! (2026-11-17), scaled about the frame's middle; what is compared is brought to one size
//! first, so a window of another size reads the same.
//!
//! The references in `data/` (the title, the two roles' pictures, the digits, and the "?"
//! and the word of a player hiding their name) are cut from screens by
//! `cargo run --example make_refs`; the students' faces are SchaleDB's icons.

use std::{
    ops::Range,
    sync::LazyLock,
    time::{Duration, Instant},
};

use image::{
    GrayImage, Luma, Rgb, RgbImage,
    imageops::{self, FilterType},
};

use crate::Squad;

/// A student of a team and the damage dealt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fighter {
    pub student: i64,
    pub damage: u32,
}

/// A team in the players' order: the strikers from the left (A1 to A4 attacking, D1 to D4
/// defending), then the two specials, the lower id first: which of the two stands left
/// makes no difference in battle, so two teams of the same students are the same team.
pub type Team = [Fighter; 6];

/// A player's name as the record draws it, `PLATE_HEIGHT` tall. A name is not read into
/// letters (any letter may be in one): a player is known by the picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plate(pub GrayImage);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Party {
    /// The name drawn, or `None` for an anonymous player: one the game shows behind a "?"
    /// icon. Two such players are not known to be one.
    pub plate: Option<Plate>,
    pub team: Team,
}

/// A battle. The two sides do not mirror each other (the field differs), so a team is only
/// ever an attack or a defense.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Battle {
    pub attacker: Party,
    pub defender: Party,
    pub attacker_won: bool,
    /// Whether the user attacked: a record shows the user's own side on the left, attack
    /// or defense.
    pub user_attacked: bool,
}

impl Battle {
    /// Whether two readings are of one record: the students, the damage and the winner as
    /// they are, and the names drawn the same (`Plate::same`). The winner's side wavers a
    /// shade from frame to frame, and a name on it is never twice the same pixels.
    pub fn alike(&self, other: &Self) -> bool {
        let same = |a: &Party, b: &Party| {
            a.team == b.team
                && match (&a.plate, &b.plate) {
                    (Some(a), Some(b)) => a.same(b),
                    (None, None) => true,
                    _ => false,
                }
        };
        self.attacker_won == other.attacker_won
            && self.user_attacked == other.user_attacked
            && same(&self.attacker, &other.attacker)
            && same(&self.defender, &other.defender)
    }
}

/// The screen the parts were measured on.
const MEASURED: (f32, f32) = (2370.0, 1333.0);
/// The least width a screen is read at, as Aoi's (accepts PC 4:3 1280x960 and 16:9 1280x720).
const SMALLEST: f32 = 1280.0;
/// The right side's parts lie this far right of the left side's.
const SIDE: f32 = 1179.0;

/// A part of the measured screen: left, top, right, bottom.
pub(crate) type Area = (f32, f32, f32, f32);
/// "戦闘履歴".
pub(crate) const TITLE: Area = (1070.0, 190.0, 1300.0, 260.0);
/// The sword of the attacker or the shield of the defender. The right side's lies
/// `ROLE_SHORT` short of `SIDE` to the right: on three screens the sword spanned 112 to 190
/// on the left and 108 to 186 past `SIDE` on the right, the shield 120 to 182 and 116 to
/// 179. Looked for a full `SIDE` to the right, the sword was 0.87 to 0.90 like itself.
const ROLE: Area = (100.0, 335.0, 200.0, 435.0);
const ROLE_SHORT: f32 = 4.0;
/// "Win" or "Lose".
const RESULT: Area = (215.0, 335.0, 440.0, 445.0);
/// The middle of the player's picture: of an anonymous player's, the "?" in its circle.
const ICON: Area = (507.0, 330.0, 607.0, 430.0);
/// The line "Lv.90 name".
const NAME: Area = (657.0, 312.0, 1085.0, 364.0);
/// The middle of a side's first face, the step to the next, and the side of the square
/// SchaleDB's icon is drawn in.
const FACE: (f32, f32) = (242.0, 1026.0);
const FACE_STEP: f32 = 139.3;
const FACE_SIDE: f32 = 82.0;
/// The rows a damage label lies in, above its bar, and how far it reaches either side of
/// its face's middle at most (short of the next label).
const LABELS: (f32, f32) = (480.0, 965.0);
const LABEL_HALF: f32 = 69.0;

/// The sizes the parts are compared at.
pub(crate) const TITLE_SIZE: (u32, u32) = (46, 14);
pub(crate) const ROLE_SIZE: (u32, u32) = (16, 16);
pub(crate) const ICON_SIZE: (u32, u32) = (16, 16);
const DIGIT_SIZE: (u32, u32) = (10, 14);
const FACE_SIZE: u32 = 24;
const PLATE_HEIGHT: u32 = 32;

/// A frame and how large it draws the game: the measured screen's parts scale with the
/// width of a 16:9 window (Aoi's `screen::unit`) about the frame's middle.
pub(crate) struct Sheet<'a> {
    pub(crate) frame: &'a RgbImage,
    pub(crate) scale: f32,
}

/// How large a screen of this size draws the game beside the measured one; `None` for a
/// screen too small to read, or upright.
pub(crate) fn scale(width: u32, height: u32) -> Option<f32> {
    let (width, height) = (width as f32, height as f32);
    let wide = width * 9.0 / 16.0;
    let unit = if (wide - height).abs() < 1.0 {
        height
    } else {
        wide
    };
    let drawn = unit * 16.0 / 9.0;
    (width > height && drawn >= SMALLEST).then_some(drawn / MEASURED.0)
}

/// Which vertical edge a UI element attaches to on non-16:9 screens (such as PC 4:3 1280x960),
/// matching Aoi's `screen::Anchor`: top bars attach to `Top`, centered modals to `Middle`, and
/// bottom bars to `Bottom`. On 16:9 windows all three produce the same pixel position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    Top,
    Middle,
    Bottom,
}

/// Where a point of the measured screen lies on a screen of `size` drawn at `scale`,
/// vertically anchored to `anchor`.
pub(crate) fn spot_at(
    (width, height): (u32, u32),
    scale: f32,
    (x, y): (f32, f32),
    anchor: Anchor,
) -> (f32, f32) {
    let px = width as f32 / 2.0 + (x - MEASURED.0 / 2.0) * scale;
    let py = match anchor {
        Anchor::Top => y * scale,
        Anchor::Middle => height as f32 / 2.0 + (y - MEASURED.1 / 2.0) * scale,
        Anchor::Bottom => height as f32 - (MEASURED.1 - y) * scale,
    };
    (px, py)
}

/// Where a point of the measured screen lies on a screen of `size` drawn at `scale`
/// (vertically centered, for modal dialogs).
pub(crate) fn spot(size: (u32, u32), scale: f32, point: (f32, f32)) -> (f32, f32) {
    spot_at(size, scale, point, Anchor::Middle)
}

/// The point of the measured screen that lies at a point of a screen of `size` drawn at
/// `scale` with vertical `anchor`: `spot_at` the other way.
#[cfg(any(windows, test))]
pub(crate) fn measured_at(
    (width, height): (u32, u32),
    scale: f32,
    (x, y): (f32, f32),
    anchor: Anchor,
) -> (f32, f32) {
    let mx = (x - width as f32 / 2.0) / scale + MEASURED.0 / 2.0;
    let my = match anchor {
        Anchor::Top => y / scale,
        Anchor::Middle => (y - height as f32 / 2.0) / scale + MEASURED.1 / 2.0,
        Anchor::Bottom => MEASURED.1 - (height as f32 - y) / scale,
    };
    (mx, my)
}

/// The point of the measured screen that lies at a point of a screen of `size` drawn at
/// `scale`: `spot` the other way.
#[cfg(any(windows, test))]
pub(crate) fn measured(size: (u32, u32), scale: f32, point: (f32, f32)) -> (f32, f32) {
    measured_at(size, scale, point, Anchor::Middle)
}

impl<'a> Sheet<'a> {
    /// `None` for a screen `scale` does not read.
    pub(crate) fn of(frame: &'a RgbImage) -> Option<Self> {
        scale(frame.width(), frame.height()).map(|scale| Self { frame, scale })
    }

    /// Where a point of the measured screen lies in the frame.
    pub(crate) fn spot(&self, point: (f32, f32)) -> (f32, f32) {
        spot(self.frame.dimensions(), self.scale, point)
    }

    /// The frame's pixel bounds `(x0, y0, width, height)` of `area`, moved `shift` to the right
    /// and anchored vertically to `anchor`.
    pub(crate) fn rect_at(
        &self,
        (left, top, right, bottom): Area,
        shift: f32,
        anchor: Anchor,
    ) -> Option<(u32, u32, u32, u32)> {
        let dims = self.frame.dimensions();
        let ((x0, y0), (x1, y1)) = (
            spot_at(dims, self.scale, (left + shift, top), anchor),
            spot_at(dims, self.scale, (right + shift, bottom), anchor),
        );
        let (x0, y0, x1, y1) = (x0.round(), y0.round(), x1.round(), y1.round());
        let inside = x0 >= 0.0
            && y0 >= 0.0
            && x1 <= dims.0 as f32
            && y1 <= dims.1 as f32
            && x1 > x0
            && y1 > y0;
        inside.then_some((x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32))
    }

    /// The frame's pixel bounds `(x0, y0, width, height)` of `area`, moved `shift` to the right.
    pub(crate) fn rect(&self, area: Area, shift: f32) -> Option<(u32, u32, u32, u32)> {
        self.rect_at(area, shift, Anchor::Middle)
    }

    /// The frame's pixels of `area`, moved `shift` to the right and anchored vertically to `anchor`.
    pub(crate) fn crop_at(&self, area: Area, shift: f32, anchor: Anchor) -> Option<RgbImage> {
        let (x0, y0, w, h) = self.rect_at(area, shift, anchor)?;
        Some(imageops::crop_imm(self.frame, x0, y0, w, h).to_image())
    }

    /// The frame's pixels of `area`, moved `shift` to the right.
    pub(crate) fn crop(&self, area: Area, shift: f32) -> Option<RgbImage> {
        self.crop_at(area, shift, Anchor::Middle)
    }
}

/// A pixel's brightest and darkest channel.
fn range(pixel: &Rgb<u8>) -> (i32, i32) {
    let [r, g, b] = pixel.0.map(i32::from);
    (r.max(g).max(b), r.min(g).min(b))
}

/// The dark grey of a damage label, and of the outline of "Lose".
fn dark(pixel: &Rgb<u8>) -> bool {
    let (max, min) = range(pixel);
    max < 100 && max - min < 30
}

/// How much of a pixel is the dark ink of the title and the names: none of the white and
/// the pink behind them, nor of the flowers around a player's picture. By degrees: cut at
/// one darkness, a letter's thin strokes came and went with the window's size.
pub(crate) fn ink(pixel: &Rgb<u8>) -> u8 {
    ((190 - range(pixel).0) * 2).clamp(0, 255) as u8
}
/// A column of a name's line holds a letter from this much ink.
pub(crate) const INKED: u8 = 128;

/// The yellow of "Win".
fn yellow(pixel: &Rgb<u8>) -> bool {
    let [r, g, b] = pixel.0.map(i32::from);
    r > 200 && g > 130 && b < 120 && r - b > 110
}

/// How blue a pixel is: the sword and the shield, on the attacker's white and the
/// defender's pink alike.
pub(crate) fn blue(pixel: &Rgb<u8>) -> u8 {
    (i32::from(pixel.0[2]) - i32::from(pixel.0[0])).clamp(0, 255) as u8
}

/// How much of `of` each pixel of `area` is, as a picture of `size`: a shape to compare
/// whatever the window's size.
pub(crate) fn shape(
    area: &RgbImage,
    of: fn(&Rgb<u8>) -> u8,
    (width, height): (u32, u32),
) -> GrayImage {
    let drawn = GrayImage::from_fn(area.width(), area.height(), |x, y| {
        Luma([of(area.get_pixel(x, y))])
    });
    imageops::resize(&drawn, width, height, FilterType::Triangle)
}

/// How alike two pictures of one size are: their correlation, -1 for a flat one.
pub(crate) fn likeness(a: &GrayImage, b: &GrayImage) -> f32 {
    let n = a.len() as f32;
    let (mut sa, mut sb, mut saa, mut sbb, mut sab) = (0.0f32, 0.0, 0.0, 0.0, 0.0);
    for (a, b) in a.iter().zip(b.iter()) {
        let (a, b) = (f32::from(*a), f32::from(*b));
        sa += a;
        sb += b;
        saa += a * a;
        sbb += b * b;
        sab += a * b;
    }
    let (var_a, var_b) = (saa - sa * sa / n, sbb - sb * sb / n);
    if var_a <= 0.0 || var_b <= 0.0 {
        return -1.0;
    }
    (sab - sa * sb / n) / (var_a * var_b).sqrt()
}

/// How far two pictures of one size are apart: the mean difference of their pixels.
pub(crate) fn distance(a: &GrayImage, b: &GrayImage) -> f32 {
    let sum: u32 = a
        .iter()
        .zip(b.iter())
        .map(|(a, b)| u32::from(a.abs_diff(*b)))
        .sum();
    sum as f32 / a.len() as f32
}

/// The nearest of `distances` if it is near enough and leads the next clearly: its index.
pub(crate) fn clear(distances: impl Iterator<Item = f32>, near: f32) -> Option<usize> {
    let (mut best, mut next) = ((f32::MAX, 0), f32::MAX);
    for (at, distance) in distances.enumerate() {
        if distance < best.0 {
            next = best.0;
            best = (distance, at);
        } else if distance < next {
            next = distance;
        }
    }
    (best.0 <= near && best.0 <= LEAD * next).then_some(best.1)
}

/// The nearest reference is taken when no other is within this share of its distance
/// (Aoi's ratio for its letters).
const LEAD: f32 = 0.6;

/// Highest-scoring continuous-grayscale ZNCC candidate when it clears `min_score` and leads
/// the runner-up by at least `min_margin` (matching Aoi's `strip` ZNCC matching discipline).
/// Rejects if any candidate score is non-finite.
pub(crate) fn clear_zncc(
    scores: impl Iterator<Item = f32>,
    min_score: f32,
    min_margin: f32,
) -> Option<usize> {
    let mut best = (f32::NEG_INFINITY, 0usize);
    let mut next = f32::NEG_INFINITY;
    let mut count = 0usize;
    for (at, score) in scores.enumerate() {
        if !score.is_finite() {
            return None;
        }
        count += 1;
        if score > best.0 {
            next = best.0;
            best = (score, at);
        } else if score > next {
            next = score;
        }
    }
    if count == 0 || best.0 < min_score {
        return None;
    }
    if count > 1 && best.0 - next < min_margin {
        return None;
    }
    Some(best.1)
}

/// The shape of the title's place, for `make_refs` and the reader.
pub fn title_shape(frame: &RgbImage) -> Option<GrayImage> {
    let sheet = Sheet::of(frame)?;
    Some(shape(&sheet.crop(TITLE, 0.0)?, ink, TITLE_SIZE))
}

/// The shape of a side's role picture, for `make_refs` and the reader.
pub fn role_shape(frame: &RgbImage, right: bool) -> Option<GrayImage> {
    let sheet = Sheet::of(frame)?;
    let shift = if right { SIDE - ROLE_SHORT } else { 0.0 };
    Some(shape(&sheet.crop(ROLE, shift)?, blue, ROLE_SIZE))
}

/// The shape of the middle of a side's player picture, for `make_refs` and the reader.
pub fn icon_shape(frame: &RgbImage, right: bool) -> Option<GrayImage> {
    let sheet = Sheet::of(frame)?;
    Some(shape(&sheet.crop(ICON, shift(right))?, blue, ICON_SIZE))
}

/// The name a side of a record draws, for `make_refs` and the reader: of a player hiding
/// theirs, the word the game writes in its place.
pub fn name(frame: &RgbImage, right: bool) -> Option<Plate> {
    let sheet = Sheet::of(frame)?;
    plate(&sheet.crop(NAME, shift(right))?, sheet.scale)
}

fn shift(right: bool) -> f32 {
    if right { SIDE } else { 0.0 }
}

/// A label is `LABEL_BODY` tall, its digits in its middle, `DIGIT_STEP` apart and
/// `DIGIT_TALL` tall, with `LABEL_PAD` on either side. With the pointer under it, a label
/// is `LABEL_TALL.0` to `LABEL_TALL.1` tall.
const LABEL_BODY: f32 = 30.0;
const LABEL_PAD: f32 = 9.2;
const DIGIT_STEP: f32 = 16.3;
const DIGIT_TALL: f32 = 25.0;
const LABEL_TALL: (f32, f32) = (30.0, 42.0);
/// A label's width may be this far (in digits) off a whole number of digits.
const DIGIT_SLACK: f32 = 0.25;
/// A label lies at any fraction of a pixel, so its digits are cut on a label drawn this
/// many times as large, each about the middle of its own white: cut at whole pixels off
/// the label's edge, a "9" lay 21 from its reference where the next digit lay 29.
const FINE: u32 = 4;
/// A label's digits are white from this brightness.
const WHITE: u8 = 200;

/// A digit's place is found by the middle and the rows of its white, which a shade moves:
/// about every other digit is cut a `FINE`th of a pixel off the place its reference was
/// cut at. So the cuts next to its place are compared as well, and each reference counts
/// at the nearest of them (as a face is looked for about its place). Measured on
/// 2026-11-29 on a 2354×1324 window: the "6" of "16191" lay 13.2 from its reference at its
/// place, where the "8" lay 19.5, and 7.2 a quarter of a pixel left and down. Over six
/// screens drawn 1500 to 2370 wide, every 3 pixels, 29 of 1747 were not read for a digit
/// short of its lead at its place alone (none read wrong); with the cuts about it all are
/// read, a digit 10.0 at most from its reference and half as far as from the next at most.
const ABOUT: [(i64, i64); 8] = [
    (-1, -1),
    (0, -1),
    (1, -1),
    (-1, 0),
    (1, 0),
    (-1, 1),
    (0, 1),
    (1, 1),
];

/// The digits of the damage label over a side's `slot` (0 to 5), each brought to
/// `DIGIT_SIZE` and cut at its place, for `make_refs`.
pub fn digit_cells(frame: &RgbImage, right: bool, slot: usize) -> Option<Vec<GrayImage>> {
    let cuts = digit_cuts(frame, right, slot)?;
    Some(
        cuts.into_iter()
            .map(|mut cuts| cuts.swap_remove(0))
            .collect(),
    )
}

/// Precomputed 1D Triangle filter tap range and normalized weights.
struct TriTap {
    start: u32,
    weights: Vec<f32>,
}

/// Computes exact Triangle filter taps matching `image::imageops::resize(..., FilterType::Triangle)`
/// for output indices in `out_range`.
fn triangle_taps(src_len: u32, dst_len: u32, out_range: Range<u32>) -> Vec<TriTap> {
    let ratio = src_len as f32 / dst_len as f32;
    let sratio = ratio.max(1.0);
    let support = sratio;
    out_range
        .map(|out| {
            let center = (out as f32 + 0.5) * ratio;
            let left = ((center - support).floor() as i64).clamp(0, i64::from(src_len) - 1) as u32;
            let right = ((center + support).ceil() as i64)
                .clamp(i64::from(left) + 1, i64::from(src_len)) as u32;
            let center = center - 0.5;
            let mut weights = Vec::with_capacity((right - left) as usize);
            let mut sum = 0.0f32;
            for i in left..right {
                let d = ((i as f32 - center) / sratio).abs();
                let w = (1.0 - d).max(0.0);
                weights.push(w);
                sum += w;
            }
            let inv = 1.0 / sum;
            for w in &mut weights {
                *w *= inv;
            }
            TriTap {
                start: left,
                weights,
            }
        })
        .collect()
}

/// Fast row-major separable Triangle resize of a grayscale sub-rectangle `(sx, sy, sw, sh)`
/// reusing precomputed taps and a row scratch buffer.
fn resize_gray_with_taps(
    src: &GrayImage,
    (sx, sy, sw): (u32, u32, u32),
    (dst_w, dst_h): (u32, u32),
    vtaps: &[TriTap],
    htaps: &[TriTap],
    row_f32: &mut Vec<f32>,
) -> GrayImage {
    let stride = src.width() as usize;
    let raw = src.as_raw();
    row_f32.resize(sw as usize, 0.0);
    let mut out = vec![0u8; (dst_w * dst_h) as usize];
    for (oy, vtap) in vtaps.iter().enumerate() {
        row_f32[..sw as usize].fill(0.0);
        for (k, &w) in vtap.weights.iter().enumerate() {
            let y = (sy + vtap.start + k as u32) as usize;
            let srow = &raw[y * stride + sx as usize..y * stride + (sx + sw) as usize];
            for (d, &b) in row_f32[..sw as usize].iter_mut().zip(srow) {
                *d += f32::from(b) * w;
            }
        }
        let orow = &mut out[oy * dst_w as usize..(oy + 1) * dst_w as usize];
        for (ox, htap) in htaps.iter().enumerate() {
            let mut acc = 0.0f32;
            let base = htap.start as usize;
            for (k, &w) in htap.weights.iter().enumerate() {
                acc += row_f32[base + k] * w;
            }
            orow[ox] = acc.round().clamp(0.0, 255.0) as u8;
        }
    }
    GrayImage::from_raw(dst_w, dst_h, out).expect("exact output dimensions")
}

fn resize_gray_rect(
    src: &GrayImage,
    (sx, sy, sw, sh): (u32, u32, u32, u32),
    (dst_w, dst_h): (u32, u32),
) -> GrayImage {
    let vtaps = triangle_taps(sh, dst_h, 0..dst_h);
    let htaps = triangle_taps(sw, dst_w, 0..dst_w);
    let mut row_f32 = Vec::new();
    resize_gray_with_taps(
        src,
        (sx, sy, sw),
        (dst_w, dst_h),
        &vtaps,
        &htaps,
        &mut row_f32,
    )
}

/// Extracts digit cuts from an already-cropped damage column `(cw x ch)` at `scale`.
fn digit_cuts_from_column(
    raw: &[u8],
    stride: usize,
    (cx0, cy0, cw, ch): (u32, u32, u32, u32),
    scale: f32,
) -> Option<Vec<Vec<GrayImage>>> {
    let (mut left, mut top, mut end, mut bottom) = (u32::MAX, u32::MAX, 0, 0);
    for y in 0..ch {
        let row = &raw[(cy0 + y) as usize * stride + cx0 as usize * 3
            ..(cy0 + y) as usize * stride + (cx0 + cw) as usize * 3];
        for (x, px) in row.as_chunks::<3>().0.iter().enumerate() {
            if dark(&Rgb(*px)) {
                let x = x as u32;
                left = left.min(x);
                top = top.min(y);
                end = end.max(x + 1);
                bottom = bottom.max(y + 1);
            }
        }
    }
    if end == 0 {
        return None;
    }
    let tall = (bottom - top) as f32 / scale;
    let digits = ((end - left) as f32 / scale - LABEL_PAD * 2.0) / DIGIT_STEP;
    let count = digits.round();
    if !(LABEL_TALL.0..=LABEL_TALL.1).contains(&tall)
        || count < 1.0
        || (digits - count).abs() > DIGIT_SLACK
    {
        return None;
    }
    let label_w = end - left;
    let body = ((LABEL_BODY * scale).round() as u32).min(ch - top);
    let mut label_buf = Vec::with_capacity((label_w * body) as usize);
    for y in 0..body {
        let fy = (cy0 + top + y) as usize;
        let fx = (cx0 + left) as usize;
        let row = &raw[fy * stride + fx * 3..fy * stride + (fx + label_w as usize) * 3];
        for &[r, g, b] in row.as_chunks::<3>().0 {
            let luma =
                (2126u32 * u32::from(r) + 7152u32 * u32::from(g) + 722u32 * u32::from(b)) / 10000;
            label_buf.push(luma as u8);
        }
    }
    let label = GrayImage::from_raw(label_w, body, label_buf)?;
    let fine = resize_gray_rect(&label, (0, 0, label_w, body), (label_w * FINE, body * FINE));
    let (step, tall) = (
        DIGIT_STEP * scale * FINE as f32,
        DIGIT_TALL * scale * FINE as f32,
    );
    // Every digit is as tall as the others: the rows from the first to the last white one,
    // looked for between the label's rounded corners.
    let pad = (LABEL_PAD * scale * FINE as f32 / 2.0) as u32;
    let fine_raw = fine.as_raw();
    let fine_w = fine.width() as usize;
    let white = |y: &u32| {
        let row = &fine_raw[*y as usize * fine_w..(*y as usize + 1) * fine_w];
        row[pad as usize..fine_w - pad as usize]
            .iter()
            .any(|&v| v >= WHITE)
    };
    let (first, last) = (
        (0..fine.height()).find(white)?,
        (0..fine.height()).rfind(white)?,
    );
    let y = (first + last + 1) as f32 / 2.0 - tall / 2.0;
    let (cut_w, cut_h) = (step.round() as u32, tall.round() as u32);
    if cut_w == 0 || cut_h == 0 {
        return None;
    }
    let cut_vtaps = triangle_taps(cut_h, DIGIT_SIZE.1, 0..DIGIT_SIZE.1);
    let cut_htaps = triangle_taps(cut_w, DIGIT_SIZE.0, 0..DIGIT_SIZE.0);
    let mut cut_row = Vec::with_capacity(cut_w as usize);
    (0..count as usize)
        .map(|digit| {
            // The digit's place by the label's edges, then the middle of the white in it.
            let from = fine.width() as f32 / 2.0 + (digit as f32 - count / 2.0) * step;
            let (x0, x1) = (
                from.round() as u32,
                ((from + step).round() as u32).min(fine.width()),
            );
            let (mut white, mut across) = (0.0f32, 0.0f32);
            for y in first..=last {
                let row = &fine_raw[y as usize * fine_w..];
                for x in x0..x1 {
                    let lit = f32::from(row[x as usize].saturating_sub(128));
                    white += lit;
                    across += lit * x as f32;
                }
            }
            let x = across / white - step / 2.0;
            let found = white > 0.0 && x >= 0.0 && y >= 0.0;
            let (x, y) = (x.round() as i64, y.round() as i64);
            let mut cut = |(across, down): (i64, i64)| {
                let (x, y) = (x + across, y + down);
                let inside = found
                    && x >= 0
                    && y >= 0
                    && x as u32 + cut_w <= fine.width()
                    && y as u32 + cut_h <= fine.height();
                inside.then(|| {
                    resize_gray_with_taps(
                        &fine,
                        (x as u32, y as u32, cut_w),
                        DIGIT_SIZE,
                        &cut_vtaps,
                        &cut_htaps,
                        &mut cut_row,
                    )
                })
            };
            let mut cuts = Vec::with_capacity(1 + ABOUT.len());
            cuts.push(cut((0, 0))?);
            for off in ABOUT {
                if let Some(c) = cut(off) {
                    cuts.push(c);
                }
            }
            Some(cuts)
        })
        .collect()
}

/// The cuts of each digit of the damage label over a side's `slot`: the one at its place
/// first, then those `ABOUT` it that lie in the label. The label is the one dark thing in
/// its column: the bars are red and blue.
fn digit_cuts(frame: &RgbImage, right: bool, slot: usize) -> Option<Vec<Vec<GrayImage>>> {
    let sheet = Sheet::of(frame)?;
    let middle = FACE.0 + slot as f32 * FACE_STEP;
    let rect = sheet.rect(
        (middle - LABEL_HALF, LABELS.0, middle + LABEL_HALF, LABELS.1),
        shift(right),
    )?;
    digit_cuts_from_column(
        frame.as_raw(),
        frame.width() as usize * 3,
        rect,
        sheet.scale,
    )
}

/// A gap this wide (on the measured screen) parts the level from the name: within
/// "Lv.90" and within a name the gaps measured 8 at most, between the two 17 at least.
const NAME_GAP: f32 = 13.0;
/// Minimum peak ink in a column to extend a name's left/right crop boundary (preserves
/// thin edge strokes attenuated at 1280px without pulling in clean white/pink background).
const PLATE_EDGE_INK: u8 = 64;
/// Maximum allowed ink in clean background columns inside the gap between "Lv.90" and the
/// player's name (lit white/pink background measures 0; dimmed/fading frames rise above).
const PLATE_GAP_MAX_INK: u8 = 32;
/// Minimum peak ink required in a valid name plate (lit plates measure >= 220 even at
/// 1280px; white/translucent fade frames fall well below this and are rejected).
const PLATE_MIN_PEAK: u8 = 180;

/// The name of the line "Lv.90 name" in `line`: what follows the first wide gap.
pub(crate) fn plate(line: &RgbImage, scale: f32) -> Option<Plate> {
    let col_max: Vec<u8> = (0..line.width())
        .map(|x| {
            (0..line.height())
                .map(|y| ink(line.get_pixel(x, y)))
                .max()
                .unwrap_or(0)
        })
        .collect();
    let mut end = col_max.iter().rposition(|&m| m >= INKED)? + 1;
    let gap = (NAME_GAP * scale).round() as usize;
    let mut blank = 0;
    let mut seen = false;
    let mut gap_start = 0;
    let mut start = (0..end).find(|&x| {
        if col_max[x] >= INKED {
            let starts = seen && blank >= gap;
            if starts {
                gap_start = x - blank;
            }
            (seen, blank) = (true, 0);
            starts
        } else {
            blank += 1;
            false
        }
    })?;
    let min_clean = (gap / 2).max(1);
    let clean_gap = col_max[gap_start..start]
        .iter()
        .filter(|&&m| m < PLATE_GAP_MAX_INK)
        .count();
    if clean_gap < min_clean {
        return None;
    }
    let left_limit = gap_start + min_clean;
    while start > left_limit && col_max[start - 1] >= PLATE_EDGE_INK {
        start -= 1;
    }
    while end < col_max.len() && col_max[end] >= PLATE_EDGE_INK {
        end += 1;
    }
    let name =
        imageops::crop_imm(line, start as u32, 0, (end - start) as u32, line.height()).to_image();
    let width = (name.width() as f32 * PLATE_HEIGHT as f32 / line.height() as f32).round() as u32;
    let drawn = shape(&name, ink, (width.max(1), PLATE_HEIGHT));
    if drawn.as_raw().iter().copied().max().unwrap_or(0) < PLATE_MIN_PEAK {
        return None;
    }
    Some(Plate(drawn))
}

/// Two plates of one name may differ this much in width, and in this many strays.
pub(crate) const PLATE_SLACK: u32 = 3;
const PLATE_STRAYS: u32 = 4;
/// Minimum ink in a 3x3 neighbor of the other plate to partner a dark stroke pixel (>= 160):
/// at 1280px downscaling, thin 1px strokes attenuate from >= 64 down to ~28..63 while absent
/// strokes stay at 0.
const PLATE_NEIGHBOR_INK: u8 = 28;
/// Minimum shifted ZNCC required alongside the stray bound so short names with touching
/// anti-aliased fringes (which measure <= 0.743 across all distinct players) never collide.
const PLATE_ZNCC_MIN: f32 = 0.80;
/// Alignment shifts `(dy, dx)` searched by `Plate::same`: `(0, 0)` first for the common
/// fast path, then vertical shifts up to +-2px (scroll quantization and cross-screen baseline
/// differences) and slight +-1px horizontal shifts (edge-crop quantization at 1280px).
const PLATE_SHIFTS: [(i32, i32); 15] = [
    (0, 0),
    (-1, 0),
    (1, 0),
    (-2, 0),
    (2, 0),
    (0, -1),
    (0, 1),
    (-1, -1),
    (-1, 1),
    (1, -1),
    (1, 1),
    (-2, -1),
    (-2, 1),
    (2, -1),
    (2, 1),
];

impl Plate {
    /// Whether two plates draw the same name: nearly as wide, and at some small alignment
    /// shift (`dy in -2..=2, dx in -1..=1`), every stroke of the one lies on or beside a
    /// stroke of the other (`strays <= PLATE_STRAYS`) with strong global correlation
    /// (`ZNCC >= PLATE_ZNCC_MIN`). Another letter leaves whole strokes without a partner,
    /// however long the name; distinct short names fail ZNCC even when fringes touch.
    pub fn same(&self, other: &Plate) -> bool {
        let (a, b) = (&self.0, &other.0);
        if a.height() != b.height() || a.width().abs_diff(b.width()) > PLATE_SLACK {
            return false;
        }
        let resized;
        let b = if a.width() == b.width() {
            b
        } else {
            resized = imageops::resize(b, a.width(), a.height(), FilterType::Triangle);
            &resized
        };
        for (dy, dx) in PLATE_SHIFTS {
            let first = strays_up_to_shifted(a, b, dy, dx, PLATE_STRAYS);
            if first > PLATE_STRAYS {
                continue;
            }
            let second = strays_up_to_shifted(b, a, -dy, -dx, PLATE_STRAYS - first);
            if first + second <= PLATE_STRAYS && likeness_shifted(a, b, dy, dx) >= PLATE_ZNCC_MIN {
                return true;
            }
        }
        false
    }

    /// Whether the plate draws no player's name but "匿名", the word the game writes in the
    /// place of the name of a player hiding theirs: an opponent's dialog tells such a
    /// player so. (A record tells one by the "?" of the picture as well: `Reader::read`.)
    pub fn hidden(&self) -> bool {
        self.same(Self::word())
    }

    /// "匿名" as a name's plate.
    pub(crate) fn word() -> &'static Plate {
        static WORD: LazyLock<Plate> = LazyLock::new(|| {
            Plate::from_png(include_bytes!("../data/anonymous-name.png"))
                .expect("make_refs writes the references")
        });
        &WORD
    }

    /// The plate as a PNG, to keep.
    pub fn png(&self) -> Vec<u8> {
        let mut png = Vec::new();
        self.0
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .expect("a picture in memory is written");
        png
    }

    /// A plate kept as a PNG.
    pub fn from_png(png: &[u8]) -> Option<Self> {
        Some(Self(image::load_from_memory(png).ok()?.to_luma8()))
    }
}

/// Counts clearly inked pixels (`>= 160`) of `a` at `(x, y)` with no ink (`>= PLATE_NEIGHBOR_INK`)
/// of `b` in the 3x3 neighborhood around `(x + dx, y + dy)`, stopping early once the count
/// exceeds `limit`.
fn strays_up_to_shifted(a: &GrayImage, b: &GrayImage, dy: i32, dx: i32, limit: u32) -> u32 {
    let (width, height) = (a.width() as usize, a.height() as usize);
    let (wi, hi) = (width as i32, height as i32);
    let a_raw = a.as_raw();
    let b_raw = b.as_raw();
    let mut count = 0u32;
    for y in 0..height {
        let by = y as i32 + dy;
        let ny0 = (by - 1).max(0);
        let ny1 = (by + 1).min(hi - 1);
        let a_row = &a_raw[y * width..(y + 1) * width];
        for (x, &px) in a_row.iter().enumerate() {
            if px < 160 {
                continue;
            }
            let bx = x as i32 + dx;
            let nx0 = (bx - 1).max(0);
            let nx1 = (bx + 1).min(wi - 1);
            let mut has_neighbor = false;
            if ny0 <= ny1 && nx0 <= nx1 {
                let (nx0, nx1) = (nx0 as usize, nx1 as usize);
                'neighbor: for ny in ny0 as usize..=ny1 as usize {
                    let b_row = &b_raw[ny * width..(ny + 1) * width];
                    for &bpx in &b_row[nx0..=nx1] {
                        if bpx >= PLATE_NEIGHBOR_INK {
                            has_neighbor = true;
                            break 'neighbor;
                        }
                    }
                }
            }
            if !has_neighbor {
                count += 1;
                if count > limit {
                    return count;
                }
            }
        }
    }
    count
}

/// Zero-mean normalized cross-correlation (ZNCC) between `a[y, x]` and `b[y + dy, x + dx]`
/// over their overlapping rectangle; returns `-1.0` for an empty or flat overlap.
fn likeness_shifted(a: &GrayImage, b: &GrayImage, dy: i32, dx: i32) -> f32 {
    let (w, h) = (a.width() as i32, a.height() as i32);
    let y0 = (-dy).max(0);
    let y1 = (h - dy).min(h);
    let x0 = (-dx).max(0);
    let x1 = (w - dx).min(w);
    if y0 >= y1 || x0 >= x1 {
        return -1.0;
    }
    let width = a.width() as usize;
    let a_raw = a.as_raw();
    let b_raw = b.as_raw();
    let n = ((y1 - y0) * (x1 - x0)) as f32;
    let (mut sa, mut sb, mut saa, mut sbb, mut sab) = (0.0f32, 0.0, 0.0, 0.0, 0.0);
    for y in y0..y1 {
        let a_row = &a_raw[y as usize * width..(y as usize + 1) * width];
        let b_row = &b_raw[(y + dy) as usize * width..((y + dy) as usize + 1) * width];
        for x in x0..x1 {
            let av = f32::from(a_row[x as usize]);
            let bv = f32::from(b_row[(x + dx) as usize]);
            sa += av;
            sb += bv;
            saa += av * av;
            sbb += bv * bv;
            sab += av * bv;
        }
    }
    let (var_a, var_b) = (saa - sa * sa / n, sbb - sb * sb / n);
    if var_a <= 0.0 || var_b <= 0.0 {
        return -1.0;
    }
    (sab - sa * sb / n) / (var_a * var_b).sqrt()
}

/// "Win" is a fifth yellow and "Lose" has none; "Lose" is an eighth dark grey (its
/// outline), measured over `RESULT`.
const WIN_YELLOW: f32 = 0.1;
const LOSE_YELLOW: f32 = 0.005;
const LOSE_DARK: f32 = 0.05;

/// Whether the side won, from the word in `area`.
pub(crate) fn won(area: &RgbImage) -> Option<bool> {
    let share = |is: fn(&Rgb<u8>) -> bool| {
        area.pixels().filter(|pixel| is(pixel)).count() as f32
            / (area.width() * area.height()) as f32
    };
    let (yellow, dark) = (share(yellow), share(dark));
    if yellow >= WIN_YELLOW {
        Some(true)
    } else if yellow <= LOSE_YELLOW && dark >= LOSE_DARK {
        Some(false)
    } else {
        None
    }
}

/// The specials in the order a team is kept in (see `Team`).
fn in_order(mut team: Team) -> Team {
    if team[4].student > team[5].student {
        team.swap(4, 5);
    }
    team
}

/// Active ROI of a `FACE_SIZE x FACE_SIZE` student icon (rows `3..21`, cols `4..19`).
pub(crate) const FACE_Y0: u32 = FACE_SIZE / 8;
pub(crate) const FACE_Y1: u32 = FACE_SIZE * 7 / 8;
pub(crate) const FACE_X0: u32 = FACE_SIZE / 5;
pub(crate) const FACE_X1: u32 = FACE_SIZE * 4 / 5;
pub(crate) const FACE_ROI_H: usize = (FACE_Y1 - FACE_Y0) as usize;
pub(crate) const FACE_ROI_W: usize = (FACE_X1 - FACE_X0) as usize;
pub(crate) const FACE_ROI_PIXELS: usize = FACE_ROI_H * FACE_ROI_W;

/// Contiguous, precomputed face templates for one squad, stored once in packed `0xMMBBGGRR`
/// layout (`MM` is `0xFF` where opaque, `0x00` otherwise) and shared by both CPU SIMD
/// matching and direct GPU buffer upload.
pub(crate) struct SquadBank {
    pub(crate) students: Box<[i64]>,
    /// Prefix sums of opaque channel counts across ROI rows `0..=FACE_ROI_H`.
    pub(crate) row_counts: Box<[[u16; FACE_ROI_H + 1]]>,
    /// Packed `0xMMBBGGRR` pixels (`FACE_ROI_PIXELS` u32 per student).
    pub(crate) packed_gpu: Box<[u32]>,
}

impl SquadBank {
    fn from_students(students: &[crate::Student], squad: Squad) -> Self {
        let count = students.iter().filter(|s| s.squad == squad).count();
        let mut ids = Vec::with_capacity(count);
        let mut row_counts = Vec::with_capacity(count);
        let mut packed_gpu = Vec::with_capacity(count * FACE_ROI_PIXELS);

        for student in students.iter().filter(|s| s.squad == squad) {
            let bytes =
                crate::icon(student.id).expect("tools/schaledb/update.ps1 fetches every icon");
            let icon = image::load_from_memory(bytes)
                .expect("an icon is a picture")
                .to_rgba8();
            let icon = imageops::resize(&icon, FACE_SIZE, FACE_SIZE, FilterType::Triangle);

            let mut prefix = [0u16; FACE_ROI_H + 1];
            let mut total = 0u16;

            for ry in 0..FACE_ROI_H {
                let y = FACE_Y0 + ry as u32;
                for rx in 0..FACE_ROI_W {
                    let x = FACE_X0 + rx as u32;
                    let [r, g, b, alpha] = icon.get_pixel(x, y).0;
                    if alpha >= 250 {
                        total += 3;
                        packed_gpu.push(
                            u32::from(r)
                                | (u32::from(g) << 8)
                                | (u32::from(b) << 16)
                                | (0xFFu32 << 24),
                        );
                    } else {
                        packed_gpu.push(0);
                    }
                }
                prefix[ry + 1] = total;
            }
            ids.push(student.id);
            row_counts.push(prefix);
        }

        Self {
            students: ids.into_boxed_slice(),
            row_counts: row_counts.into_boxed_slice(),
            packed_gpu: packed_gpu.into_boxed_slice(),
        }
    }

    /// Number of opaque RGB channels for student `index` in icon rows `rows`.
    #[inline]
    pub(crate) fn channel_count(&self, index: usize, rows: &Range<u32>) -> u32 {
        let r0 = rows.start.saturating_sub(FACE_Y0).min(FACE_ROI_H as u32) as usize;
        let r1 = rows.end.saturating_sub(FACE_Y0).min(FACE_ROI_H as u32) as usize;
        let prefix = &self.row_counts[index];
        u32::from(prefix[r1] - prefix[r0]).max(1)
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        std::mem::size_of_val(&*self.students)
            + std::mem::size_of_val(&*self.row_counts)
            + std::mem::size_of_val(&*self.packed_gpu)
    }
}

/// Branchless L1 distance over packed `0xMMBBGGRR` pixels (patch alpha byte is ignored,
/// template high byte `0xFF` or `0x00` masks RGB differences).
#[inline]
fn roi_abs_diff_packed(patch: &[u32], tmpl: &[u32]) -> u32 {
    let mut sum = 0u32;
    for (&p, &t) in patch.iter().zip(tmpl) {
        let [pr, pg, pb, _] = p.to_le_bytes();
        let [tr, tg, tb, m] = t.to_le_bytes();
        sum += u32::from(pr.abs_diff(tr) & m)
            + u32::from(pg.abs_diff(tg) & m)
            + u32::from(pb.abs_diff(tb) & m);
    }
    sum
}

/// Reusable scratch buffer for zero-allocation Triangle ROI patch extraction.
struct FaceScratch {
    cached_dims: (u32, u32, u32, u32),
    vtaps: Vec<TriTap>,
    htaps: Vec<TriTap>,
    x_span: (u32, u32),
    row_f32: Vec<f32>,
}

impl FaceScratch {
    fn new() -> Self {
        Self {
            cached_dims: (0, 0, 0, 0),
            vtaps: Vec::new(),
            htaps: Vec::new(),
            x_span: (0, 0),
            row_f32: Vec::new(),
        }
    }

    /// Extracts rows `r0..r1` (in `FACE_Y0..FACE_Y1`) and cols `FACE_X0..FACE_X1` of a
    /// `FACE_SIZE x FACE_SIZE` Triangle resize of `frame[x0..x0+sw, y0..y0+sh]` directly
    /// into `dst` (packed `0x00BBGGRR`, matching `SquadBank::packed_gpu` layout).
    fn extract_roi(
        &mut self,
        frame: &RgbImage,
        (x0, y0, sw, sh): (u32, u32, u32, u32),
        r0: u32,
        r1: u32,
        dst: &mut [u32; FACE_ROI_PIXELS],
    ) {
        let dims = (sw, sh, r0, r1);
        if self.cached_dims != dims {
            self.vtaps = triangle_taps(sh, FACE_SIZE, r0..r1);
            self.htaps = triangle_taps(sw, FACE_SIZE, FACE_X0..FACE_X1);
            let min_x = self.htaps.first().map_or(0, |t| t.start);
            let max_x = self
                .htaps
                .last()
                .map_or(0, |t| t.start + t.weights.len() as u32);
            self.x_span = (min_x, max_x);
            self.row_f32.resize((max_x - min_x) as usize * 3, 0.0);
            self.cached_dims = dims;
        }
        let stride = frame.width() as usize * 3;
        let raw = frame.as_raw();
        let (min_x, max_x) = self.x_span;
        let span_bytes = (max_x - min_x) as usize * 3;
        let x_off = (x0 + min_x) as usize * 3;

        for (i, vtap) in self.vtaps.iter().enumerate() {
            let ry = (r0 - FACE_Y0) as usize + i;
            self.row_f32[..span_bytes].fill(0.0);
            for (k, &w) in vtap.weights.iter().enumerate() {
                let fy = (y0 + vtap.start + k as u32) as usize;
                let srow = &raw[fy * stride + x_off..fy * stride + x_off + span_bytes];
                for (d, &b) in self.row_f32[..span_bytes].iter_mut().zip(srow) {
                    *d += f32::from(b) * w;
                }
            }
            let out_row = &mut dst[ry * FACE_ROI_W..(ry + 1) * FACE_ROI_W];
            for (rx, htap) in self.htaps.iter().enumerate() {
                let base = (htap.start - min_x) as usize * 3;
                let (mut r, mut g, mut b) = (0.0f32, 0.0f32, 0.0f32);
                for (k, &w) in htap.weights.iter().enumerate() {
                    let idx = base + k * 3;
                    r += self.row_f32[idx] * w;
                    g += self.row_f32[idx + 1] * w;
                    b += self.row_f32[idx + 2] * w;
                }
                let rb = r.round().clamp(0.0, 255.0) as u32;
                let gb = g.round().clamp(0.0, 255.0) as u32;
                let bb = b.round().clamp(0.0, 255.0) as u32;
                out_row[rx] = rb | (gb << 8) | (bb << 16);
            }
        }
    }
}

/// Measured on 2026-11-17 over the fixture drawn 1500 to 2370 wide, every 3 pixels (291
/// widths, none read wrong, 2 not read for a digit short of its lead):
/// a face lay 7.9 at most from its student's icon and 15.9 at least from any other;
pub(crate) const FACE_NEAR: f32 = 10.0;
/// Minimum ZNCC correlation, runner-up margin, and per-cell contrast (`max - min`) for damage
/// label digits across 1280..2370 wide (measured over all 6 battle-record fixtures at
/// 1280..native: min ZNCC 0.977, min margin 0.081).
const DIGIT_ZNCC_MIN: f32 = 0.90;
const DIGIT_ZNCC_MARGIN: f32 = 0.05;
const DIGIT_MIN_CONTRAST: u8 = 64;
/// the title was 0.989 like its reference at least, a role's picture 0.99 like its own
/// and 0.63 like the other at most.
pub(crate) const LIKE: f32 = 0.9;
/// A player's picture this little like the "?" is another picture; one between is not read.
/// Over two screens drawn at the same 291 widths, the "?" was 0.987 like its reference at
/// least, and two players' own pictures 0.034 at most.
pub(crate) const UNLIKE: f32 = 0.5;

/// Where a face is looked for about its place: the sizes of the square against the usual
/// one, and the pixels off it across and down.
pub(crate) struct Places {
    pub(crate) sizes: &'static [f32],
    pub(crate) off: &'static [f32],
}

/// An icon's face fills its square more or less (マリナ's fitted 86 wide where the others
/// fitted 80 to 83).
pub(crate) const NEAR_BY: Places = Places {
    sizes: &[0.94, 1.0, 1.06],
    off: &[-1.5, 0.0, 1.5],
};
/// Looked at when the places near by do not tell the student: ツクヨ's icon fitted 79 wide,
/// 3 right of its place and 1 up. Measured on 2026-11-17: near by it lay 10.3 from her icon
/// (22.7 from the next student's), here 4.3.
pub(crate) const FARTHER: Places = Places {
    sizes: &[0.91, 0.94, 0.97, 1.0, 1.03, 1.06, 1.09],
    off: &[-4.5, -3.0, -1.5, 0.0, 1.5, 3.0, 4.5],
};

/// Only the students whose icons lie within this near by are looked for farther off: so a
/// square that shows no student costs no more, and one that shows a student a little.
pub(crate) const FACE_FAR: f32 = 25.0;

/// One face slot to classify in a batched query.
#[derive(Clone)]
pub(crate) struct FaceQuery {
    pub(crate) middle: (f32, f32),
    pub(crate) side: f32,
    pub(crate) rows: Range<u32>,
    pub(crate) squad: Squad,
}

/// What a side of the record shows.
struct Side {
    attacks: bool,
    won: bool,
    party: Party,
}

/// Reads battle records with the references built into the program.
pub struct Reader {
    pub(crate) title: GrayImage,
    /// The attacker's sword and the defender's shield.
    pub(crate) roles: [GrayImage; 2],
    /// The "?" an anonymous player's picture shows.
    pub(crate) anonymous: GrayImage,
    /// The digits 0 to 9.
    digits: Vec<GrayImage>,
    /// Contiguous face template banks per squad.
    main_faces: SquadBank,
    support_faces: SquadBank,
    /// The digits 0 to 9 of the time a row of the list tells, and its kanji (see `list`).
    pub(crate) ago_digits: Vec<GrayImage>,
    pub(crate) ago_kanji: Vec<GrayImage>,
    /// "対戦相手", the title of the dialog `opponent` reads.
    pub(crate) front: GrayImage,
    /// "編成", the title of the dialog `formation` reads.
    pub(crate) forming: GrayImage,
    /// "攻撃編成", the title of the screen `standby` reads, the "STRIKER SLOT" of a place
    /// of it nobody stands in, and the "SPECIAL" its button says when it is turned to the
    /// specials.
    pub(crate) standing: GrayImage,
    pub(crate) vacant: GrayImage,
    pub(crate) turned: GrayImage,
    /// Ranking modal title ("戦術対抗戦詳細"), active tab ("順位リスト"), anonymous "?" icon,
    /// rank digits 0..=9, rank kanji ("位"), and student star badge digits 1..=5 (see `ranking`).
    pub(crate) ranking_title: GrayImage,
    pub(crate) ranking_tab: GrayImage,
    pub(crate) ranking_anonymous: GrayImage,
    pub(crate) ranking_digits: Vec<GrayImage>,
    pub(crate) ranking_kanji: GrayImage,
    pub(crate) ranking_stars: Vec<GrayImage>,
}

impl Default for Reader {
    fn default() -> Self {
        Self::new()
    }
}

impl Reader {
    pub fn new() -> Self {
        let reference = |bytes: &[u8]| {
            image::load_from_memory(bytes)
                .expect("make_refs writes the references")
                .to_luma8()
        };
        let digits = reference(include_bytes!("../data/digits.png"));
        // A strip of pictures side by side, each `wide`.
        let strip = |bytes: &[u8], wide: u32| -> Vec<GrayImage> {
            let strip = reference(bytes);
            (0..strip.width() / wide)
                .map(|at| imageops::crop_imm(&strip, at * wide, 0, wide, strip.height()).to_image())
                .collect()
        };
        let students = crate::cached_students();
        Self {
            ago_digits: strip(
                include_bytes!("../data/ago-digits.png"),
                crate::list::DIGIT_SIZE.0,
            ),
            ago_kanji: strip(
                include_bytes!("../data/ago-kanji.png"),
                crate::list::KANJI_SIZE.0,
            ),
            title: reference(include_bytes!("../data/title.png")),
            roles: [
                reference(include_bytes!("../data/attack.png")),
                reference(include_bytes!("../data/defense.png")),
            ],
            anonymous: reference(include_bytes!("../data/anonymous.png")),
            front: reference(include_bytes!("../data/opponent.png")),
            forming: reference(include_bytes!("../data/formation.png")),
            standing: reference(include_bytes!("../data/standby.png")),
            vacant: reference(include_bytes!("../data/standby-empty.png")),
            turned: reference(include_bytes!("../data/standby-special.png")),
            ranking_title: reference(include_bytes!("../data/ranking-title.png")),
            ranking_tab: reference(include_bytes!("../data/ranking-tab.png")),
            ranking_anonymous: reference(include_bytes!("../data/ranking-anonymous.png")),
            ranking_digits: strip(
                include_bytes!("../data/ranking-digits.png"),
                crate::ranking::RANK_DIGIT_SIZE.0,
            ),
            ranking_kanji: reference(include_bytes!("../data/ranking-kanji.png")),
            ranking_stars: strip(
                include_bytes!("../data/ranking-stars.png"),
                crate::ranking::STAR_DIGIT_SIZE.0,
            ),
            digits: (0..10)
                .map(|digit| {
                    imageops::crop_imm(&digits, digit * DIGIT_SIZE.0, 0, DIGIT_SIZE.0, DIGIT_SIZE.1)
                        .to_image()
                })
                .collect(),
            main_faces: SquadBank::from_students(students, Squad::Main),
            support_faces: SquadBank::from_students(students, Squad::Support),
        }
    }

    pub(crate) fn face_bank(&self, squad: Squad) -> &SquadBank {
        match squad {
            Squad::Main => &self.main_faces,
            Squad::Support => &self.support_faces,
        }
    }

    /// Approximate heap bytes owned by this reader (face banks and reference shapes).
    pub fn heap_bytes(&self) -> usize {
        let gray = |img: &GrayImage| img.as_raw().capacity();
        let vec_gray =
            |v: &[GrayImage]| std::mem::size_of_val(v) + v.iter().map(gray).sum::<usize>();
        self.main_faces.heap_bytes()
            + self.support_faces.heap_bytes()
            + gray(&self.title)
            + self.roles.iter().map(gray).sum::<usize>()
            + gray(&self.anonymous)
            + vec_gray(&self.digits)
            + vec_gray(&self.ago_digits)
            + vec_gray(&self.ago_kanji)
            + gray(&self.front)
            + gray(&self.forming)
            + gray(&self.standing)
            + gray(&self.vacant)
            + gray(&self.turned)
            + gray(&self.ranking_title)
            + gray(&self.ranking_tab)
            + gray(&self.ranking_anonymous)
            + vec_gray(&self.ranking_digits)
            + gray(&self.ranking_kanji)
            + vec_gray(&self.ranking_stars)
    }

    /// Whether a frame shows a battle record, by its title: so a record is known as one
    /// while a part of it does not read.
    pub fn titled(&self, frame: &RgbImage) -> bool {
        title_shape(frame).is_some_and(|title| likeness(&title, &self.title) >= LIKE)
    }

    /// The battle a frame's record shows, or `None` for any other screen and for a record
    /// with a part that does not read.
    pub fn read(&self, frame: &RgbImage) -> Option<Battle> {
        if !self.titled(frame) {
            return None;
        }
        let (left, right) = (self.side(frame, false)?, self.side(frame, true)?);
        if left.attacks == right.attacks || left.won == right.won {
            return None;
        }
        let user_attacked = left.attacks;
        let (attacker, defender) = if left.attacks {
            (left, right)
        } else {
            (right, left)
        };
        Some(Battle {
            user_attacked,
            attacker_won: attacker.won,
            attacker: attacker.party,
            defender: defender.party,
        })
    }

    fn side(&self, frame: &RgbImage, right: bool) -> Option<Side> {
        let sheet = Sheet::of(frame)?;
        let role = role_shape(frame, right)?;
        let [attack, defense] = self.roles.each_ref().map(|known| likeness(&role, known));
        if attack.max(defense) < LIKE || attack.min(defense) >= LIKE {
            return None;
        }
        let queries: Vec<FaceQuery> = (0..6)
            .map(|slot| FaceQuery {
                middle: (FACE.0 + slot as f32 * FACE_STEP + shift(right), FACE.1),
                side: FACE_SIDE,
                rows: 0..FACE_SIZE,
                squad: if slot < 4 {
                    Squad::Main
                } else {
                    Squad::Support
                },
            })
            .collect();
        let students = self.faces_cpu(&sheet, &queries);
        let mut team = [Fighter {
            student: 0,
            damage: 0,
        }; 6];
        for (slot, fighter) in team.iter_mut().enumerate() {
            *fighter = Fighter {
                student: students[slot]?,
                damage: self.damage(frame, right, slot)?,
            };
        }
        // An anonymous player's name says nothing of who it is: the picture tells them.
        let hidden = likeness(&icon_shape(frame, right)?, &self.anonymous);
        let plate = if hidden >= LIKE {
            None
        } else if hidden <= UNLIKE {
            Some(name(frame, right)?)
        } else {
            return None;
        };
        Some(Side {
            attacks: attack > defense,
            won: won(&sheet.crop(RESULT, shift(right))?)?,
            party: Party {
                plate,
                team: in_order(team),
            },
        })
    }

    /// Resolves a batch of face slots on CPU using contiguous SIMD templates and early
    /// empty-slot rejection.
    pub(crate) fn faces_cpu(&self, sheet: &Sheet, queries: &[FaceQuery]) -> Vec<Option<i64>> {
        let mut scratch = FaceScratch::new();
        let mut patches = Vec::with_capacity(27);
        let mut min_sums = Vec::new();
        let mut near_dists = Vec::new();
        let mut may_be = Vec::new();

        queries
            .iter()
            .map(|q| {
                let bank = self.face_bank(q.squad);
                let r0 = q.rows.start.max(FACE_Y0);
                let r1 = q.rows.end.min(FACE_Y1);
                if r0 >= r1 || bank.students.is_empty() {
                    return None;
                }
                let px_lo = (r0 - FACE_Y0) as usize * FACE_ROI_W;
                let px_hi = (r1 - FACE_Y0) as usize * FACE_ROI_W;
                let n_students = bank.students.len();

                // Stage 1: NEAR_BY (27 patches) against all students in squad.
                patches.clear();
                for &size in NEAR_BY.sizes {
                    let half = q.side * size / 2.0;
                    for &down in NEAR_BY.off {
                        for &across in NEAR_BY.off {
                            let (x, y) = (q.middle.0 + across, q.middle.1 + down);
                            let rect = sheet.rect((x - half, y - half, x + half, y + half), 0.0)?;
                            let mut buf = [0u32; FACE_ROI_PIXELS];
                            scratch.extract_roi(sheet.frame, rect, r0, r1, &mut buf);
                            patches.push(buf);
                        }
                    }
                }
                min_sums.clear();
                min_sums.resize(n_students, u32::MAX);
                for patch in &patches {
                    let p_slice = &patch[px_lo..px_hi];
                    for (s, min_sum) in min_sums.iter_mut().enumerate().take(n_students) {
                        let base = s * FACE_ROI_PIXELS;
                        let d = roi_abs_diff_packed(
                            p_slice,
                            &bank.packed_gpu[base + px_lo..base + px_hi],
                        );
                        if d < *min_sum {
                            *min_sum = d;
                        }
                    }
                }
                near_dists.clear();
                near_dists.extend(
                    min_sums
                        .iter()
                        .enumerate()
                        .map(|(s, &sum)| sum as f32 / bank.channel_count(s, &q.rows) as f32),
                );
                if let Some(at) = clear(near_dists.iter().copied(), FACE_NEAR) {
                    return Some(bank.students[at]);
                }

                // Early empty-slot rejection: skip FARTHER completely when no student is
                // within `FACE_FAR`.
                may_be.clear();
                may_be.extend(
                    near_dists
                        .iter()
                        .enumerate()
                        .filter(|(_, d)| **d <= FACE_FAR)
                        .map(|(s, _)| s),
                );
                if may_be.is_empty() {
                    return None;
                }

                // Stage 2: FARTHER (343 patches) against candidate subset `may_be` only.
                min_sums.clear();
                min_sums.resize(may_be.len(), u32::MAX);
                let mut patch_buf = [0u32; FACE_ROI_PIXELS];
                for &size in FARTHER.sizes {
                    let half = q.side * size / 2.0;
                    for &down in FARTHER.off {
                        for &across in FARTHER.off {
                            let (x, y) = (q.middle.0 + across, q.middle.1 + down);
                            let rect = sheet.rect((x - half, y - half, x + half, y + half), 0.0)?;
                            scratch.extract_roi(sheet.frame, rect, r0, r1, &mut patch_buf);
                            let p_slice = &patch_buf[px_lo..px_hi];
                            for (ci, &s) in may_be.iter().enumerate() {
                                let base = s * FACE_ROI_PIXELS;
                                let d = roi_abs_diff_packed(
                                    p_slice,
                                    &bank.packed_gpu[base + px_lo..base + px_hi],
                                );
                                if d < min_sums[ci] {
                                    min_sums[ci] = d;
                                }
                            }
                        }
                    }
                }
                clear(
                    min_sums.iter().enumerate().map(|(ci, &sum)| {
                        sum as f32 / bank.channel_count(may_be[ci], &q.rows) as f32
                    }),
                    FACE_NEAR,
                )
                .map(|ci| bank.students[may_be[ci]])
            })
            .collect()
    }

    /// Creates a standalone GPU compute engine loaded with this reader's face templates.
    #[cfg(windows)]
    pub fn gpu(&self) -> Result<crate::gpu::GpuEngine, String> {
        crate::gpu::GpuEngine::new_standalone(&self.main_faces, &self.support_faces)
    }

    /// Attaches a GPU compute engine to an existing D3D11 device (e.g. from `windows-capture`).
    #[cfg(windows)]
    pub(crate) fn gpu_on_device(
        &self,
        device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
        context: windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    ) -> Result<crate::gpu::GpuEngine, String> {
        crate::gpu::GpuEngine::new_on_device(device, context, &self.main_faces, &self.support_faces)
    }

    /// Resolves a batch of face queries directly on the GPU-resident frame.
    #[cfg(windows)]
    pub(crate) fn faces_gpu(
        &self,
        gpu: &mut crate::gpu::GpuEngine,
        queries: &[FaceQuery],
    ) -> Option<Vec<Option<i64>>> {
        let sc = gpu.frame_scale()?;
        gpu.match_faces(&self.main_faces, &self.support_faces, sc, queries)
            .ok()
    }

    /// Checks whether the GPU-resident frame shows a battle record title and reads the
    /// full battle if so, returning `(titled, battle)` with a single title ROI readback
    /// and a single batched 12-slot GPU face dispatch.
    #[cfg(windows)]
    pub fn read_gpu(&self, gpu: &mut crate::gpu::GpuEngine) -> (bool, Option<Battle>) {
        let titled = gpu
            .crop_area(TITLE, 0.0)
            .is_some_and(|area| likeness(&shape(&area, ink, TITLE_SIZE), &self.title) >= LIKE);
        if !titled {
            return (false, None);
        }
        let battle = self.read_gpu_body(gpu);
        (true, battle)
    }

    #[cfg(windows)]
    pub(crate) fn read_gpu_body(&self, gpu: &mut crate::gpu::GpuEngine) -> Option<Battle> {
        let scale = gpu.frame_scale()?;
        // Read both roles, both results, both icons, and both names in ONE GPU sync.
        let meta = gpu.crop_areas(&[
            (ROLE, 0.0),
            (ROLE, SIDE - ROLE_SHORT),
            (RESULT, shift(false)),
            (RESULT, shift(true)),
            (ICON, shift(false)),
            (ICON, shift(true)),
            (NAME, shift(false)),
            (NAME, shift(true)),
        ])?;
        let mut attacks = [false; 2];
        for (idx, role_img) in meta[0..2].iter().enumerate() {
            let role = shape(role_img, blue, ROLE_SIZE);
            let [atk, def] = self.roles.each_ref().map(|known| likeness(&role, known));
            if atk.max(def) < LIKE || atk.min(def) >= LIKE {
                return None;
            }
            attacks[idx] = atk > def;
        }
        if attacks[0] == attacks[1] {
            return None;
        }
        let left_won = won(&meta[2])?;
        let right_won = won(&meta[3])?;
        if left_won == right_won {
            return None;
        }
        let mut plates: [Option<Plate>; 2] = [None, None];
        for side_idx in 0..2 {
            let icon = shape(&meta[4 + side_idx], blue, ICON_SIZE);
            let hidden = likeness(&icon, &self.anonymous);
            plates[side_idx] = if hidden >= LIKE {
                None
            } else if hidden <= UNLIKE {
                Some(plate(&meta[6 + side_idx], scale)?)
            } else {
                return None;
            };
        }

        // Batch all 12 face slots (left 0..6, right 0..6) in ONE GPU compute dispatch.
        let mut queries = Vec::with_capacity(12);
        for right in [false, true] {
            for slot in 0..6 {
                queries.push(FaceQuery {
                    middle: (FACE.0 + slot as f32 * FACE_STEP + shift(right), FACE.1),
                    side: FACE_SIDE,
                    rows: 0..FACE_SIZE,
                    squad: if slot < 4 {
                        Squad::Main
                    } else {
                        Squad::Support
                    },
                });
            }
        }
        let students = self.faces_gpu(gpu, &queries)?;
        if students.iter().any(Option::is_none) {
            return None;
        }

        // Read all 12 damage label columns in ONE GPU sync and decode sequentially on the
        // watch thread without per-frame OS thread spawning.
        let mut col_areas = Vec::with_capacity(12);
        for right in [false, true] {
            for slot in 0..6 {
                let middle = FACE.0 + slot as f32 * FACE_STEP;
                col_areas.push((
                    (middle - LABEL_HALF, LABELS.0, middle + LABEL_HALF, LABELS.1),
                    shift(right),
                ));
            }
        }
        let cols = gpu.crop_areas(&col_areas)?;
        let damages: Vec<Option<u32>> = cols
            .iter()
            .map(|col| {
                let cuts = digit_cuts_from_column(
                    col.as_raw(),
                    col.width() as usize * 3,
                    (0, 0, col.width(), col.height()),
                    scale,
                )?;
                self.damage_from_cuts(&cuts)
            })
            .collect();

        let [left_plate, right_plate] = plates;
        let plate_arr = [left_plate, right_plate];
        let mut sides = Vec::with_capacity(2);
        for (side_idx, side_plate) in plate_arr.into_iter().enumerate() {
            let mut team = [Fighter {
                student: 0,
                damage: 0,
            }; 6];
            for (slot, fighter) in team.iter_mut().enumerate() {
                let idx = side_idx * 6 + slot;
                *fighter = Fighter {
                    student: students[idx]?,
                    damage: damages[idx]?,
                };
            }
            sides.push(Side {
                attacks: attacks[side_idx],
                won: if side_idx == 0 { left_won } else { right_won },
                party: Party {
                    plate: side_plate,
                    team: in_order(team),
                },
            });
        }
        let [left, right]: [Side; 2] = sides.try_into().ok()?;
        let user_attacked = left.attacks;
        let (attacker, defender) = if left.attacks {
            (left, right)
        } else {
            (right, left)
        };
        Some(Battle {
            user_attacked,
            attacker_won: attacker.won,
            attacker: attacker.party,
            defender: defender.party,
        })
    }

    /// The damage on the label over a side's `slot`.
    fn damage(&self, frame: &RgbImage, right: bool, slot: usize) -> Option<u32> {
        let cells = digit_cuts(frame, right, slot)?;
        self.damage_from_cuts(&cells)
    }

    fn damage_from_cuts(&self, cells: &[Vec<GrayImage>]) -> Option<u32> {
        if cells.is_empty() {
            return None;
        }
        let mut damage = 0u32;
        for (at, cuts) in cells.iter().enumerate() {
            let primary = cuts.first()?;
            let (lo, hi) = primary
                .iter()
                .fold((u8::MAX, 0u8), |(lo, hi), &v| (lo.min(v), hi.max(v)));
            if hi.saturating_sub(lo) < DIGIT_MIN_CONTRAST {
                return None;
            }
            // Each reference at the best-correlated of the digit's sub-pixel cuts.
            let best_zncc = |known: &GrayImage| {
                cuts.iter()
                    .map(|cell| likeness(cell, known))
                    .fold(f32::NEG_INFINITY, f32::max)
            };
            let digit = clear_zncc(
                self.digits.iter().map(best_zncc),
                DIGIT_ZNCC_MIN,
                DIGIT_ZNCC_MARGIN,
            )? as u32;
            // A number does not start with 0.
            if at == 0 && digit == 0 && cells.len() > 1 {
                return None;
            }
            damage = damage.checked_mul(10)?.checked_add(digit)?;
        }
        Some(damage)
    }
}

/// A reading is taken once it has stayed the same this long: a record's bars grow as it
/// opens, and a record read in between must not be kept.
pub const STILL: Duration = Duration::from_secs(1);

/// Tells a reading once it has stood still (see `STILL`): the same from frame to frame, as
/// `same` has it.
pub struct Steady<T> {
    seen: Option<(T, Instant)>,
    told: bool,
    same: fn(&T, &T) -> bool,
}

impl<T> Steady<T> {
    pub fn new(same: fn(&T, &T) -> bool) -> Self {
        Self {
            seen: None,
            told: false,
            same,
        }
    }

    /// Whether the reading now seen has stood still and was told.
    pub fn told(&self) -> bool {
        self.told
    }

    /// What a frame read `now` showed; the reading, once, when it has stood still.
    pub fn see(&mut self, reading: Option<T>, now: Instant) -> Option<&T> {
        let since = match (&self.seen, &reading) {
            (Some((seen, since)), Some(reading)) if (self.same)(seen, reading) => *since,
            _ => {
                self.told = false;
                now
            }
        };
        self.seen = reading.map(|reading| (reading, since));
        let (reading, since) = self.seen.as_ref()?;
        let still = !self.told && now.duration_since(*since) >= STILL;
        self.told |= still;
        still.then_some(reading)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use image::{GrayImage, Luma};

    use super::{
        Anchor, Battle, Fighter, Party, Plate, STILL, Steady, clear_zncc, in_order, measured,
        measured_at, scale, spot, spot_at,
    };

    /// A name of one stroke, `shade` bright, `down` from the top.
    fn name(shade: u8, down: u32) -> Option<Plate> {
        let mut drawn = GrayImage::new(40, 32);
        for x in 4..36 {
            for y in down..down + 3 {
                drawn.put_pixel(x, y, Luma([shade]));
            }
        }
        Some(Plate(drawn))
    }

    fn battle(attacker: Option<Plate>, damage: u32) -> Battle {
        let team =
            [10005, 10037, 16010, 10124, 20016, 20053].map(|student| Fighter { student, damage });
        Battle {
            attacker: Party {
                plate: attacker,
                team,
            },
            defender: Party { plate: None, team },
            attacker_won: true,
            user_attacked: true,
        }
    }

    #[test]
    fn a_point_of_a_frame_is_found_on_the_measured_screen() {
        // A Full HD frame draws the game 0.81 as large about its middle.
        let (size, scale) = ((1920, 1080), 1920.0 / 2370.0);
        let (x, y) = measured(size, scale, (960.0, 540.0));
        assert!(
            (x - 1185.0).abs() < 0.01 && (y - 666.5).abs() < 0.01,
            "the middle"
        );
        let (x, y) = measured(size, scale, spot(size, scale, (1750.0, 480.0)));
        assert!(
            (x - 1750.0).abs() < 0.01 && (y - 480.0).abs() < 0.01,
            "and back"
        );
    }

    #[test]
    fn a_name_drawn_a_shade_apart_is_the_same_reading() {
        let read = battle(name(200, 10), 7);
        // The winner's side wavers: the same strokes, a shade apart (a record with such a
        // name never stood still, and was not kept: 2026-11-17).
        assert!(read.alike(&battle(name(201, 10), 7)), "a shade apart");
        assert!(!read.alike(&battle(name(200, 20), 7)), "another name");
        assert!(!read.alike(&battle(None, 7)), "nobody's name");
        assert!(!read.alike(&battle(name(200, 10), 8)), "another damage");
        let mut lost = battle(name(200, 10), 7);
        lost.attacker_won = false;
        assert!(!read.alike(&lost), "another winner");
    }

    #[test]
    fn a_reading_stands_still_by_its_own_measure() {
        let start = Instant::now();
        // The same in the tens.
        let mut steady = Steady::new(|a: &i32, b: &i32| a / 10 == b / 10);
        assert!(!steady.told(), "nothing seen");
        steady.see(Some(70), start);
        assert_eq!(steady.see(Some(71), start + STILL / 2), None, "not yet");
        assert!(!steady.told(), "not yet told");
        assert_eq!(steady.see(Some(72), start + STILL), Some(&72), "still");
        assert!(steady.told(), "told");
        assert_eq!(steady.see(Some(73), start + STILL * 2), None, "once");
        assert!(steady.told(), "and told while it stays");
        assert_eq!(steady.see(Some(80), start + STILL * 3), None, "another");
        assert!(!steady.told(), "the new one is not told yet");
    }

    #[test]
    fn a_reading_is_told_once_when_it_has_stood_still() {
        let start = Instant::now();
        let mut steady = Steady::new(i32::eq);
        assert_eq!(steady.see(Some(7), start), None, "just seen");
        assert_eq!(
            steady.see(Some(7), start + STILL / 2),
            None,
            "not yet still"
        );
        assert_eq!(steady.see(Some(7), start + STILL), Some(&7), "still");
        assert_eq!(steady.see(Some(7), start + STILL * 2), None, "told already");
    }

    #[test]
    fn reader_face_banks_stay_compact_without_duplicate_buffers() {
        let reader = super::Reader::new();
        assert!(
            reader.heap_bytes() < 512 * 1024,
            "Reader::heap_bytes() grew unexpectedly: {} bytes",
            reader.heap_bytes()
        );
    }

    #[test]
    fn a_reading_that_changes_starts_over() {
        let start = Instant::now();
        let mut steady = Steady::new(i32::eq);
        steady.see(Some(7), start);
        // The bars still grow: another number.
        assert_eq!(steady.see(Some(8), start + STILL), None, "changed");
        assert_eq!(
            steady.see(Some(8), start + STILL * 2),
            Some(&8),
            "still since the change"
        );
        // The record closed and opened again.
        let later = start + Duration::from_secs(60);
        assert_eq!(steady.see(None, later), None, "nothing to read");
        assert_eq!(steady.see(Some(8), later + STILL), None, "seen anew");
        assert_eq!(
            steady.see(Some(8), later + STILL * 2),
            Some(&8),
            "told anew"
        );
    }

    #[test]
    fn the_specials_are_kept_in_one_order() {
        let fighter = |student| Fighter {
            student,
            damage: student as u32,
        };
        let seen = [10005, 10037, 10002, 10124, 20053, 20016].map(fighter);
        let kept = [10005, 10037, 10002, 10124, 20016, 20053].map(fighter);
        assert_eq!(
            in_order(seen),
            kept,
            "the specials by id, each with its damage"
        );
        assert_eq!(in_order(kept), kept, "the strikers stay as they stand");
    }

    #[test]
    fn scale_accepts_1280_4x3_and_16x9_and_rejects_narrower_or_upright() {
        assert!(scale(1280, 960).is_some(), "PC 4:3 1280x960 is accepted");
        assert!(scale(1280, 720).is_some(), "16:9 1280x720 is accepted");
        assert!(scale(1440, 1080).is_some(), "4:3 1440x1080 is accepted");
        assert!(scale(1920, 1080).is_some(), "Full HD is accepted");
        assert_eq!(scale(1279, 960), None, "below 1280 wide is rejected");
        assert_eq!(scale(1024, 768), None, "1024x768 is rejected");
        assert_eq!(scale(960, 1280), None, "upright window is rejected");
    }

    #[test]
    fn anchor_projection_separates_top_middle_bottom_on_4x3_and_round_trips() {
        let size = (1280u32, 960u32);
        let sc = scale(size.0, size.1).expect("1280x960 valid");
        let pt = (400.0, 100.0);
        let top = spot_at(size, sc, pt, Anchor::Top);
        let mid = spot_at(size, sc, pt, Anchor::Middle);
        let bot = spot_at(size, sc, pt, Anchor::Bottom);
        assert!((top.0 - mid.0).abs() < 1e-4 && (mid.0 - bot.0).abs() < 1e-4);
        assert!(
            (mid.1 - top.1 - 120.0).abs() < 0.2,
            "4:3 middle sits ~120px below top"
        );
        assert!(
            (bot.1 - mid.1 - 120.0).abs() < 0.2,
            "4:3 bottom sits ~120px below middle"
        );
        for (anchor, px) in [
            (Anchor::Top, top),
            (Anchor::Middle, mid),
            (Anchor::Bottom, bot),
        ] {
            let back = measured_at(size, sc, px, anchor);
            assert!((back.0 - pt.0).abs() < 1e-3 && (back.1 - pt.1).abs() < 1e-3);
        }
        // On 16:9, Top/Middle/Bottom agree within 0.2 px.
        let hd = (1920u32, 1080u32);
        let hsc = scale(hd.0, hd.1).expect("1920x1080 valid");
        let t16 = spot_at(hd, hsc, pt, Anchor::Top);
        let m16 = spot_at(hd, hsc, pt, Anchor::Middle);
        let b16 = spot_at(hd, hsc, pt, Anchor::Bottom);
        assert!((t16.1 - m16.1).abs() < 0.2 && (b16.1 - m16.1).abs() < 0.2);
    }

    #[test]
    fn plate_same_tolerates_vertical_shift_and_thin_low_res_strokes_without_false_positives() {
        // Construct a synthetic multi-stroke name plate (width 64, height 32) with one thin
        // stroke whose ink attenuates at 1280px downscaling.
        let make_plate = |dy: i32, thin_ink: u8, extra_stroke: bool| -> Plate {
            let mut img = GrayImage::new(64, 32);
            let put = |img: &mut GrayImage, x: u32, y: i32, v: u8| {
                if (0..32).contains(&y) {
                    img.put_pixel(x, y as u32, Luma([v]));
                }
            };
            // Three thick strokes.
            for base_x in [6u32, 24, 46] {
                for y in 7..25 {
                    for dx in 0..3 {
                        put(&mut img, base_x + dx, y + dy, 240);
                    }
                }
            }
            // Horizontal bar (thin stroke).
            for x in 10..22 {
                put(&mut img, x, 15 + dy, thin_ink);
                put(&mut img, x, 16 + dy, thin_ink);
            }
            // Optional differing stroke in another character position.
            if extra_stroke {
                for y in 9..23 {
                    for dx in 0..3 {
                        put(&mut img, 34 + dx, y + dy, 240);
                    }
                }
            }
            Plate(img)
        };

        let native = make_plate(0, 220, false);
        assert!(
            native.same(&make_plate(-2, 220, false)),
            "-2px vertical shift matches"
        );
        assert!(
            native.same(&make_plate(2, 220, false)),
            "+2px vertical shift matches"
        );
        assert!(
            !native.same(&make_plate(-4, 220, false)),
            "excessive vertical shift does not match"
        );
        assert!(
            native.same(&make_plate(-1, 36, false)),
            "1280px thinned stroke with -1px Y shift matches"
        );
        assert!(
            !native.same(&make_plate(0, 0, false)),
            "completely missing stroke must not match"
        );
        assert!(
            !native.same(&make_plate(0, 220, true)),
            "different character stroke must not match"
        );

        // Short-name false-positive guard: two different glyphs whose anti-aliased fringes
        // overlap in a 3x3 neighborhood must still be rejected by ZNCC.
        let mut a = GrayImage::new(24, 32);
        let mut b = GrayImage::new(24, 32);
        for y in 8..24 {
            for x in 6..18 {
                a.put_pixel(x, y, Luma([40]));
                b.put_pixel(x, y, Luma([40]));
            }
        }
        // Put strong ink on opposite halves (different shapes, low ZNCC, fringes >= 28 everywhere).
        for y in 8..24 {
            a.put_pixel(8, y, Luma([240]));
            a.put_pixel(9, y, Luma([240]));
            b.put_pixel(15, y, Luma([240]));
            b.put_pixel(16, y, Luma([240]));
        }
        assert!(
            !Plate(a).same(&Plate(b)),
            "distinct shapes with low ZNCC must be rejected even when fringes touch"
        );
    }

    #[test]
    fn plate_extraction_preserves_thin_edges_and_rejects_faded_lines() {
        use image::{Rgb, RgbImage};

        let make_line = |bg: u8, text: u8, edge_val: u8| -> RgbImage {
            let mut img = RgbImage::from_pixel(230, 28, Rgb([bg, bg, bg]));
            // "Lv.90" block at x = 8..42.
            for y in 6..22 {
                for x in 8..42 {
                    img.put_pixel(x, y, Rgb([text, text, text]));
                }
            }
            // Gap x = 42..56 (> 13 * 0.54 = 7px).
            // Name body x = 58..110, plus thin edge columns at x = 56..58 and 110..112.
            for y in 6..22 {
                for x in 58..110 {
                    img.put_pixel(x, y, Rgb([text, text, text]));
                }
                for x in [56, 57, 110, 111] {
                    img.put_pixel(x, y, Rgb([edge_val, edge_val, edge_val]));
                }
            }
            img
        };

        let scale_1280 = 1280.0 / 2370.0;
        // Lit background (250), dark ink (40 -> ink=255), thin edge (145 -> ink=90).
        let sharp = super::plate(&make_line(250, 40, 40), scale_1280).expect("sharp plate");
        let thin_edge =
            super::plate(&make_line(250, 40, 145), scale_1280).expect("thin edge plate");
        assert_eq!(
            sharp.0.width(),
            thin_edge.0.width(),
            "thin edge columns (>= 64 ink) stay included in crop width"
        );
        // White/translucent faded frame (text RGB=120 -> ink=140 < 180) must be rejected.
        assert_eq!(
            super::plate(&make_line(250, 120, 145), scale_1280),
            None,
            "faded pale text rejected"
        );
        // Dimmed background (bg RGB=155 -> ink=70 >= 32) must be rejected.
        assert_eq!(
            super::plate(&make_line(155, 40, 40), scale_1280),
            None,
            "dimmed background rejected"
        );
    }

    #[test]
    fn clear_zncc_requires_threshold_and_runner_up_margin() {
        assert_eq!(
            clear_zncc([0.42, 0.94, 0.61].into_iter(), 0.85, 0.08),
            Some(1)
        );
        assert_eq!(
            clear_zncc([0.42, 0.84, 0.61].into_iter(), 0.85, 0.08),
            None,
            "below min_score"
        );
        assert_eq!(
            clear_zncc([0.89, 0.94, 0.61].into_iter(), 0.85, 0.08),
            None,
            "runner-up margin too small"
        );
        assert_eq!(
            clear_zncc([0.95, f32::NAN].into_iter(), 0.85, 0.08),
            None,
            "any non-finite candidate rejects instead of bypassing margin check"
        );
        assert_eq!(
            clear_zncc([-1.0, f32::NAN].into_iter(), 0.85, 0.08),
            None,
            "flat or NaN scores rejected"
        );
        assert_eq!(clear_zncc(std::iter::empty(), 0.85, 0.08), None);
    }
}
