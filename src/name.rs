//! Telling which student a name the game writes is, without reading its letters one by
//! one: the text is cut where each student's name would part its letters, and each cut
//! compared with that name's letter there. The way is Aoi's (`glyph::word` and
//! `glyph::bank`, copied on 2026-12-02), which tells its student plates' names so; here the
//! names are those under the team of the attack screen (`standby`), whose strikers the game
//! draws as figures, with no icon to tell them by. Unlike Aoi's, a letter is cut out by the
//! parts of its ink (see `Line`), and a name may stand in two lines.
//!
//! A name's letters are drawn from the glyphs of `data/names/glyphs.*` (Noto Sans JP
//! Regular, the font nearest the game's among the free ones Aoi tried; `make_refs` draws
//! them), so a student new to the snapshot needs no new reference unless the name has a
//! new letter. The game's font is not Noto's: where the game's own letters are at hand
//! (`data/names/letters.*`), a cut is compared with those too. They are the letters Aoi
//! cut from the game's name plates, copied once from its glyph bank (83 letters, every one
//! of the snapshot's names but the kanji of four students from other games), and those
//! `make_refs` cuts from the attack screen's fixture.

use std::{
    collections::{BTreeMap, HashMap},
    sync::LazyLock,
};

use image::{GrayImage, Rgb, RgbImage};
use serde::Deserialize;

use crate::{Squad, Student};

/// A tile's side in pixels.
pub const TILE: usize = 16;
/// A letter brought to one size: how much of each pixel is ink, 0 to 255, row by row.
pub type Tile = [u8; TILE * TILE];

/// How much wider or narrower than a word a text may be and still be it.
const ASPECT: (f32, f32) = (0.75, 1.33);
/// How much a text's width off the word's counts, against its letters' distance
/// (Aoi's, measured there on 2026-10-14 over the students' names).
const WIDE: f32 = 20.0;
/// The farthest a letter of a text may lie from the name's own letter there: Aoi's
/// (measured there over its name plates from 1500 to 2222 wide: a right name's farthest
/// letter within 17.1, the nearest other name's 18.7 or farther). The nearest name is
/// taken, so this keeps a student the snapshot lacks from being taken for one of a name
/// alike. Measured here on 2026-12-02 over five attack screens (19 strikers' names of two
/// to ten letters, in one line and two, and the two specials') drawn at nine widths from
/// 1500 to 2354:
/// - with Aoi's letters alone (four of the screens), all read at 2354 (12.3 at most); in
///   smaller windows the names of kana lay 15.0 at most from their own, those with kanji
///   or a sign up to 40.0 (not read);
/// - with the letters of three of the screens added (`make_refs`), every name read at
///   every width: on those screens 14.2 at most (3.3 on the mean of a name's letters), on
///   the two that gave no letters 14.7 (8.7), and the nearest other name 36.8 at least;
/// - on 138 frames of the game (teams changed, strikers dragged, dialogs over the screen)
///   no name was read as another's;
/// - every name of the snapshot written by the glyphs, with the name itself left out: the
///   nearest other name's farthest letter lay 18.1 off at least (ハルカ for ハルナ).
const WORST: f32 = 18.0;
/// A name of more letters than this may be written in two lines, and no line is longer
/// than `LINE`. Seen on the attack screen on 2026-12-02: names of up to seven letters in
/// one line (seven in smaller letters), names of eight in lines of six and two, names of
/// nine in smaller letters in lines of seven and two. The letters' size is not one, and
/// where a name of ten or eleven breaks was not seen, so every break that leaves neither
/// line too long is compared; a text is told by its letters' shapes, whatever their size.
const UNBROKEN: usize = 6;
const LINE: usize = 7;

/// The runs of `on` places, each its first and last: the rows a text's lines span.
pub fn runs(on: impl IntoIterator<Item = bool>) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut open = false;
    for (at, on) in on.into_iter().enumerate() {
        match (on, open) {
            (true, false) => runs.push((at, at)),
            (true, true) => runs.last_mut().expect("a run is open").1 = at,
            _ => {}
        }
        open = on;
    }
    runs
}

/// Which pixels of a text's area are ink, row by row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ink {
    pub width: u32,
    pub height: u32,
    pub on: Vec<bool>,
}

impl Ink {
    fn at(&self, x: u32, y: u32) -> bool {
        self.on[(y * self.width + x) as usize]
    }

    /// The parts of a binary ink mask (8-connected), removing parts touching edges and
    /// specks smaller than `least` pixels.
    pub fn parts_from_raw(width: u32, height: u32, raw: &[bool], least: usize) -> Self {
        let (w, h) = (width as usize, height as usize);
        let mut seen = vec![false; raw.len()];
        let mut on = vec![false; raw.len()];
        let mut part = Vec::new();
        let mut stack = Vec::new();
        for start in 0..raw.len() {
            if !raw[start] || seen[start] {
                continue;
            }
            seen[start] = true;
            part.clear();
            stack.clear();
            stack.push(start);
            let mut edge = false;
            while let Some(i) = stack.pop() {
                part.push(i);
                let x = i % w;
                let y = i / w;
                if x == 0 || y == 0 || x + 1 == w || y + 1 == h {
                    edge = true;
                }
                let y0 = y.saturating_sub(1);
                let y1 = (y + 1).min(h - 1);
                let x0 = x.saturating_sub(1);
                let x1 = (x + 1).min(w - 1);
                for ny in y0..=y1 {
                    let row = ny * w;
                    for nx in x0..=x1 {
                        let j = row + nx;
                        if raw[j] && !seen[j] {
                            seen[j] = true;
                            stack.push(j);
                        }
                    }
                }
            }
            if !edge && part.len() >= least {
                for &i in &part {
                    on[i] = true;
                }
            }
        }
        Self { width, height, on }
    }

