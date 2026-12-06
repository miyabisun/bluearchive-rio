//! The attack screen (攻撃編成) of the tactical challenge, where the team stands before a
//! battle and the formation dialog is opened from: the four strikers as figures, the two
//! specials' pictures under them, and a plate under each that names the student. The
//! figures move and have no icon, so a student is told by the name on the plate (`name`).
//! Read as the battle record is: right, or not at all. The parts lie where they were
//! measured on a 2354×1324 window (2026-12-02), brought to the measured screen of
//! `history`; a window that is not 16:9 was not measured.
//!
//! Seen on the game that day: dragging a striker's figure onto another's changes the two
//! strikers' places, and the plates stay as they are until the figure is let go; the
//! specials' pictures cannot be dragged (a press on one moves its plate a little and opens
//! the student's page); a notice (that the time to form the team is up) and the
//! formation dialog lie over the screen and dim it, the title still showing. The button at
//! the lower left ("STRIKER" in red) turns the screen to the specials: they stand as
//! figures then, on wider plates (and can be dragged onto each other, by the user's
//! account), the strikers are four small pictures under them with no name, and the button
//! says "SPECIAL" in blue. Turned so, the screen tells no team.

use image::{GrayImage, Rgb, RgbImage};

use crate::{
    Squad,
    history::{Area, INKED, LIKE, Reader, Sheet, TITLE_SIZE, blue, ink, likeness, shape},
    name::{self, Ink},
};

/// What a place of the team shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// A student, told by the name on the plate.
    Student(i64),
    /// Nobody: the plate says "STRIKER SLOT". Told of the strikers' places alone (an
    /// empty special's place was not seen).
    Empty,
    /// A plate that does not read.
    Untold,
}

/// The team the screen shows: the four strikers from the left, then the two specials.
pub type Team = [Place; 6];

/// "攻撃編成", in the screen's top left corner.
pub(crate) const TITLE: Area = (187.0, 14.0, 401.0, 74.5);
/// The bar the title stands on is white: this share of the title's place at least is
/// light. Under the formation dialog the screen is dimmed and the title still shows (0.97
/// like itself); the plates are not to be read then. Measured on 2026-12-02 over the
/// fixture drawn 1500 to 2354 wide: 0.54 to 0.58 light and 0.985 like its reference at
/// least; under the dialog nothing of it is light.
const LIGHT: f32 = 0.4;
/// The middles of the six names: a name is centred in its line, and two lines about the
/// same middle. A name of up to six letters stands in one line, one of seven in one line
/// of smaller letters, a longer one in two lines (eight letters as six and two, nine in
/// smaller letters as seven and two: seen on 2026-12-02).
pub(crate) const NAMES: [(f32, f32); 6] = [
    (593.0, 1005.5),
    (1007.8, 1005.5),
    (1422.6, 1005.5),
    (1837.4, 1005.5),
    (967.5, 1249.0),
    (1612.9, 1249.0),
];
/// How far a name's area reaches left and right of its middle, and up and down. The
/// widest names reach 108.5 to either side (シロコ＊テラー; the first line of a name of nine
/// letters). On the left "Lv.90" ends 119 from the middle, so the area ends between the
/// two; on the right the leader's badge begins 134 off. A part that touches the area's
/// edge is not the name's (see `Ink::parts`).
const NAME_AREA: (f32, f32, f32) = (113.5, 121.0, 44.0);
/// Where an empty striker's place writes "STRIKER SLOT" in pale letters, about the middle
/// of the name it has no room for: how far left, right, up and down. And the size its
/// shape is compared at.
const VACANT: (f32, f32, f32, f32) = (166.0, 114.0, 29.0, 21.0);
const VACANT_SIZE: (u32, u32) = (56, 10);
/// Parts of a name's ink smaller than this (on the measured screen) are specks: Aoi's
/// measure for its name plates (6 pixels at 1250 rows; a voiced mark's dots are 8 or more).
const SPECK: f32 = 6.8;

