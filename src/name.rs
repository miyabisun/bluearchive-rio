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

    /// The parts of `ink` in `area` (8-connected), but those touching its edges (what
    /// lies around the text) and those of fewer than `least` pixels (specks).
    pub fn parts(area: &RgbImage, ink: fn(&Rgb<u8>) -> bool, least: usize) -> Self {
        let (width, height) = area.dimensions();
        let raw: Vec<bool> = area.pixels().map(ink).collect();
        let mut seen = vec![false; raw.len()];
        let mut on = vec![false; raw.len()];
        for start in 0..raw.len() {
            if !raw[start] || seen[start] {
                continue;
            }
            seen[start] = true;
            let (mut part, mut stack) = (Vec::new(), vec![start]);
            while let Some(i) = stack.pop() {
                part.push(i);
                let (x, y) = (i64::from(i as u32 % width), i64::from(i as u32 / width));
                for (nx, ny) in (-1..=1).flat_map(|dy| (-1..=1).map(move |dx| (x + dx, y + dy))) {
                    if nx < 0 || ny < 0 || nx >= i64::from(width) || ny >= i64::from(height) {
                        continue;
                    }
                    let j = (ny * i64::from(width) + nx) as usize;
                    if raw[j] && !seen[j] {
                        seen[j] = true;
                        stack.push(j);
                    }
                }
            }
            let edge = part.iter().any(|&i| {
                let (x, y) = (i as u32 % width, i as u32 / width);
                x == 0 || y == 0 || x + 1 == width || y + 1 == height
            });
            if !edge && part.len() >= least {
                for i in part {
                    on[i] = true;
                }
            }
        }
        Self { width, height, on }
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
    /// The part each pixel is of, counted from 1; 0 for no ink.
    part: Vec<u16>,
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
        let (width, height) = (i64::from(ink.width), i64::from(ink.height));
        let mut part = vec![0u16; ink.on.len()];
        let (mut middles, mut spans) = (Vec::new(), Vec::new());
        for start in 0..ink.on.len() {
            if !ink.on[start] || part[start] != 0 {
                continue;
            }
            let number = u16::try_from(middles.len() + 1).ok()?;
            part[start] = number;
            let (mut stack, mut count, mut sum) = (vec![start], 0u32, 0u64);
            let (mut left, mut right) = (u32::MAX, 0);
            while let Some(i) = stack.pop() {
                let (x, y) = (i as i64 % width, i as i64 / width);
                count += 1;
                sum += x as u64;
                (left, right) = (left.min(x as u32), right.max(x as u32 + 1));
                for (nx, ny) in (-1..=1).flat_map(|dy| (-1..=1).map(move |dx| (x + dx, y + dy))) {
                    if nx < 0 || ny < 0 || nx >= width || ny >= height {
                        continue;
                    }
                    let j = (ny * width + nx) as usize;
                    if ink.on[j] && part[j] == 0 {
                        part[j] = number;
                        stack.push(j);
                    }
                }
            }
            middles.push(sum as f32 / count as f32 + 0.5);
            spans.push((left, right));
        }
        Some(Self {
            ink,
            part,
            middles,
            spans,
            bounds,
        })
    }

    /// The parts `mine` across the line's rows, narrowed to the columns they span, scaled
    /// to a tile: all clear where none is.
    fn tile(&self, mine: impl Fn(usize) -> bool) -> Tile {
        let mut tile = [0; TILE * TILE];
        let spans = (0..self.spans.len()).filter(|&part| mine(part));
        let (x0, x1) = spans.fold((u32::MAX, 0), |(left, right), part| {
            (left.min(self.spans[part].0), right.max(self.spans[part].1))
        });
        if x0 >= x1 {
            return tile;
        }
        let (width, height) = (self.ink.width, self.ink.height);
        let (x0, x1) = (x0 as f32, x1 as f32);
        let (y0, y1) = (self.bounds.2 as f32, self.bounds.3 as f32);
        let (sx, sy) = ((x1 - x0) / TILE as f32, (y1 - y0) / TILE as f32);
        for (at, value) in tile.iter_mut().enumerate() {
            let (c, r) = ((at % TILE) as f32, (at / TILE) as f32);
            let (ax, bx) = (x0 + c * sx, x0 + (c + 1.0) * sx);
            let (ay, by) = (y0 + r * sy, y0 + (r + 1.0) * sy);
            let (mut seen, mut inked) = (0u32, 0u32);
            let mut y = ay.floor().max(0.0) as u32;
            while (y as f32) < by && y < height {
                let mut x = ax.floor().max(0.0) as u32;
                while (x as f32) < bx && x < width {
                    let part = self.part[(y * width + x) as usize];
                    seen += 1;
                    inked += u32::from(part != 0 && mine(usize::from(part) - 1));
                    x += 1;
                }
                y += 1;
            }
            *value = (inked * 255).checked_div(seen).map_or(0, |v| v as u8);
        }
        tile
    }

    /// The line's letters as `bounds` part them (each 0 to 255 of the ink's width, the
    /// ends included), each a tile: a part is of the letter whose columns its middle lies
    /// in.
    fn letters(&self, bounds: &[u8]) -> Vec<Tile> {
        let (left, right, _, _) = self.bounds;
        let width = (right - left) as f32;
        let ends: Vec<f32> = bounds[1..]
            .iter()
            .map(|&bound| left as f32 + f32::from(bound) / 255.0 * width)
            .collect();
        let last = ends.len().saturating_sub(1);
        let letter = |middle: &f32| ends.iter().position(|end| middle < end).unwrap_or(last);
        let of: Vec<usize> = self.middles.iter().map(letter).collect();
        (0..ends.len())
            .map(|letter| self.tile(|part| of[part] == letter))
            .collect()
    }
}