    /// The parts of `ink` in `area` (8-connected), but those touching its edges (what
    /// lies around the text) and those of fewer than `least` pixels (specks).
    pub fn parts(area: &RgbImage, ink: fn(&Rgb<u8>) -> bool, least: usize) -> Self {
        let (width, height) = area.dimensions();
        let raw: Vec<bool> = area.pixels().map(ink).collect();
        Self::parts_from_raw(width, height, &raw, least)
    }

    /// The text's lines from the top: the runs of rows that hold ink, each as wide as the
    /// area.
    pub fn lines(&self) -> Vec<Ink> {
        let inked = |y: u32| (0..self.width).any(|x| self.at(x, y));
        runs((0..self.height).map(inked))
            .into_iter()
            .map(|(top, bottom)| {
                let rows = top * self.width as usize..(bottom + 1) * self.width as usize;
                Ink {
                    width: self.width,
                    height: (bottom - top + 1) as u32,
                    on: self.on[rows].to_vec(),
                }
            })
            .collect()
    }

    /// The box the ink fills: left, right, top and bottom, the ends past it.
    pub fn bounds(&self) -> Option<(u32, u32, u32, u32)> {
        let inked = (0..self.width * self.height).filter(|&i| self.on[i as usize]);
        let (mut left, mut right, mut top, mut bottom) = (u32::MAX, 0, u32::MAX, 0);
        for i in inked {
            let (x, y) = (i % self.width, i / self.width);
            (left, right) = (left.min(x), right.max(x + 1));
            (top, bottom) = (top.min(y), bottom.max(y + 1));
        }
        (left < right).then_some((left, right, top, bottom))
    }
}

/// A line of a text with its parts (8-connected) told apart: a letter is cut out as the
/// parts that are its own, not as the columns it is given. The game's font sets a letter
/// a little wider or narrower than the glyphs do, and a stroke that reaches a pixel into
/// the next letter's columns ("ル" before a bracket, 2026-12-02) spoiled that letter cut by
/// columns.
struct Line<'a> {
    ink: &'a Ink,
    /// Inked pixels `(x, y)` belonging to each connected part.
    part_pixels: Vec<Vec<(u16, u16)>>,
    /// Each part's middle column (the mean of its pixels'), and the columns it spans.
    middles: Vec<f32>,
    spans: Vec<(u32, u32)>,
    /// The box the ink fills (see `Ink::bounds`).
    bounds: (u32, u32, u32, u32),
}

impl<'a> Line<'a> {
    /// `None` for a line without ink.
    fn of(ink: &'a Ink) -> Option<Self> {
        let bounds = ink.bounds()?;
        let (w, h) = (ink.width as usize, ink.height as usize);
        let mut seen = vec![false; ink.on.len()];
        let (mut middles, mut spans, mut part_pixels) = (Vec::new(), Vec::new(), Vec::new());
        let mut stack = Vec::new();
        for start in 0..ink.on.len() {
            if !ink.on[start] || seen[start] {
                continue;
            }
            if u16::try_from(middles.len() + 1).is_err() {
                return None;
            }
            seen[start] = true;
            stack.clear();
            stack.push(start);
            let (mut count, mut sum) = (0u32, 0u64);
            let (mut left, mut right) = (u32::MAX, 0);
            let mut pixels = Vec::new();
            while let Some(i) = stack.pop() {
                let x = i % w;
                let y = i / w;
                count += 1;
                sum += x as u64;
                (left, right) = (left.min(x as u32), right.max(x as u32 + 1));
                pixels.push((x as u16, y as u16));
                let y0 = y.saturating_sub(1);
                let y1 = (y + 1).min(h - 1);
                let x0 = x.saturating_sub(1);
                let x1 = (x + 1).min(w - 1);
                for ny in y0..=y1 {
                    let row = ny * w;
                    for nx in x0..=x1 {
                        let j = row + nx;
                        if ink.on[j] && !seen[j] {
                            seen[j] = true;
                            stack.push(j);
                        }
                    }
                }
            }
            middles.push(sum as f32 / count as f32 + 0.5);
            spans.push((left, right));
            part_pixels.push(pixels);
        }
        Some(Self {
            ink,
            part_pixels,
            middles,
            spans,
            bounds,
        })
    }