/// A striker's column, the first one's: the figure and the plate under it; the step to the
/// next striker's, and where the figure ends over the plate's bar.
pub(crate) const COLUMN: Area = (367.5, 287.0, 762.0, 1059.0);
pub(crate) const COLUMN_STEP: f32 = 414.8;
pub(crate) const FIGURE_FOOT: f32 = 906.0;
/// A special's slanted portrait core, the first one's, left of its plate; the step to the second's.
pub(crate) const PICTURE: Area = (532.0, 1139.0, 718.0, 1301.0);
pub(crate) const PICTURE_STEP: f32 = 645.4;
/// The button "編成" that opens the formation dialog, with its label.
pub(crate) const FORM_BUTTON: Area = (2152.5, 235.5, 2303.5, 411.0);
/// The band between the screen's top bar and the figures' heads, where nothing is written:
/// the middle of words there, and how tall they are.
pub(crate) const BAND: (f32, f32) = (196.0, 52.0);
/// The button at the lower left that turns the screen between the strikers and the
/// specials: its white plate with the key's hint ("Tab") that stands on the plate's top
/// edge, and room for a frame around both (the hint begins 981.5 down, the plate ends
/// 304 across and 1095.5 down). The screen's left edge is the plate's.
pub(crate) const TURN_BUTTON: Area = (2.0, 968.0, 318.0, 1110.0);
/// Where the button says what the screen is turned to, right of its two arrows: "STRIKER"
/// in red or "SPECIAL" in blue (the letters reach 120 to 269 and 120 to 264 of a 2354 wide
/// screen). And the size the letters' shape is compared at.
pub(crate) const TURN: Area = (113.5, 1035.0, 278.0, 1077.5);
const TURN_SIZE: (u32, u32) = (44, 12);

/// The shape of the title's place, for `make_refs` and the reader.
pub fn title_shape(frame: &RgbImage) -> Option<GrayImage> {
    let sheet = Sheet::of(frame)?;
    Some(shape(&sheet.crop(TITLE, 0.0)?, ink, TITLE_SIZE))
}

/// The shape of what the button at the lower left says, by how blue it is, for `make_refs`
/// and the reader: "SPECIAL" is blue on the white plate, "STRIKER" red, which is no bluer
/// than the plate.
pub fn turn_shape(frame: &RgbImage) -> Option<GrayImage> {
    let sheet = Sheet::of(frame)?;
    Some(shape(&sheet.crop(TURN, 0.0)?, blue, TURN_SIZE))
}

/// How far a pixel is from the plate's white: the pale red and grey of "STRIKER SLOT"
/// (and all of a name's dark ink, which makes another shape).
fn pale(pixel: &Rgb<u8>) -> u8 {
    let lightest = i32::from(pixel.0.into_iter().min().unwrap_or(255));
    ((255 - lightest) * 2).clamp(0, 255) as u8
}

/// The shape of the place (0 to 3) where an empty striker's place says so, for
/// `make_refs` and the reader.
pub fn vacant_shape(frame: &RgbImage, place: usize) -> Option<GrayImage> {
    let ((x, y), (left, right, up, down)) = (NAMES[place], VACANT);
    let area = Sheet::of(frame)?.crop((x - left, y - up, x + right, y + down), 0.0)?;
    Some(shape(&area, pale, VACANT_SIZE))
}

/// The dark ink of a name on its plate.
fn dark(pixel: &Rgb<u8>) -> bool {
    ink(pixel) >= INKED
}

/// A name's area is brought to this many times the measured screen's size before its ink
/// is told, whatever the window's size: a letter's strokes are a pixel or two thick, and
/// told at the window's own pixels they came out thicker or thinner with its size.
/// Measured on 2026-12-02 over the fixture drawn at nine widths from 1500 to 2354, with
/// Aoi's letters alone: told as they are, the six names' farthest letters lay up to 33.2
/// from their own (the name with kanji; 28.1 for one of kana); brought to one size
/// smoothly (Lanczos), up to 19.1 (15.6 for those of kana). See `name::WORST`.
const FINE: f32 = 3.0;