/// How far apart two tiles are: the squared differences of their pixels (ink counted 0 to
/// 1), the second moved up to a pixel either way to meet the first.
pub fn distance(a: &Tile, b: &Tile) -> f32 {
    let side = TILE as i32;
    let mut nearest = u32::MAX;
    for (dx, dy) in (-1..=1).flat_map(|dy| (-1..=1).map(move |dx| (dx, dy))) {
        let mut sum = 0u32;
        for y in 0..side {
            for x in 0..side {
                let (bx, by) = (x + dx, y + dy);
                let moved = if (0..side).contains(&bx) && (0..side).contains(&by) {
                    b[(by * side + bx) as usize]
                } else {
                    0
                };
                let d = i32::from(a[(y * side + x) as usize]) - i32::from(moved);
                sum += d.unsigned_abs() * d.unsigned_abs();
            }
            // No nearer than the nearest already: the rest need not be added.
            if sum >= nearest {
                break;
            }
        }
        nearest = nearest.min(sum);
    }
    nearest as f32 / (255.0 * 255.0)
}

/// A line of a name as the glyphs draw it: its letters, its width over its height, where
/// its letters part (each 0 to 255 of its width, the ends included) and a tile for each
/// letter.
#[derive(Debug, Clone, PartialEq)]
struct Word {
    letters: Vec<char>,
    aspect: f32,
    bounds: Vec<u8>,
    tiles: Vec<Tile>,
}

/// The game's own letters, which stand beside the glyphs' where there are some.
type Letters = HashMap<char, Vec<Tile>>;