    /// The parts `mine` across the line's rows, narrowed to the columns they span, scaled
    /// to a tile: all clear where none is.
    fn tile(&self, mine: impl Fn(usize) -> bool) -> Tile {
        let mut tile = [0u8; TILE * TILE];
        let (mut x0_u, mut x1_u) = (u32::MAX, 0u32);
        for (part, &(left, right)) in self.spans.iter().enumerate() {
            if mine(part) {
                x0_u = x0_u.min(left);
                x1_u = x1_u.max(right);
            }
        }
        if x0_u >= x1_u {
            return tile;
        }
        let (width, height) = (self.ink.width, self.ink.height);
        let (y0_u, y1_u) = (self.bounds.2, self.bounds.3);
        let (x0, x1) = (x0_u as f32, x1_u as f32);
        let (y0, y1) = (y0_u as f32, y1_u as f32);
        let (sx, sy) = ((x1 - x0) / TILE as f32, (y1 - y0) / TILE as f32);

        let mut col_lo = [0u32; TILE];
        let mut col_hi = [0u32; TILE];
        let mut row_lo = [0u32; TILE];
        let mut row_hi = [0u32; TILE];
        let mut x_bins = vec![0u16; (x1_u - x0_u) as usize];
        let mut y_bins = vec![0u16; (y1_u - y0_u) as usize];

        for c in 0..TILE {
            let ax = x0 + c as f32 * sx;
            let bx = x0 + (c + 1) as f32 * sx;
            let lo = ax.floor().max(0.0) as u32;
            let hi = (bx.ceil().max(0.0) as u32).min(width);
            col_lo[c] = lo;
            col_hi[c] = hi;
            let bit = 1u16 << c;
            let fill_lo = lo.max(x0_u);
            let fill_hi = hi.min(x1_u);
            for x in fill_lo..fill_hi {
                x_bins[(x - x0_u) as usize] |= bit;
            }
        }
        for r in 0..TILE {
            let ay = y0 + r as f32 * sy;
            let by = y0 + (r + 1) as f32 * sy;
            let lo = ay.floor().max(0.0) as u32;
            let hi = (by.ceil().max(0.0) as u32).min(height);
            row_lo[r] = lo;
            row_hi[r] = hi;
            let bit = 1u16 << r;
            let fill_lo = lo.max(y0_u);
            let fill_hi = hi.min(y1_u);
            for y in fill_lo..fill_hi {
                y_bins[(y - y0_u) as usize] |= bit;
            }
        }

        let mut inked = [0u32; TILE * TILE];
        for (part, pixels) in self.part_pixels.iter().enumerate() {
            if !mine(part) {
                continue;
            }
            for &(px, py) in pixels {
                let mut ym = y_bins[(u32::from(py) - y0_u) as usize];
                let xm0 = x_bins[(u32::from(px) - x0_u) as usize];
                while ym != 0 {
                    let r = ym.trailing_zeros() as usize;
                    ym &= ym - 1;
                    let base = r * TILE;
                    let mut xm = xm0;
                    while xm != 0 {
                        let c = xm.trailing_zeros() as usize;
                        xm &= xm - 1;
                        inked[base + c] += 1;
                    }
                }
            }
        }

        for r in 0..TILE {
            let row_cnt = row_hi[r].saturating_sub(row_lo[r]);
            let base = r * TILE;
            for c in 0..TILE {
                let seen = row_cnt * col_hi[c].saturating_sub(col_lo[c]);
                tile[base + c] = (inked[base + c] * 255)
                    .checked_div(seen)
                    .map_or(0, |v| v as u8);
            }
        }
        tile
    }

    /// The line's letters as `bounds` part them (each 0 to 255 of the ink's width, the
    /// ends included), each a tile: a part is of the letter whose columns its middle lies
    /// in.
    fn letters(&self, bounds: &[u8]) -> Vec<Tile> {
        let mut cache = HashMap::new();
        self.letters_cached(bounds, &mut cache)
    }

    /// Cached variant of `letters`, reusing tiles across candidate words that group the
    /// same connected parts into a letter.
    fn letters_cached(&self, bounds: &[u8], cache: &mut HashMap<u128, Tile>) -> Vec<Tile> {
        let (left, right, _, _) = self.bounds;
        let width = (right - left) as f32;
        let n_letters = bounds.len().saturating_sub(1);
        let last = n_letters.saturating_sub(1);
        let mut of = vec![0usize; self.middles.len()];
        for (part, &middle) in self.middles.iter().enumerate() {
            let mut letter = last;
            for (i, &bound) in bounds[1..].iter().enumerate() {
                let end = left as f32 + f32::from(bound) / 255.0 * width;
                if middle < end {
                    letter = i;
                    break;
                }
            }
            of[part] = letter;
        }
        if self.middles.len() <= 128 {
            let mut masks = vec![0u128; n_letters];
            for (part, &letter) in of.iter().enumerate() {
                masks[letter] |= 1u128 << part;
            }
            masks
                .into_iter()
                .map(|mask| {
                    if mask == 0 {
                        return [0u8; TILE * TILE];
                    }
                    *cache
                        .entry(mask)
                        .or_insert_with(|| self.tile(|part| (mask & (1u128 << part)) != 0))
                })
                .collect()
        } else {
            (0..n_letters)
                .map(|letter| self.tile(|part| of[part] == letter))
                .collect()
        }
    }
}

/// How far apart two tiles are: the squared differences of their pixels (ink counted 0 to
/// 1), the second moved up to a pixel either way to meet the first.
pub fn distance(a: &Tile, b: &Tile) -> f32 {
    let mut row_sq = [0u32; TILE];
    for (y, sq) in row_sq.iter_mut().enumerate() {
        let row = &a[y * TILE..(y + 1) * TILE];
        let mut s = 0u32;
        for &v in row {
            let v = u32::from(v);
            s += v * v;
        }
        *sq = s;
    }

    // Try (0, 0) first to establish a tight early-out threshold immediately.
    const SHIFTS: [(i32, i32); 9] = [
        (0, 0),
        (-1, 0),
        (1, 0),
        (0, -1),
        (0, 1),
        (-1, -1),
        (1, -1),
        (-1, 1),
        (1, 1),
    ];

    let mut nearest = u32::MAX;
    for (dx, dy) in SHIFTS {
        let mut sum = 0u32;
        for y in 0..TILE {
            let by = y as i32 + dy;
            if !(0..TILE as i32).contains(&by) {
                sum += row_sq[y];
            } else {
                let a_row = &a[y * TILE..(y + 1) * TILE];
                let b_row = &b[by as usize * TILE..(by as usize + 1) * TILE];
                let mut row_sum = 0u32;
                match dx {
                    0 => {
                        for i in 0..TILE {
                            let d = u32::from(a_row[i].abs_diff(b_row[i]));
                            row_sum += d * d;
                        }
                    }
                    -1 => {
                        let v0 = u32::from(a_row[0]);
                        row_sum += v0 * v0;
                        for i in 1..TILE {
                            let d = u32::from(a_row[i].abs_diff(b_row[i - 1]));
                            row_sum += d * d;
                        }
                    }
                    _ => {
                        for i in 0..(TILE - 1) {
                            let d = u32::from(a_row[i].abs_diff(b_row[i + 1]));
                            row_sum += d * d;
                        }
                        let v15 = u32::from(a_row[TILE - 1]);
                        row_sum += v15 * v15;
                    }
                }
                sum += row_sum;
            }
            if sum >= nearest {
                break;
            }
        }
        nearest = nearest.min(sum);
    }
    nearest as f32 / (255.0 * 255.0)
}