/// The pixels of the name's area at `place` (0 to 5).
fn area(frame: &RgbImage, place: usize) -> Option<RgbImage> {
    let ((x, y), (left, right, down)) = (NAMES[place], NAME_AREA);
    Sheet::of(frame)?.crop((x - left, y - down, x + right, y + down), 0.0)
}

/// Lanczos-3 kernel matching `image::imageops::FilterType::Lanczos3`.
fn lanczos3(x: f32) -> f32 {
    let ax = x.abs();
    if ax >= 3.0 {
        return 0.0;
    }
    if ax == 0.0 {
        return 1.0;
    }
    let px = std::f32::consts::PI * ax;
    let p3 = px / 3.0;
    (px.sin() / px) * (p3.sin() / p3)
}

/// Precomputed 1D Lanczos-3 tap range and normalized weights for one output coordinate.
struct Tap {
    start: usize,
    weights: Vec<f32>,
}

fn lanczos3_taps(src_len: u32, dst_len: u32) -> Vec<Tap> {
    let ratio = src_len as f32 / dst_len as f32;
    let sratio = ratio.max(1.0);
    let support = 3.0 * sratio;
    (0..dst_len)
        .map(|out| {
            let center = (out as f32 + 0.5) * ratio;
            let left = ((center - support).floor() as i64).clamp(0, i64::from(src_len) - 1) as u32;
            let right = ((center + support).ceil() as i64)
                .clamp(i64::from(left) + 1, i64::from(src_len)) as u32;
            let center = center - 0.5;
            let mut weights = Vec::with_capacity((right - left) as usize);
            let mut sum = 0.0f32;
            for i in left..right {
                let w = lanczos3((i as f32 - center) / sratio);
                weights.push(w);
                sum += w;
            }
            let inv = 1.0 / sum;
            for w in &mut weights {
                *w *= inv;
            }
            Tap {
                start: left as usize,
                weights,
            }
        })
        .collect()
}

/// Fast row-major separable Lanczos-3 RGB resize directly into a binary dark-ink mask
/// matching `imageops::resize(..., Lanczos3)` followed by `dark()`.
fn resize_dark_lanczos3(src: &RgbImage, dst_w: u32, dst_h: u32) -> Vec<bool> {
    let src_w = src.width() as usize;
    let (dw, dh) = (dst_w as usize, dst_h as usize);
    let vtaps = lanczos3_taps(src.height(), dst_h);
    let htaps = lanczos3_taps(src.width(), dst_w);
    let raw = src.as_raw();
    let row_bytes = src_w * 3;
    let mut row_f32 = vec![0.0f32; src_w * 3];
    let mut out = vec![false; dw * dh];

    for (out_y, vtap) in vtaps.iter().enumerate() {
        row_f32.fill(0.0);
        for (k, &w) in vtap.weights.iter().enumerate() {
            let srow = &raw[(vtap.start + k) * row_bytes..(vtap.start + k + 1) * row_bytes];
            for (dst, &byte) in row_f32.iter_mut().zip(srow) {
                *dst += f32::from(byte) * w;
            }
        }
        let orow = &mut out[out_y * dw..(out_y + 1) * dw];
        for (out_x, htap) in htaps.iter().enumerate() {
            let (mut r, mut g, mut b) = (0.0f32, 0.0f32, 0.0f32);
            let base = htap.start * 3;
            for (k, &w) in htap.weights.iter().enumerate() {
                let idx = base + k * 3;
                r += row_f32[idx] * w;
                g += row_f32[idx + 1] * w;
                b += row_f32[idx + 2] * w;
            }
            let rb = r.round().clamp(0.0, 255.0) as u8;
            let gb = g.round().clamp(0.0, 255.0) as u8;
            let bb = b.round().clamp(0.0, 255.0) as u8;
            orow[out_x] = dark(&Rgb([rb, gb, bb]));
        }
    }
    out
}