/// How a `line` compares with `word`: the sum of its letters' distances, how far its width
/// over its height lies from the word's (see `WIDE`), and the farthest letter. `None`
/// where the widths differ too much for the same word, or the sum with the width's part
/// for each letter comes past `limit`.
fn compare(line: &Line, word: &Word, letters: &Letters, limit: f32) -> Option<(f32, f32, f32)> {
    let (left, right, top, bottom) = line.bounds;
    let ratio = ((right - left) as f32 / (bottom - top) as f32) / word.aspect;
    if !(ASPECT.0..ASPECT.1).contains(&ratio) {
        return None;
    }
    let wide = WIDE * ratio.ln().abs();
    let count = word.tiles.len() as f32;
    let (mut sum, mut worst) = (0.0, 0.0f32);
    let cut = line.letters(&word.bounds);
    for ((tile, drawn), letter) in cut.iter().zip(&word.tiles).zip(&word.letters) {
        let own = letters.get(letter).map_or(&[][..], Vec::as_slice);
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

/// The glyphs a name is drawn with: each letter's ink in its cell, and how far the pen
/// moves after it.
struct Glyphs(HashMap<char, (Vec<bool>, f32)>);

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
        let cell = |at: u32| {
            let (left, top) = (at % GLYPHS_ROW * CELL.0, at / GLYPHS_ROW * CELL.1);
            (0..CELL.0 * CELL.1)
                .map(|i| picture.get_pixel(left + i % CELL.0, top + i / CELL.0).0[0] >= 128)
                .collect()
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
        let glyphs: Option<Vec<&(Vec<bool>, f32)>> =
            text.iter().map(|letter| self.0.get(letter)).collect();
        let glyphs = glyphs?;
        let advance: f32 = glyphs.iter().map(|glyph| glyph.1).sum();
        let (width, height) = (advance.ceil() as u32 + 2 * CELL.0, CELL.1);
        let mut on = vec![false; (width * height) as usize];
        let mut pen = CELL.0 as f32;
        let mut pens = vec![pen];
        for (cell, advance) in glyphs {
            let left = pen.round() as u32 - PEN;
            for (i, _) in cell.iter().enumerate().filter(|(_, inked)| **inked) {
                let (x, y) = (left + i as u32 % CELL.0, i as u32 / CELL.0);
                on[(y * width + x) as usize] = true;
            }
            pen += advance;
            pens.push(pen);
        }
        Some((Ink { width, height, on }, pens))
    }

    /// `text` as a word to compare a line with.
    fn word(&self, text: &[char]) -> Option<Word> {
        let (ink, pens) = self.draw(text)?;
        let line = Line::of(&ink)?;
        let (left, right, top, bottom) = line.bounds;
        let width = (right - left) as f32;
        let bounds: Vec<u8> = pens
            .iter()
            .map(|&pen| (((pen - left as f32) / width).clamp(0.0, 1.0) * 255.0).round() as u8)
            .collect();
        Some(Word {
            letters: text.to_vec(),
            aspect: width / (bottom - top) as f32,
            tiles: line.letters(&bounds),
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
    broken: Vec<[Word; 2]>,
}

/// The students' names, to tell a name the game writes by.
pub struct Names {
    names: Vec<Name>,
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
        let letters = game_letters().into_iter().collect();

        let mut names: Vec<Name> = Vec::new();
        let mut told_as = HashMap::new();
        let mut by_name: HashMap<&str, i64> = HashMap::new();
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
            let Some(whole) = glyphs.word(&text) else {
                continue;
            };
            let broken = breaks(text.len())
                .filter_map(|at| Some([glyphs.word(&text[..at])?, glyphs.word(&text[at..])?]))
                .collect();
            names.push(Name {
                student: student.id,
                squad: student.squad,
                whole,
                broken,
            });
        }
        Self {
            names,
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
                let compared = lines.iter().zip(way).all(|(line, word)| {
                    let Some((letters, wide, far)) = compare(line, word, &self.letters, limit)
                    else {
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
                for ((tile, drawn), letter) in tiles.iter().zip(&word.tiles).zip(&word.letters) {
                    let own = self.letters.get(letter).map_or(&[][..], Vec::as_slice);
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
}

/// The names of the snapshot's students.
pub fn names() -> &'static Names {
    static NAMES: LazyLock<Names> = LazyLock::new(|| Names::of(&crate::students()));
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
        let word = |tiles: Vec<super::Tile>, aspect: f32| Word {
            letters: vec!['I', '口'],
            aspect,
            bounds: vec![0, 128, 255],
            tiles,
        };
        let right = word(vec![tiles[0], tiles[1]], 3.0);
        let wrong = word(vec![tiles[1], tiles[0]], 3.0);
        let none = Letters::new();
        let (sum, wide, worst) = compare(&line, &right, &none, f32::INFINITY).expect("as wide");
        assert!(
            sum < 1.0 && wide < 1.0 && worst < 1.0,
            "{sum} {wide} {worst}"
        );
        let far = compare(&line, &wrong, &none, f32::INFINITY).expect("as wide");
        assert!(far.2 > 10.0, "{far:?}");
        assert_eq!(compare(&line, &wrong, &none, 5.0), None, "past the limit");
        // A word twice as wide is no match at all.
        let wide = word(vec![tiles[0], tiles[1]], 6.0);
        assert_eq!(compare(&line, &wide, &none, f32::INFINITY), None);
    }

    #[test]
    fn the_games_letters_stand_beside_the_glyphs() {
        let text = bar_and_box();
        let line = Line::of(&text).expect("ink");
        let tiles = line.letters(&[0, 128, 255]);
        // A word whose glyphs are both the box: the game's own bar stands in for the first.
        let word = Word {
            letters: vec!['I', '口'],
            aspect: 3.0,
            bounds: vec![0, 128, 255],
            tiles: vec![tiles[1], tiles[1]],
        };
        let without = compare(&line, &word, &Letters::new(), f32::INFINITY).expect("as wide");
        let games = Letters::from([('I', vec![tiles[0]])]);
        let with = compare(&line, &word, &games, f32::INFINITY).expect("as wide");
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
}