/// A line of a name as the glyphs draw it: its letters, its width over its height, where
/// its letters part (each 0 to 255 of its width, the ends included) and indices into
/// `Names::tile_pool` for each letter's rendered tile.
#[derive(Debug, Clone, PartialEq)]
struct Word {
    letters: Box<[char]>,
    aspect: f32,
    bounds: Box<[u8]>,
    tiles: Box<[u16]>,
}

/// The game's own letters, which stand beside the glyphs' where there are some.
type Letters = HashMap<char, Box<[Tile]>>;

/// How a `line` compares with `word`: the sum of its letters' distances, how far its width
/// over its height lies from the word's (see `WIDE`), and the farthest letter. `None`
/// where the widths differ too much for the same word, or the sum with the width's part
/// for each letter comes past `limit`.
#[cfg(test)]
fn compare(
    line: &Line,
    word: &Word,
    tile_pool: &[Tile],
    letters: &Letters,
    limit: f32,
) -> Option<(f32, f32, f32)> {
    let mut cache = HashMap::new();
    compare_cached(line, word, tile_pool, letters, limit, &mut cache)
}

fn compare_cached(
    line: &Line,
    word: &Word,
    tile_pool: &[Tile],
    letters: &Letters,
    limit: f32,
    cache: &mut HashMap<u128, Tile>,
) -> Option<(f32, f32, f32)> {
    let (left, right, top, bottom) = line.bounds;
    let ratio = ((right - left) as f32 / (bottom - top) as f32) / word.aspect;
    if !(ASPECT.0..ASPECT.1).contains(&ratio) {
        return None;
    }
    let wide = WIDE * ratio.ln().abs();
    let count = word.tiles.len() as f32;
    if wide * count > limit {
        return None;
    }
    let (mut sum, mut worst) = (0.0, 0.0f32);
    let cut = line.letters_cached(&word.bounds, cache);
    for ((tile, &tile_id), letter) in cut.iter().zip(&word.tiles).zip(&word.letters) {
        let drawn = &tile_pool[usize::from(tile_id)];
        let own = letters.get(letter).map_or(&[][..], Box::as_ref);
        let near = own
            .iter()
            .chain([drawn])
            .map(|known| distance(tile, known))
            .fold(f32::INFINITY, f32::min);
        sum += near;
        worst = worst.max(near);
        if sum + wide * count > limit {
            return None;
        }
    }
    Some((sum, wide, worst))
}

/// A glyph's picture in `data/names/glyphs.png`: `CELL` wide and tall, the pen `PEN` from
/// its left, as `make_refs` draws it.
pub const CELL: (u32, u32) = (64, 96);
pub const PEN: u32 = 8;
/// Glyphs side by side in the picture.
pub const GLYPHS_ROW: u32 = 16;
/// Tiles side by side in `data/names/letters.png`.
pub const TILES_ROW: u32 = 32;

/// What `data/names/glyphs.json` tells of the glyphs' picture: the letters in the
/// picture's order, and how far the pen moves after each.
#[derive(Deserialize)]
struct GlyphIndex {
    letters: String,
    advance: Vec<f32>,
}

/// What `data/names/letters.json` tells of the game's letters' picture: the letters, and
/// how many tiles each has, in the picture's order.
#[derive(Deserialize)]
struct LetterIndex {
    letters: String,
    counts: Vec<usize>,
}

/// Deduplicates rendered `Tile`s during `Names::of` construction.
#[derive(Default)]
struct TileInterner {
    pool: Vec<Tile>,
    index: HashMap<Tile, u16>,
}

impl TileInterner {
    fn intern(&mut self, tile: Tile) -> u16 {
        if let Some(&id) = self.index.get(&tile) {
            return id;
        }
        let id = u16::try_from(self.pool.len()).expect("unique glyph tiles fit in u16");
        self.pool.push(tile);
        self.index.insert(tile, id);
        id
    }
}

/// Bit-packed `64 x 96` glyph cell (one `u64` per row, 768 bytes instead of 6144).
type GlyphBits = [u64; CELL.1 as usize];

/// The glyphs a name is drawn with: each letter's ink in its cell, and how far the pen
/// moves after it.
struct Glyphs(HashMap<char, (GlyphBits, f32)>);

impl Glyphs {
    /// The glyphs of `data/names/glyphs.*`.
    fn kept() -> Self {
        let index: GlyphIndex =
            serde_json::from_str(include_str!("../data/names/glyphs.json")).expect("the glyphs");
        let picture = image::load_from_memory(include_bytes!("../data/names/glyphs.png"))
            .expect("the glyphs' picture")
            .to_luma8();
        Self::of(&picture, &index)
    }