/// The lines of the name a name's area shows: one or two.
fn lines_of(area: &RgbImage) -> Option<Vec<Ink>> {
    let (left, right, down) = NAME_AREA;
    let (wide, tall) = (
        ((left + right) * FINE).round() as u32,
        (down * 2.0 * FINE).round() as u32,
    );
    let raw = resize_dark_lanczos3(area, wide, tall);
    let least = (SPECK * FINE * FINE).round() as usize;
    let lines = Ink::parts_from_raw(wide, tall, &raw, least).lines();
    (1..=2).contains(&lines.len()).then_some(lines)
}

/// The lines of the name at `place` (0 to 5) as a frame draws them, to measure with.
pub fn lines(frame: &RgbImage, place: usize) -> Option<Vec<Ink>> {
    lines_of(&area(frame, place)?)
}

/// The squad of a place of the team.
pub fn squad(place: usize) -> Squad {
    if place < 4 {
        Squad::Main
    } else {
        Squad::Support
    }
}

impl Reader {
    /// Whether a frame shows the attack screen, with nothing over it: by its title, on
    /// its white bar.
    pub fn standing(&self, frame: &RgbImage) -> bool {
        let Some(title) = Sheet::of(frame).and_then(|sheet| sheet.crop(TITLE, 0.0)) else {
            return false;
        };
        let light = title
            .pixels()
            .filter(|pixel| pixel.0.into_iter().min().unwrap_or(0) >= 200)
            .count();
        light as f32 >= LIGHT * (title.width() * title.height()) as f32
            && likeness(&shape(&title, ink, TITLE_SIZE), &self.standing) >= LIKE
    }

    /// Whether nobody stands in a striker's `place` (0 to 3): its plate says
    /// "STRIKER SLOT". Measured on 2026-12-02 over the attack screen's five fixtures and
    /// the one under a notice, drawn at nine widths from 1500 to 2354: the one empty place
    /// was 0.976 like the reference at least, any other place 0.265 at most.
    pub fn vacant(&self, frame: &RgbImage, place: usize) -> bool {
        place < 4
            && vacant_shape(frame, place)
                .is_some_and(|shape| likeness(&shape, &self.vacant) >= LIKE)
    }

    /// Whether a frame's attack screen is turned to the specials: its button says
    /// "SPECIAL". Measured on 2026-12-02 over the screen turned so, drawn at six widths
    /// from 1500 to 2354: 0.985 like the reference at least. A screen that says "STRIKER"
    /// (three teams at the same widths, and the frames of the button being pressed) has
    /// nothing blue there: a flat shape, like nothing. As the button is pressed the
    /// letters come up within two frames (0.52, then 0.98).
    pub fn turned(&self, frame: &RgbImage) -> bool {
        turn_shape(frame).is_some_and(|shape| likeness(&shape, &self.turned) >= LIKE)
    }

    /// The team a frame's attack screen shows, or `None` for any other screen. Turned to
    /// the specials (`turned`), the screen tells nobody.
    pub fn standby(&self, frame: &RgbImage) -> Option<Team> {
        Sight::default().read(self, frame).map(|(team, _)| team)
    }
}

/// Which pixels of a name's area are dark ink, row by row, with the area's width.
type Inked = (u32, Vec<bool>);

fn inked(area: &RgbImage) -> Inked {
    (area.width(), area.pixels().map(dark).collect())
}

/// The names from frame to frame: a name's ink stays as it is while its student stands
/// there, and is read once (reading the six names of a frame takes some 40 ms, looking
/// whether their ink changed a few microseconds). The ink, not the pixels: the game draws
/// a plate a shade lighter or darker from frame to frame. Measured on the running game on
/// 2026-12-02 over 39 frames: up to 4875 of an area's pixels differed from the frame
/// before, by 2 of 255 at most, and no pixel was ink in one and not in the other; told by
/// the pixels, 68 of 73 frames were read anew (5 to 47 ms each).
#[derive(Default)]
pub struct Sight {
    /// For each place: the ink last seen there, and who it named.
    seen: [Option<(Inked, Option<i64>)>; 6],
}

