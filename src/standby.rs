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
//! specials cannot be dragged (a press on a special's picture moves its plate a little and
//! opens the student's page); a notice (that the time to form the team is up) and the
//! formation dialog lie over the screen and dim it, the title still showing.

use image::{
    GrayImage, Rgb, RgbImage,
    imageops::{self, FilterType},
};

use crate::{
    Squad,
    history::{Area, INKED, LIKE, Reader, Sheet, TITLE_SIZE, ink, likeness, shape},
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
const TITLE: Area = (187.0, 14.0, 401.0, 74.5);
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
/// A special's picture, the first one's, left of its plate; the step to the second's.
pub(crate) const PICTURE: Area = (521.5, 1133.5, 733.0, 1307.0);
pub(crate) const PICTURE_STEP: f32 = 645.4;
/// The button "編成" that opens the formation dialog, with its label.
pub(crate) const FORM_BUTTON: Area = (2152.5, 235.5, 2303.5, 411.0);
/// The band between the screen's top bar and the figures' heads, where nothing is written:
/// the middle of words there, and how tall they are.
pub(crate) const BAND: (f32, f32) = (196.0, 52.0);

/// The shape of the title's place, for `make_refs` and the reader.
pub fn title_shape(frame: &RgbImage) -> Option<GrayImage> {
    let sheet = Sheet::of(frame)?;
    Some(shape(&sheet.crop(TITLE, 0.0)?, ink, TITLE_SIZE))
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

/// The lines of the name a name's area shows: one or two.
fn lines_of(area: &RgbImage) -> Option<Vec<Ink>> {
    let (left, right, down) = NAME_AREA;
    let (wide, tall) = ((left + right) * FINE, down * 2.0 * FINE);
    let fine = imageops::resize(
        area,
        wide.round() as u32,
        tall.round() as u32,
        FilterType::Lanczos3,
    );
    let least = (SPECK * FINE * FINE).round() as usize;
    let lines = Ink::parts(&fine, dark, least).lines();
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

    /// The team a frame's attack screen shows, or `None` for any other screen.
    pub fn standby(&self, frame: &RgbImage) -> Option<Team> {
        Sight::default().read(self, frame)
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

impl Sight {
    /// The team a frame's attack screen shows, or `None` for any other screen.
    pub fn read(&mut self, reader: &Reader, frame: &RgbImage) -> Option<Team> {
        if !reader.standing(frame) {
            return None;
        }
        let mut team = [Place::Untold; 6];
        for (place, shown) in team.iter_mut().enumerate() {
            let tell = |area: &RgbImage| name::names().told(&lines_of(area)?, squad(place));
            *shown = match self.told(place, area(frame, place), tell) {
                Some(student) => Place::Student(student),
                None if reader.vacant(frame, place) => Place::Empty,
                None => Place::Untold,
            };
        }
        Some(team)
    }

    /// Who the `area` at `place` names: as told before for the same ink, or as `tell`
    /// has it now.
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