    fn of(picture: &GrayImage, index: &GlyphIndex) -> Self {
        let cell = |at: u32| -> GlyphBits {
            let (left, top) = (at % GLYPHS_ROW * CELL.0, at / GLYPHS_ROW * CELL.1);
            let mut rows = [0u64; CELL.1 as usize];
            for (y, row) in rows.iter_mut().enumerate() {
                let mut bits = 0u64;
                for x in 0..CELL.0 {
                    if picture.get_pixel(left + x, top + y as u32).0[0] >= 128 {
                        bits |= 1u64 << x;
                    }
                }
                *row = bits;
            }
            rows
        };
        let glyphs = index.letters.chars().zip(&index.advance).enumerate();
        Self(
            glyphs
                .map(|(at, (letter, advance))| (letter, (cell(at as u32), *advance)))
                .collect(),
        )
    }

    /// `text` drawn in a line: its ink, and where each letter starts and the last ends
    /// (pixels from the left). `None` for a text with a letter that has no glyph.
    fn draw(&self, text: &[char]) -> Option<(Ink, Vec<f32>)> {
        let glyphs: Option<Vec<&(GlyphBits, f32)>> =
            text.iter().map(|letter| self.0.get(letter)).collect();
        let glyphs = glyphs?;
        let advance: f32 = glyphs.iter().map(|glyph| glyph.1).sum();
        let (width, height) = (advance.ceil() as u32 + 2 * CELL.0, CELL.1);
        let mut on = vec![false; (width * height) as usize];
        let mut pen = CELL.0 as f32;
        let mut pens = vec![pen];
        for (rows, advance) in glyphs {
            let left = pen.round() as u32 - PEN;
            for (y, &bits) in rows.iter().enumerate() {
                let mut b = bits;
                let row_off = y * width as usize + left as usize;
                while b != 0 {
                    let x = b.trailing_zeros() as usize;
                    b &= b - 1;
                    on[row_off + x] = true;
                }
            }
            pen += advance;
            pens.push(pen);
        }
        Some((Ink { width, height, on }, pens))
    }

    /// `text` as a word to compare a line with, interning tiles into `interner`.
    fn word(&self, text: &[char], interner: &mut TileInterner) -> Option<Word> {
        let (ink, pens) = self.draw(text)?;
        let line = Line::of(&ink)?;
        let (left, right, top, bottom) = line.bounds;
        let width = (right - left) as f32;
        let bounds: Box<[u8]> = pens
            .iter()
            .map(|&pen| (((pen - left as f32) / width).clamp(0.0, 1.0) * 255.0).round() as u8)
            .collect();
        let tiles: Box<[u16]> = line
            .letters(&bounds)
            .into_iter()
            .map(|tile| interner.intern(tile))
            .collect();
        Some(Word {
            letters: text.into(),
            aspect: width / (bottom - top) as f32,
            tiles,
            bounds,
        })
    }
}

/// The game's own letters, as `data/names/letters.*` keeps them.
pub fn game_letters() -> BTreeMap<char, Vec<Tile>> {
    let index: LetterIndex =
        serde_json::from_str(include_str!("../data/names/letters.json")).expect("the letters");
    let tiles = image::load_from_memory(include_bytes!("../data/names/letters.png"))
        .expect("the letters' picture")
        .to_luma8();
    let tile = |at: u32| -> Tile {
        let (left, top) = (at % TILES_ROW * TILE as u32, at / TILES_ROW * TILE as u32);
        std::array::from_fn(|i| {
            tiles
                .get_pixel(left + (i % TILE) as u32, top + (i / TILE) as u32)
                .0[0]
        })
    };
    let mut letters = BTreeMap::new();
    let mut at = 0;
    for (letter, count) in index.letters.chars().zip(&index.counts) {
        letters.insert(letter, (at..at + *count as u32).map(tile).collect());
        at += *count as u32;
    }
    letters
}

/// After how many of its letters a name of `letters` may be broken in two lines (see
/// `UNBROKEN`).
fn breaks(letters: usize) -> impl Iterator<Item = usize> {
    (1..letters).filter(move |&at| letters > UNBROKEN && at.max(letters - at) <= LINE)
}

/// A student's name as the game may write it.
struct Name {
    /// The student so named: of two students of one name (a student's other form), the
    /// lower id.
    student: i64,
    squad: Squad,
    whole: Word,
    /// The name broken in two lines (see `UNBROKEN`).
    broken: Box<[[Word; 2]]>,
}

/// The students' names, to tell a name the game writes by.
pub struct Names {
    names: Box<[Name]>,
    tile_pool: Box<[Tile]>,
    letters: Letters,
    /// Each student's id, to the one its name is told as.
    told_as: HashMap<i64, i64>,
}

/// A letter of a text as a name parts it: the letter of the name, its tile in the text, and
/// how far that lies from the name's own letter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cut {
    pub letter: char,
    pub tile: Tile,
    pub apart: f32,
}

/// How a text compares with the name nearest to it: the mean distance of its letters with
/// the width's part, and the farthest letter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Near {
    pub student: i64,
    pub mean: f32,
    pub worst: f32,
}