/// Returns whether a cropped standby title ROI matches the bright "攻撃編成" title bar.
#[cfg(windows)]
pub(crate) fn title_matches(reader: &Reader, title: &RgbImage) -> bool {
    let light = title
        .pixels()
        .filter(|pixel| pixel.0.into_iter().min().unwrap_or(0) >= 200)
        .count();
    (light as f32) >= LIGHT * (title.width() * title.height()) as f32
        && likeness(&shape(title, ink, TITLE_SIZE), &reader.standing) >= LIKE
}

impl Sight {
    /// GPU-resident version of `Sight::read`: reads only the title, turn button, and 6 name
    /// ROIs directly from the GPU-resident frame without copying the full screen.
    #[cfg(windows)]
    pub fn read_gpu(
        &mut self,
        reader: &Reader,
        gpu: &mut crate::gpu::GpuEngine,
    ) -> Option<(Team, bool)> {
        let title = gpu.crop_area(TITLE, 0.0)?;
        if !title_matches(reader, &title) {
            return None;
        }
        self.read_gpu_body(reader, gpu)
    }

    /// Reads the attack screen body from the GPU-resident frame assuming its title ROI has
    /// already been matched.
    #[cfg(windows)]
    pub(crate) fn read_gpu_body(
        &mut self,
        reader: &Reader,
        gpu: &mut crate::gpu::GpuEngine,
    ) -> Option<(Team, bool)> {
        let mut team = [Place::Untold; 6];
        // Read turn button + all 6 name plate areas in ONE GPU sync.
        let mut reqs = Vec::with_capacity(7);
        reqs.push((TURN, 0.0));
        let (left, right, down) = NAME_AREA;
        for &(x, y) in &NAMES {
            reqs.push(((x - left, y - down, x + right, y + down), 0.0));
        }
        let mut rois = gpu.crop_areas(&reqs)?;
        let turn_area = rois.remove(0);
        if likeness(&shape(&turn_area, blue, TURN_SIZE), &reader.turned) >= LIKE {
            return Some((team, true));
        }
        let mut pending: Vec<(usize, RgbImage, Inked)> = Vec::new();
        let mut results: [Option<i64>; 6] = [None; 6];
        for (place, crop) in rois.into_iter().enumerate() {
            let ink = inked(&crop);
            match &self.seen[place] {
                Some((seen, student)) if *seen == ink => {
                    results[place] = *student;
                }
                _ => {
                    pending.push((place, crop, ink));
                }
            }
        }
        if pending.len() > 1 {
            let names = name::names();
            let computed: Vec<(usize, Inked, Option<i64>)> = std::thread::scope(|s| {
                let handles: Vec<_> = pending
                    .into_iter()
                    .map(|(place, crop, ink)| {
                        s.spawn(move || {
                            let student =
                                lines_of(&crop).and_then(|lines| names.told(&lines, squad(place)));
                            (place, ink, student)
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().expect("standby plate worker"))
                    .collect()
            });
            for (place, ink, student) in computed {
                self.seen[place] = Some((ink, student));
                results[place] = student;
            }
        } else if let Some((place, crop, ink)) = pending.into_iter().next() {
            let student =
                lines_of(&crop).and_then(|lines| name::names().told(&lines, squad(place)));
            self.seen[place] = Some((ink, student));
            results[place] = student;
        }
        for (place, shown) in team.iter_mut().enumerate() {
            *shown = match results[place] {
                Some(student) => Place::Student(student),
                None if place < 4 && {
                    let ((x, y), (left, right, up, down)) = (NAMES[place], VACANT);
                    gpu.crop_area((x - left, y - up, x + right, y + down), 0.0)
                        .is_some_and(|area| {
                            likeness(&shape(&area, pale, VACANT_SIZE), &reader.vacant) >= LIKE
                        })
                } =>
                {
                    Place::Empty
                }
                None => Place::Untold,
            };
        }
        Some((team, false))
    }

    /// The team a frame's attack screen shows, and whether the screen is turned to the
    /// specials (`Reader::turned`); `None` for any other screen. Turned so, the screen
    /// names no striker, and the specials' names stand elsewhere: nobody is told, and no
    /// name is looked for.
    pub fn read(&mut self, reader: &Reader, frame: &RgbImage) -> Option<(Team, bool)> {
        if !reader.standing(frame) {
            return None;
        }
        let mut team = [Place::Untold; 6];
        if reader.turned(frame) {
            return Some((team, true));
        }
        // Check ink cache for all 6 places first; only plates whose ink changed need OCR.
        let mut pending: Vec<(usize, RgbImage, Inked)> = Vec::new();
        let mut results: [Option<i64>; 6] = [None; 6];
        for place in 0..6 {
            let Some(crop) = area(frame, place) else {
                continue;
            };
            let ink = inked(&crop);
            match &self.seen[place] {
                Some((seen, student)) if *seen == ink => {
                    results[place] = *student;
                }
                _ => {
                    pending.push((place, crop, ink));
                }
            }
        }
        if pending.len() > 1 {
            let names = name::names();
            let computed: Vec<(usize, Inked, Option<i64>)> = std::thread::scope(|s| {
                let handles: Vec<_> = pending
                    .into_iter()
                    .map(|(place, crop, ink)| {
                        s.spawn(move || {
                            let student =
                                lines_of(&crop).and_then(|lines| names.told(&lines, squad(place)));
                            (place, ink, student)
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().expect("standby plate worker"))
                    .collect()
            });
            for (place, ink, student) in computed {
                self.seen[place] = Some((ink, student));
                results[place] = student;
            }
        } else if let Some((place, crop, ink)) = pending.into_iter().next() {
            let student =
                lines_of(&crop).and_then(|lines| name::names().told(&lines, squad(place)));
            self.seen[place] = Some((ink, student));
            results[place] = student;
        }
        for (place, shown) in team.iter_mut().enumerate() {
            *shown = match results[place] {
                Some(student) => Place::Student(student),
                None if reader.vacant(frame, place) => Place::Empty,
                None => Place::Untold,
            };
        }
        Some((team, false))
    }

    /// Who the `area` at `place` names: as told before for the same ink, or as `tell`
    /// has it now.
    #[cfg(test)]
    fn told(
        &mut self,
        place: usize,
        area: Option<RgbImage>,
        tell: impl FnOnce(&RgbImage) -> Option<i64>,
    ) -> Option<i64> {
        let area = area?;
        let ink = inked(&area);
        match &self.seen[place] {
            Some((seen, student)) if *seen == ink => *student,
            _ => {
                let student = tell(&area);
                self.seen[place] = Some((ink, student));
                student
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use image::{Rgb, RgbImage};

    use super::Sight;

    /// A plate of the `ground`'s shade with a dark stroke in the column `stroke`.
    fn area(ground: u8, stroke: u32) -> Option<RgbImage> {
        let mut area = RgbImage::from_pixel(4, 3, Rgb([ground; 3]));
        for y in 0..3 {
            area.put_pixel(stroke, y, Rgb([45, 60, 85]));
        }
        Some(area)
    }

    #[test]
    fn a_name_is_read_once_while_its_ink_stays() {
        let mut sight = Sight::default();
        let mut asked = 0;
        let mut tell = |student| {
            asked += 1;
            Some(student)
        };
        assert_eq!(sight.told(0, area(250, 1), |_| tell(7)), Some(7));
        assert_eq!(sight.told(0, area(250, 1), |_| tell(8)), Some(7));
        // The game draws the plate a shade lighter or darker from frame to frame (seen on
        // 2026-12-02: up to 2 of 255 off, in thousands of an area's pixels, no pixel of
        // the ink among them): the same name still.
        assert_eq!(sight.told(0, area(248, 1), |_| tell(8)), Some(7));
        // Another place has an area of its own.
        assert_eq!(sight.told(1, area(250, 1), |_| tell(9)), Some(9));
        // The ink changes: another student stands there.
        assert_eq!(sight.told(0, area(250, 2), |_| tell(8)), Some(8));
        // No area in the frame tells nobody.
        assert_eq!(sight.told(0, None, |_| tell(1)), None);
        assert_eq!(asked, 3);
    }
}