impl Names {
    /// The names of `students`, drawn with the glyphs of `data/names`.
    pub fn of(students: &[Student]) -> Self {
        let glyphs = Glyphs::kept();
        let mut letters: Letters = game_letters()
            .into_iter()
            .map(|(ch, tiles)| (ch, tiles.into_boxed_slice()))
            .collect();
        letters.shrink_to_fit();

        let mut interner = TileInterner::default();
        let mut names: Vec<Name> = Vec::with_capacity(students.len());
        let mut told_as = HashMap::with_capacity(students.len());
        let mut by_name: HashMap<&str, i64> = HashMap::with_capacity(students.len());
        let mut students: Vec<&Student> = students.iter().collect();
        students.sort_by_key(|student| student.id);
        for student in students {
            if let Some(&first) = by_name.get(student.name.as_str()) {
                told_as.insert(student.id, first);
                continue;
            }
            by_name.insert(&student.name, student.id);
            told_as.insert(student.id, student.id);
            let text: Vec<char> = student.name.chars().collect();
            // A name with a letter that has no glyph is not told: `make_refs` draws the
            // glyphs of every letter of the snapshot's names, and a test tells one missing.
            let Some(whole) = glyphs.word(&text, &mut interner) else {
                continue;
            };
            let broken: Box<[[Word; 2]]> = breaks(text.len())
                .filter_map(|at| {
                    Some([
                        glyphs.word(&text[..at], &mut interner)?,
                        glyphs.word(&text[at..], &mut interner)?,
                    ])
                })
                .collect();
            names.push(Name {
                student: student.id,
                squad: student.squad,
                whole,
                broken,
            });
        }
        told_as.shrink_to_fit();
        Self {
            names: names.into_boxed_slice(),
            tile_pool: interner.pool.into_boxed_slice(),
            letters,
            told_as,
        }
    }

    /// The student a student's name is told as: of two of one name, the lower id.
    pub fn told_as(&self, student: i64) -> i64 {
        self.told_as.get(&student).copied().unwrap_or(student)
    }

    /// The name of `squad` nearest to a text of one or two `lines`, however far; the
    /// name of `except` left out (to measure how near another name comes).
    pub fn nearest(&self, lines: &[Ink], squad: Squad, except: Option<i64>) -> Option<Near> {
        let lines: Option<Vec<Line>> = lines.iter().map(Line::of).collect();
        let lines = lines?;
        let mut caches: Vec<HashMap<u128, Tile>> =
            (0..lines.len()).map(|_| HashMap::new()).collect();
        let mut best: Option<Near> = None;
        let known = |name: &&Name| name.squad == squad && Some(name.student) != except;
        for name in self.names.iter().filter(known) {
            let count = name.whole.tiles.len() as f32;
            let ways: Vec<&[Word]> = match lines.len() {
                1 => vec![std::slice::from_ref(&name.whole)],
                2 => name.broken.iter().map(<[Word; 2]>::as_slice).collect(),
                _ => return None,
            };
            for way in ways {
                // The sum over both lines may come up to the best's.
                let mut limit = best.map_or(f32::INFINITY, |best| best.mean * count);
                let (mut sum, mut worst) = (0.0, 0.0f32);
                let compared = lines.iter().zip(way).enumerate().all(|(i, (line, word))| {
                    let Some((letters, wide, far)) = compare_cached(
                        line,
                        word,
                        &self.tile_pool,
                        &self.letters,
                        limit,
                        &mut caches[i],
                    ) else {
                        return false;
                    };
                    let part = letters + wide * word.tiles.len() as f32;
                    (sum, worst, limit) = (sum + part, worst.max(far), limit - part);
                    true
                });
                if compared {
                    best = Some(Near {
                        student: name.student,
                        mean: sum / count,
                        worst,
                    });
                }
            }
        }
        best
    }

    /// The letters of a text taken for a student's name, written as the text is (in one
    /// line, or broken where it compares best): for `make_refs`, which keeps the game's
    /// letters, and to measure with.
    pub fn cut(&self, lines: &[Ink], student: i64) -> Option<Vec<Cut>> {
        let name = self.names.iter().find(|name| name.student == student)?;
        let lines: Option<Vec<Line>> = lines.iter().map(Line::of).collect();
        let lines = lines?;
        let ways: Vec<&[Word]> = match lines.len() {
            1 => vec![std::slice::from_ref(&name.whole)],
            _ => name.broken.iter().map(<[Word; 2]>::as_slice).collect(),
        };
        let cut = |way: &[Word]| -> Vec<Cut> {
            let mut cuts = Vec::new();
            for (line, word) in lines.iter().zip(way) {
                let tiles = line.letters(&word.bounds);
                for ((tile, &tile_id), letter) in tiles.iter().zip(&word.tiles).zip(&word.letters) {
                    let drawn = &self.tile_pool[usize::from(tile_id)];
                    let own = self.letters.get(letter).map_or(&[][..], Box::as_ref);
                    let near = own.iter().chain([drawn]).map(|known| distance(tile, known));
                    cuts.push(Cut {
                        letter: *letter,
                        tile: *tile,
                        apart: near.fold(f32::INFINITY, f32::min),
                    });
                }
            }
            cuts
        };
        let sum = |cuts: &Vec<Cut>| cuts.iter().map(|cut| cut.apart).sum::<f32>();
        ways.into_iter()
            .map(cut)
            .min_by(|a, b| sum(a).total_cmp(&sum(b)))
    }

    /// The student of `squad` whose name a text of one or two `lines` is: the nearest
    /// name, where none of the text's letters lies farther than `WORST` from the name's.
    pub fn told(&self, lines: &[Ink], squad: Squad) -> Option<i64> {
        let near = self.nearest(lines, squad, None)?;
        (near.worst <= WORST).then_some(near.student)
    }

    /// Approximate heap bytes owned by this name bank.
    pub fn heap_bytes(&self) -> usize {
        let word_bytes = |w: &Word| {
            std::mem::size_of_val(&*w.letters)
                + std::mem::size_of_val(&*w.bounds)
                + std::mem::size_of_val(&*w.tiles)
        };
        let names_bytes: usize = std::mem::size_of_val(&*self.names)
            + self
                .names
                .iter()
                .map(|n| {
                    word_bytes(&n.whole)
                        + std::mem::size_of_val(&*n.broken)
                        + n.broken
                            .iter()
                            .map(|pair| word_bytes(&pair[0]) + word_bytes(&pair[1]))
                            .sum::<usize>()
                })
                .sum::<usize>();
        let pool_bytes = std::mem::size_of_val(&*self.tile_pool);
        let letters_bytes: usize = self.letters.capacity()
            * (size_of::<char>() + size_of::<Box<[Tile]>>())
            + self
                .letters
                .values()
                .map(|v| std::mem::size_of_val(&**v))
                .sum::<usize>();
        let told_as_bytes = self.told_as.capacity() * size_of::<(i64, i64)>();
        names_bytes + pool_bytes + letters_bytes + told_as_bytes
    }
}

/// The names of the snapshot's students.
pub fn names() -> &'static Names {
    static NAMES: LazyLock<Names> = LazyLock::new(|| Names::of(crate::cached_students()));
    &NAMES
}

#[cfg(test)]
mod tests {
    use image::{Rgb, RgbImage};

    use super::{
        Glyphs, Ink, Letters, Line, Names, TILE, WORST, Word, breaks, compare, distance, runs,
    };

    /// Ink drawn from rows of "#" and ".".
    fn ink(rows: &[&str]) -> Ink {
        Ink {
            width: rows[0].len() as u32,
            height: rows.len() as u32,
            on: rows
                .iter()
                .flat_map(|row| row.chars().map(|c| c == '#'))
                .collect(),
        }
    }

    /// Two letters side by side: a bar standing up, then a box.
    fn bar_and_box() -> Ink {
        ink(&[
            "..##......####..",
            "..##......#..#..",
            "..##......#..#..",
            "..##......####..",
        ])
    }

    #[test]
    fn runs_are_the_stretches_that_are_on() {
        let on = [false, true, true, false, true];
        assert_eq!(runs(on), [(1, 2), (4, 4)]);
        assert_eq!(runs([false; 3]), []);
    }

    #[test]
    fn the_ink_is_its_parts_off_the_edges_and_specks_left_out() {
        let mut area = RgbImage::from_pixel(8, 6, Rgb([255; 3]));
        let black = Rgb([0, 0, 0]);
        // A part touching the top, one touching the right edge (what lies beside the
        // text), a speck, and a part of four pixels.
        area.put_pixel(1, 0, black);
        area.put_pixel(1, 1, black);
        for y in 2..5 {
            area.put_pixel(7, y, black);
        }
        area.put_pixel(1, 4, black);
        for (x, y) in [(3, 2), (4, 2), (3, 3), (4, 3)] {
            area.put_pixel(x, y, black);
        }
        let parts = Ink::parts(&area, |pixel| pixel.0[0] < 128, 2);
        assert_eq!(parts.bounds(), Some((3, 5, 2, 4)));
        assert_eq!(parts.on.iter().filter(|&&on| on).count(), 4);
    }

    #[test]
    fn a_text_is_parted_into_lines_at_the_rows_without_ink() {
        let text = ink(&[
            "........", ".##..#..", ".##..#..", "........", "........", "...##...", "........",
        ]);
        let lines = text.lines();
        assert_eq!(lines.len(), 2);
        assert_eq!((lines[0].width, lines[0].height), (8, 2));
        assert_eq!(lines[0].bounds(), Some((1, 6, 0, 2)));
        assert_eq!(lines[1].bounds(), Some((3, 5, 0, 1)));
        assert_eq!(ink(&["....", "...."]).lines(), []);
    }

    #[test]
    fn a_letter_is_cut_out_as_its_own_parts() {
        // The first letter's foot reaches into the second letter's columns (they part in
        // the middle), as "ル" does before a bracket: it stays the first letter's.
        let text = ink(&[
            "#........####",
            "#........#..#",
            "#........#..#",
            "########.####",
        ]);
        let line = Line::of(&text).expect("ink");
        let tiles = line.letters(&[0, 128, 255]);
        // The second letter is the box alone: its outline on, its middle off, and its
        // left column not the foot's.
        let alone = Line::of(&bar_and_box())
            .expect("ink")
            .letters(&[0, 128, 255]);
        assert_eq!(tiles[1], alone[1]);
        // The first is as wide as its foot.
        assert_eq!(
            tiles[0][TILE * (TILE - 1) + TILE - 1],
            255,
            "the foot's end"
        );
        assert_eq!(tiles[0][TILE - 1], 0, "nothing above the foot's end");
    }

    #[test]
    fn a_letter_without_a_part_is_a_clear_tile() {
        let line_ink = bar_and_box();
        let line = Line::of(&line_ink).expect("ink");
        // Parted in three: the bar, nothing, the box.
        let tiles = line.letters(&[0, 60, 120, 255]);
        assert!(tiles[0].iter().all(|&v| v == 255), "the bar fills its tile");
        assert!(tiles[1].iter().all(|&v| v == 0));
        assert_eq!(tiles[2][0], 255);
    }

    #[test]
    fn tiles_a_pixel_apart_are_near() {
        let mut a = [0; TILE * TILE];
        let mut b = [0; TILE * TILE];
        a[5 * TILE + 5] = 255;
        b[5 * TILE + 6] = 255;
        assert!(distance(&a, &b) < 0.01);
        b[5 * TILE + 6] = 0;
        b[12 * TILE + 12] = 255;
        assert!((distance(&a, &b) - 2.0).abs() < 0.01);
    }

    #[test]
    fn a_line_is_near_the_word_it_spells_and_far_from_another() {
        let text = bar_and_box();
        let line = Line::of(&text).expect("ink");
        let tiles = line.letters(&[0, 128, 255]);
        let pool = [tiles[0], tiles[1]];
        let word = |ids: [u16; 2], aspect: f32| Word {
            letters: Box::from(['I', '口']),
            aspect,
            bounds: Box::from([0, 128, 255]),
            tiles: Box::from(ids),
        };
        let right = word([0, 1], 3.0);
        let wrong = word([1, 0], 3.0);
        let none = Letters::new();
        let (sum, wide, worst) =
            compare(&line, &right, &pool, &none, f32::INFINITY).expect("as wide");
        assert!(
            sum < 1.0 && wide < 1.0 && worst < 1.0,
            "{sum} {wide} {worst}"
        );
        let far = compare(&line, &wrong, &pool, &none, f32::INFINITY).expect("as wide");
        assert!(far.2 > 10.0, "{far:?}");
        assert_eq!(
            compare(&line, &wrong, &pool, &none, 5.0),
            None,
            "past the limit"
        );
        // A word twice as wide is no match at all.
        let wide = word([0, 1], 6.0);
        assert_eq!(compare(&line, &wide, &pool, &none, f32::INFINITY), None);
    }

    #[test]
    fn the_games_letters_stand_beside_the_glyphs() {
        let text = bar_and_box();
        let line = Line::of(&text).expect("ink");
        let tiles = line.letters(&[0, 128, 255]);
        let pool = [tiles[1]];
        // A word whose glyphs are both the box: the game's own bar stands in for the first.
        let word = Word {
            letters: Box::from(['I', '口']),
            aspect: 3.0,
            bounds: Box::from([0, 128, 255]),
            tiles: Box::from([0, 0]),
        };
        let without =
            compare(&line, &word, &pool, &Letters::new(), f32::INFINITY).expect("as wide");
        let games = Letters::from([('I', Box::from([tiles[0]]))]);
        let with = compare(&line, &word, &pool, &games, f32::INFINITY).expect("as wide");
        assert!(with.0 < 1.0 && without.0 > 10.0, "{with:?} {without:?}");
    }

    #[test]
    fn a_long_name_may_be_broken_wherever_neither_line_is_too_long() {
        assert_eq!(breaks(6).count(), 0, "six letters stand in one line");
        assert_eq!(breaks(7).collect::<Vec<_>>(), [1, 2, 3, 4, 5, 6]);
        assert_eq!(breaks(8).collect::<Vec<_>>(), [1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(breaks(11).collect::<Vec<_>>(), [4, 5, 6, 7]);
    }

    #[test]
    fn every_students_name_can_be_told() {
        let students = crate::students();
        let names = Names::of(&students);
        let mut texts: Vec<&str> = students.iter().map(|s| s.name.as_str()).collect();
        texts.sort_unstable();
        texts.dedup();
        assert_eq!(
            names.names.len(),
            texts.len(),
            "a name has a letter without a glyph: draw them anew (make_refs with the fonts)"
        );
        // ホシノ（臨戦） is one student in two forms, under two ids.
        assert_eq!(names.told_as(10099), 10098);
        assert_eq!(names.told_as(10098), 10098);
        assert_eq!(names.told_as(1), 1, "nobody known");
    }

    /// A name as the glyphs write it, broken after `at` of its letters if any.
    fn written(glyphs: &Glyphs, name: &str, at: Option<usize>) -> Vec<Ink> {
        let text: Vec<char> = name.chars().collect();
        let parts = match at {
            Some(at) => vec![&text[..at], &text[at..]],
            None => vec![&text[..]],
        };
        let line = |part: &[char]| glyphs.draw(part).expect("glyphs").0.lines().remove(0);
        parts.into_iter().map(line).collect()
    }

    /// Measured on 2026-12-02 over every name of the snapshot written by the glyphs in one
    /// line: with the name itself left out, the nearest other name's farthest letter lay
    /// 18.1 off at least (ハルカ for ハルナ, ミカ for ミナ), then 19.7 (ハナコ for ハナエ).
    #[test]
    fn a_name_is_told_as_its_student_and_without_it_as_nobody() {
        let students = crate::students();
        let (names, glyphs) = (Names::of(&students), Glyphs::kept());
        // Names that differ from another in one letter, and long ones in both lines.
        let known = [
            ("ハルナ", None),
            ("ハルカ", None),
            ("ノゾミ", None),
            ("ノノミ", None),
            ("ヒビキ（応援団）", Some(6)),
            ("ハルナ（正月）", Some(5)),
            ("アスナ（バニーガール）", Some(6)),
            ("シロコ＊テラー", None),
        ];
        for (name, at) in known {
            let student = students.iter().find(|student| student.name == name);
            let student = student.expect("a student of the snapshot");
            let lines = written(&glyphs, name, at);
            assert_eq!(
                names.told(&lines, student.squad),
                Some(student.id),
                "{name}"
            );
            // A student the snapshot lacks is not taken for one of a name alike.
            let other = names
                .nearest(&lines, student.squad, Some(student.id))
                .expect("another name as wide");
            assert!(other.worst > WORST, "{name}: {other:?}");
        }
        // A striker's name is no special's.
        let lines = written(&glyphs, "ハルナ", None);
        assert_eq!(names.told(&lines, crate::Squad::Support), None);
    }

    #[test]
    fn names_bank_interns_tiles_compactly() {
        let names = super::names();
        assert!(
            names.heap_bytes() < 640 * 1024,
            "Names::heap_bytes() grew unexpectedly: {} bytes",
            names.heap_bytes()
        );
    }
}
