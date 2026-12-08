//! The tactical challenge ranking list (戦術対抗戦詳細 → 順位リスト): for each complete row
//! in sight, the player's rank (1..=100), identity (name plate and profile icon PNG for named
//! players, or `None` for anonymous `?` players), and exposed defense students (D1 striker plus
//! optional SP1/SP2 specials) with their confirmed normal star (yellow 1..=5) or unique weapon
//! star (blue 1..=4).
//!
//! Every part is read right or rejected: mid-transition star blinks and ambiguous frames return
//! `None` rather than guessing, and multiple frames are combined by `RankingSession` so yellow
//! and blue stars observed on different frames merge without inventing unobserved values.

use std::collections::BTreeMap;

use image::{
    GrayImage, ImageFormat, Luma, Rgb, RgbImage,
    imageops::{self, FilterType},
};

use crate::{
    Squad,
    history::{
        Area, FaceQuery, ICON_SIZE, INKED, LIKE, Plate, Reader, Sheet, UNLIKE, blue, clear,
        clear_zncc, distance, ink, likeness, plate, shape,
    },
    list,
    opponent::{CARD_ROWS, CARD_SIDE},
};

/// Modal title "戦術対抗戦詳細", measured on a 2370×1333 screen.
pub(crate) const TITLE: Area = (980.0, 162.0, 1388.0, 234.0);
/// Left tab label "順位リスト".
pub(crate) const TAB: Area = (558.0, 288.0, 788.0, 348.0);
/// Left tab background sample strip (pure white when "順位リスト" is active).
pub(crate) const TAB_LEFT_BG: Area = (260.0, 295.0, 500.0, 345.0);
/// Right tab background sample strip (light cyan when "報酬詳細" is inactive).
pub(crate) const TAB_RIGHT_BG: Area = (1250.0, 295.0, 1490.0, 345.0);
/// Tab header area tracked by GPU diff so tab switches trigger immediate re-inspection.
pub(crate) const TABS_AREA: Area = (240.0, 275.0, 2130.0, 355.0);

/// Sizes the title and tab shapes are compared at.
pub(crate) const TITLE_SIZE: (u32, u32) = (68, 12);
pub(crate) const TAB_SIZE: (u32, u32) = (46, 12);

/// Vertical viewport of the right-pane ranking scroll list, on the measured screen.
const SIGHT: (f32, f32) = (379.5, 1157.5);
/// Horizontal span of a ranking row card.
pub const ROW_ACROSS: (f32, f32) = (730.0, 2195.0);
/// Visible scroll list viewport for GPU diff and single-ROI readback.
pub(crate) const BAND: Area = (ROW_ACROSS.0, SIGHT.0, ROW_ACROSS.1, SIGHT.1);

/// Clean vertical probe columns inside the card (between rank digits and D1 card, clear of
/// sakura portrait frames and normal player names). A scanline is a gap between cards only when
/// all three columns show neutral container grey.
const ROW_XS: [f32; 3] = [1180.0, 1210.0, 1235.0];
/// Complete row card height and allowed rounding slack on the measured screen.
pub const ROW_TALL: f32 = 281.9;
const ROW_SLACK: f32 = 3.5;

/// Parts of a row relative to its top edge (`top`).
/// Center "?" circle of the player portrait, compared against `data/ranking-anonymous.png`.
const ICON: Area = (795.0, 52.0, 881.0, 138.0);
/// Full player portrait square cropped as PNG for named players only (never for anonymous).
const PROFILE_ICON: Area = (758.0, 24.0, 908.0, 174.0);
/// Stored profile icon square dimensions (resolution-independent).
pub const PROFILE_ICON_SIZE: u32 = 80;
/// Rank text area ("1位" .. "100位"), strictly right of sakura portrait frames.
const RANK_AREA: Area = (922.0, 60.0, 1110.0, 132.0);
/// Name line "Lv.90 <name>" / "Lv.90 匿名", aligned vertically with `history::NAME` (52 tall,
/// ink at dy 10..42) so `Plate::same` matches battle records and `Plate::hidden()` matches "匿名".
const NAME: Area = (756.0, 217.0, 1260.0, 269.0);

/// Student card geometry inside a row (D1 at slot 0, SP1 at slot 4, SP2 at slot 5).
const CARD_X0: f32 = 1320.2;
const CARD_STEP: f32 = 119.9;
const CARD_DY: f32 = 112.3;

/// Star badge box at the bottom-left of each student card, relative to row top.
const STAR_X0: f32 = 1261.0;
const STAR_STEP: f32 = 119.85;
const STAR_W: f32 = 27.0;
const STAR_DY0: f32 = 135.0;
const STAR_DY1: f32 = 159.5;
/// Inner digit box inside the star badge (relative to `(star_x, top)`), clear of the dark
/// student portrait outside the star corners.
const STAR_DIGIT_DX0: f32 = 8.5;
const STAR_DIGIT_DX1: f32 = 20.0;
const STAR_DIGIT_DY0: f32 = 140.5;
const STAR_DIGIT_DY1: f32 = 154.5;
/// Nominal width and height of the centroid-aligned star digit cut, and its template size.
const STAR_LETTER_WIDE: f32 = 11.5;
const STAR_LETTER_TALL: f32 = 13.5;
pub const STAR_DIGIT_SIZE: (u32, u32) = (10, 12);

/// Rank digit and "位" kanji geometry on the measured screen.
const RANK_TALL_RANGE: (f32, f32) = (46.0, 68.0);
const RANK_KANJI_STEP: f32 = 60.0;
const RANK_DIGIT_STEP: f32 = 36.2;
const RANK_SNAP: f32 = 5.0;
pub const RANK_LETTER_TALL: f32 = 62.0;
pub const RANK_DIGIT_WIDE: f32 = 38.0;
pub const RANK_KANJI_WIDE: f32 = 62.0;
pub const RANK_DIGIT_SIZE: (u32, u32) = (12, 18);
pub const RANK_KANJI_SIZE: (u32, u32) = (18, 18);
/// Minimum ZNCC correlation and margin for ranking digits and "位" across 1280..2370 wide
/// (measured across all 14 ranking fixtures: kanji >= 0.995, digits >= 0.997, margin >= 0.150).
const RANK_ZNCC_MIN: f32 = 0.85;
const RANK_ZNCC_MARGIN: f32 = 0.08;
const STAR_DIGIT_NEAR: f32 = 34.0;
/// Minimum ZNCC verification gate and runner-up margin on L1-matched star badge digits,
/// blocking small-width false positives (e.g. Weapon3 misread as Weapon1 at 1280px with ZNCC 0.861).
const STAR_ZNCC_MIN: f32 = 0.90;
const STAR_ZNCC_MARGIN: f32 = 0.05;

/// Minimum colour share of a star badge to accept it as solid yellow or solid blue, and
/// maximum ratio of the opposite colour (allows slight bleed from gold D1 or blue SP borders
/// at smaller window widths while rejecting mid-transition faded frames, which measure <= 6%).
const STAR_YELLOW_MIN: f32 = 0.12;
const STAR_BLUE_MIN: f32 = 0.095;
const STAR_OTHER_RATIO: f32 = 0.30;

/// Whether a star badge shows normal yellow stars (1..=5) or blue unique weapon stars (1..=4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StarKind {
    Normal,
    Weapon,
}

/// A single-frame direct star badge observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StarBadge {
    pub kind: StarKind,
    pub value: u8,
}

/// An exposed defense student on a ranking row with directly observed star / unique weapon star.
/// Unobserved values remain `None` (never guessed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExposedUnit {
    pub student: i64,
    /// Normal star rating (1..=5), confirmed from a yellow star frame.
    pub star: Option<u8>,
    /// Unique weapon star rating (1..=4), confirmed from a blue star frame.
    pub weapon: Option<u8>,
}

impl ExposedUnit {
    /// Creates an exposed unit from a single-frame observation.
    pub fn from_single(student: i64, badge: Option<StarBadge>) -> Self {
        match badge {
            Some(StarBadge {
                kind: StarKind::Normal,
                value,
            }) => Self {
                student,
                star: Some(value),
                weapon: None,
            },
            Some(StarBadge {
                kind: StarKind::Weapon,
                value,
            }) => Self {
                student,
                star: None,
                weapon: Some(value),
            },
            None => Self {
                student,
                star: None,
                weapon: None,
            },
        }
    }

    /// Merges newly confirmed star/weapon observations from another frame of the same student.
    /// Existing confirmed values are preserved unless a fresh valid observation arrives.
    pub fn merge(&mut self, other: Self) -> bool {
        if self.student != other.student {
            return false;
        }
        let mut changed = false;
        if let Some(star) = other.star
            && self.star != Some(star)
        {
            self.star = Some(star);
            changed = true;
        }
        if let Some(weapon) = other.weapon
            && self.weapon != Some(weapon)
        {
            self.weapon = Some(weapon);
            changed = true;
        }
        changed
    }

    /// Whether all observable stars for this unit are confirmed: either both yellow star and
    /// blue unique weapon star have been seen, or a yellow star below 5 was seen (units below
    /// 5 stars have no unique weapon and never blink blue).
    pub fn stars_complete(self) -> bool {
        match (self.star, self.weapon) {
            (Some(s), _) if s < 5 => true,
            (Some(_), Some(_)) => true,
            _ => false,
        }
    }
}

/// What a single complete ranking row shows on one frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RankingRow {
    /// Rank in `1..=100`.
    pub rank: u32,
    /// Name plate for a named player, or `None` for an anonymous `?` player.
    pub plate: Option<Plate>,
    /// Cropped PNG bytes of a named player's profile icon, always `None` for anonymous rows.
    pub profile_icon: Option<Vec<u8>>,
    /// Exposed first striker (D1).
    pub d1: ExposedUnit,
    /// Exposed specials (canonicalized by ascending student id when both are read).
    pub sp1: Option<ExposedUnit>,
    pub sp2: Option<ExposedUnit>,
}

impl RankingRow {
    /// Whether two single-frame readings represent the same player and exposed lineup at the
    /// same rank (ignoring star blink state and minor profile icon jitter).
    pub fn same_entry(&self, other: &Self) -> bool {
        let same_plate = match (&self.plate, &other.plate) {
            (Some(a), Some(b)) => a.same(b),
            (None, None) => true,
            _ => false,
        };
        let same_sp = |a: Option<ExposedUnit>, b: Option<ExposedUnit>| match (a, b) {
            (Some(a), Some(b)) => a.student == b.student,
            (None, None) => true,
            _ => false,
        };
        self.rank == other.rank
            && same_plate
            && self.d1.student == other.d1.student
            && same_sp(self.sp1, other.sp1)
            && same_sp(self.sp2, other.sp2)
    }

    /// Merges star observations and optional SP readings from another frame of the same entry.
    /// Returns `true` if any field was newly populated or updated.
    pub fn merge(&mut self, other: &Self) -> bool {
        let mut changed = self.d1.merge(other.d1);
        match (&mut self.sp1, other.sp1) {
            (Some(a), Some(b)) if a.student == b.student => changed |= a.merge(b),
            (None, Some(b)) => {
                self.sp1 = Some(b);
                changed = true;
            }
            _ => {}
        }
        match (&mut self.sp2, other.sp2) {
            (Some(a), Some(b)) if a.student == b.student => changed |= a.merge(b),
            (None, Some(b)) => {
                self.sp2 = Some(b);
                changed = true;
            }
            _ => {}
        }
        if self.plate.is_some() && self.profile_icon.is_none() && other.profile_icon.is_some() {
            self.profile_icon = other.profile_icon.clone();
            changed = true;
        }
        changed
    }

    /// Whether D1 and any read specials have all observable stars confirmed.
    pub fn stars_complete(&self) -> bool {
        self.d1.stars_complete()
            && self.sp1.is_none_or(ExposedUnit::stars_complete)
            && self.sp2.is_none_or(ExposedUnit::stars_complete)
    }
}

/// A complete ranking row in full sight: its top on the measured screen, and what it reads.
#[derive(Debug, Clone, PartialEq)]
pub struct ShownRow {
    pub top: f32,
    pub row: Option<RankingRow>,
}

/// Overlay status for a visible ranking row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowStatus {
    /// Not yet confirmed/recorded in the current session.
    Unread,
    /// Recorded, still waiting for yellow or blue star confirmation on an exposed student.
    WaitingStar,
    /// Recorded with all observable stars confirmed.
    Complete,
}

/// Tracks multi-frame star merging and scroll progress across one visit to the ranking screen.
#[derive(Debug, Default)]
pub struct RankingTracker {
    /// Last frame's raw readings by rank, used to require two consistent frames before first
    /// confirmation of a rank in the current session.
    pending: BTreeMap<u32, RankingRow>,
    /// Confirmed entries in the current session, keyed by rank `1..=100`.
    confirmed: BTreeMap<u32, RankingRow>,
}

/// Result of feeding one frame of visible ranking rows into `RankingTracker`.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackStep {
    /// Ranks newly confirmed or updated with new star/weapon/SP data on this frame.
    pub updated: Vec<RankingRow>,
    /// Per-visible-row `(top, status)` for the Tactical HUD overlay.
    pub visible: Vec<(f32, RowStatus)>,
    /// Total distinct ranks confirmed in this session (0..=100).
    pub observed_count: u8,
}

impl RankingTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Resets session state when leaving the ranking screen.
    pub fn reset(&mut self) {
        self.pending.clear();
        self.confirmed.clear();
    }

    /// Number of distinct ranks confirmed in the current session.
    pub fn observed_count(&self) -> u8 {
        self.confirmed.len().min(100) as u8
    }

    /// Confirmed entry for `rank`, if observed in the current session.
    pub fn entry(&self, rank: u32) -> Option<&RankingRow> {
        self.confirmed.get(&rank)
    }

    /// Whether every currently visible readable row is already confirmed with complete stars.
    pub fn all_visible_complete(&self, rows: &[ShownRow]) -> bool {
        !rows.is_empty()
            && rows.iter().all(|shown| {
                shown.row.as_ref().is_some_and(|row| {
                    self.confirmed
                        .get(&row.rank)
                        .is_some_and(|c| c.same_entry(row) && c.stars_complete())
                })
            })
    }

    /// Processes one frame of visible ranking rows, confirming entries after 2 consistent
    /// frames and merging yellow/blue star observations across frames.
    pub fn see(&mut self, rows: &[ShownRow]) -> TrackStep {
        let mut updated = Vec::new();
        let mut visible = Vec::with_capacity(rows.len());

        for shown in rows {
            let Some(row) = &shown.row else {
                visible.push((shown.top, RowStatus::Unread));
                continue;
            };
            if let Some(existing) = self.confirmed.get_mut(&row.rank) {
                if existing.same_entry(row) {
                    if existing.merge(row) {
                        updated.push(existing.clone());
                    }
                    let st = if existing.stars_complete() {
                        RowStatus::Complete
                    } else {
                        RowStatus::WaitingStar
                    };
                    visible.push((shown.top, st));
                } else {
                    // Rank changed holder live: require 2 frames to confirm replacement.
                    if let Some(prev) = self.pending.get_mut(&row.rank)
                        && prev.same_entry(row)
                    {
                        prev.merge(row);
                        let confirmed = prev.clone();
                        self.pending.remove(&row.rank);
                        let st = if confirmed.stars_complete() {
                            RowStatus::Complete
                        } else {
                            RowStatus::WaitingStar
                        };
                        self.confirmed.insert(row.rank, confirmed.clone());
                        updated.push(confirmed);
                        visible.push((shown.top, st));
                    } else {
                        self.pending.insert(row.rank, row.clone());
                        visible.push((shown.top, RowStatus::Unread));
                    }
                }
            } else if let Some(prev) = self.pending.get_mut(&row.rank)
                && prev.same_entry(row)
            {
                prev.merge(row);
                let confirmed = prev.clone();
                self.pending.remove(&row.rank);
                let st = if confirmed.stars_complete() {
                    RowStatus::Complete
                } else {
                    RowStatus::WaitingStar
                };
                self.confirmed.insert(row.rank, confirmed.clone());
                updated.push(confirmed);
                visible.push((shown.top, st));
            } else {
                self.pending.insert(row.rank, row.clone());
                visible.push((shown.top, RowStatus::Unread));
            }
        }

        TrackStep {
            updated,
            visible,
            observed_count: self.observed_count(),
        }
    }
}

/// Shifts a row-relative area down by `top`.
fn part((left, up, right, down): Area, top: f32) -> Area {
    (left, top + up, right, top + down)
}

/// Whether a pixel is the neutral grey of the scroll container gap between ranking cards.
fn is_gap_pixel(pixel: &Rgb<u8>) -> bool {
    let [r, g, b] = pixel.0;
    let mn = r.min(g).min(b);
    let mx = r.max(g).max(b);
    mn >= 155 && mx <= 212 && mx - mn <= 12
}

/// Whether the left tab ("順位リスト") is active (white bg) and the right tab ("報酬詳細") is
/// inactive (light cyan bg).
pub(crate) fn tabs_active(left_bg: &RgbImage, right_bg: &RgbImage) -> bool {
    let white_share = left_bg
        .pixels()
        .filter(|p| {
            let [r, g, b] = p.0;
            r.min(g).min(b) >= 240 && b.abs_diff(r) <= 12
        })
        .count() as f32
        / (left_bg.width() * left_bg.height()).max(1) as f32;
    let cyan_share = right_bg
        .pixels()
        .filter(|p| {
            let [r, _g, b] = p.0;
            b >= 200 && i32::from(b) - i32::from(r) >= 40
        })
        .count() as f32
        / (right_bg.width() * right_bg.height()).max(1) as f32;
    white_share >= 0.90 && cyan_share >= 0.90
}

/// The shape of the modal title "戦術対抗戦詳細", for `make_refs` and the reader.
pub fn title_shape(frame: &RgbImage) -> Option<GrayImage> {
    let sheet = Sheet::of(frame)?;
    Some(shape(&sheet.crop(TITLE, 0.0)?, ink, TITLE_SIZE))
}

/// The shape of the active tab label "順位リスト", for `make_refs` and the reader.
pub fn tab_shape(frame: &RgbImage) -> Option<GrayImage> {
    let sheet = Sheet::of(frame)?;
    Some(shape(&sheet.crop(TAB, 0.0)?, ink, TAB_SIZE))
}

/// The shape of the anonymous "?" icon inside a ranking row at `top`, for `make_refs`.
pub fn anonymous_icon_shape(frame: &RgbImage, top: f32) -> Option<GrayImage> {
    let sheet = Sheet::of(frame)?;
    Some(shape(&sheet.crop(part(ICON, top), 0.0)?, blue, ICON_SIZE))
}

/// Detects the measured-screen `top` coordinates of every complete ranking row in full sight.
fn detect_tops(gap_flags: &[bool], tall: f32, slack: f32) -> Vec<f32> {
    let mut found = Vec::new();
    let mut start = None;
    for at in 0..=gap_flags.len() {
        let in_card = at < gap_flags.len() && !gap_flags[at];
        match (start, in_card) {
            (None, true) => start = Some(at),
            (Some(from), false) => {
                if ((at - from) as f32 - tall).abs() <= slack {
                    found.push(if from == 0 {
                        at as f32 - tall
                    } else {
                        from as f32
                    });
                }
                start = None;
            }
            _ => {}
        }
    }
    found
}

/// Rank text line cropped from a row, with its inked horizontal/vertical span.
struct RankLine {
    ink: GrayImage,
    across: (u32, u32),
    down: (u32, u32),
    scale: f32,
}

impl RankLine {
    fn from_area(area: &RgbImage, scale: f32) -> Option<Self> {
        let ink_img = GrayImage::from_fn(area.width(), area.height(), |x, y| {
            Luma([ink(area.get_pixel(x, y))])
        });
        Self::from_ink(ink_img, scale)
    }

    fn from_ink(ink: GrayImage, scale: f32) -> Option<Self> {
        let inked = |x: u32, y: u32| ink.get_pixel(x, y).0[0] >= INKED;
        let col = |x: &u32| (0..ink.height()).any(|y| inked(*x, y));
        let row = |y: &u32| (0..ink.width()).any(|x| inked(x, *y));
        let across = (
            (0..ink.width()).find(col)?,
            (0..ink.width()).rfind(col)? + 1,
        );
        let down = (
            (0..ink.height()).find(row)?,
            (0..ink.height()).rfind(row)? + 1,
        );
        let tall = (down.1 - down.0) as f32 / scale;
        (RANK_TALL_RANGE.0..=RANK_TALL_RANGE.1)
            .contains(&tall)
            .then_some(Self {
                ink,
                across,
                down,
                scale,
            })
    }

    /// Finds the least inked column near `at` within `RANK_SNAP`.
    fn parting(&self, at: f32) -> u32 {
        let (at, reach) = (at.round() as i64, (RANK_SNAP * self.scale).ceil() as i64);
        let col_ink = |x: &i64| -> u32 {
            (self.down.0..self.down.1)
                .map(|y| u32::from(self.ink.get_pixel(*x as u32, y).0[0]))
                .sum()
        };
        (at - reach..=at + reach)
            .filter(|x| (i64::from(self.across.0)..i64::from(self.across.1)).contains(x))
            .min_by_key(|x| (col_ink(x), (x - at).abs()))
            .map_or(self.across.0, |x| x as u32)
    }

    /// Cuts the rightmost "位" kanji and the 1..=3 digits preceding it.
    fn cut_parts(&self) -> Option<(Vec<GrayImage>, GrayImage)> {
        let end = self.across.1 as f32;
        let kanji_start = self.parting(end - RANK_KANJI_STEP * self.scale);
        let kanji = cut_letter(
            &self.ink,
            (kanji_start, self.across.1),
            RANK_KANJI_WIDE,
            RANK_LETTER_TALL,
            self.scale,
            RANK_KANJI_SIZE,
        )?;
        let room = kanji_start.checked_sub(self.across.0)? as f32 / self.scale;
        let digit_bounds = if (RANK_DIGIT_STEP * 0.25..=RANK_DIGIT_STEP * 1.45).contains(&room) {
            vec![self.across.0, kanji_start]
        } else if room <= RANK_DIGIT_STEP * 2.45 {
            let mid = self.parting(kanji_start as f32 - RANK_DIGIT_STEP * self.scale);
            vec![self.across.0, mid, kanji_start]
        } else if room <= RANK_DIGIT_STEP * 3.45 {
            let p2 = self.parting(kanji_start as f32 - RANK_DIGIT_STEP * self.scale);
            let p1 = self.parting(p2 as f32 - RANK_DIGIT_STEP * self.scale);
            vec![self.across.0, p1, p2, kanji_start]
        } else {
            return None;
        };
        let digits: Option<Vec<GrayImage>> = digit_bounds
            .windows(2)
            .map(|pair| {
                cut_letter(
                    &self.ink,
                    (pair[0], pair[1]),
                    RANK_DIGIT_WIDE,
                    RANK_LETTER_TALL,
                    self.scale,
                    RANK_DIGIT_SIZE,
                )
            })
            .collect();
        Some((digits?, kanji))
    }
}

/// Sub-pixel shift offsets (in measured pixels) about the digit's centroid, compensating for
/// discrete crop quantization at smaller window widths (analogous to `history::ABOUT`).
const STAR_MICRO: [(f32, f32); 5] = [(0.0, 0.0), (-0.5, 0.0), (0.5, 0.0), (0.0, -0.5), (0.0, 0.5)];

/// Centroid-aligned sub-pixel letter cut shifted by `(dx, dy)` measured px.
fn cut_letter_shifted(
    ink: &GrayImage,
    (from, to): (u32, u32),
    wide: f32,
    tall: f32,
    scale: f32,
    size: (u32, u32),
    (dx, dy): (f32, f32),
) -> Option<GrayImage> {
    const FINE: u32 = 3;
    let (from, to) = (from.min(ink.width()), to.min(ink.width()));
    if from >= to {
        return None;
    }
    let (mut weight, mut across, mut down) = (0.0f32, 0.0f32, 0.0f32);
    for y in 0..ink.height() {
        for x in from..to {
            let v = f32::from(ink.get_pixel(x, y).0[0]);
            weight += v;
            across += v * (x as f32 + 0.5);
            down += v * (y as f32 + 0.5);
        }
    }
    if weight <= 0.0 {
        return None;
    }
    let (w, h) = (wide * scale, tall * scale);
    let (left, top) = (
        across / weight - w / 2.0 + dx * scale,
        down / weight - h / 2.0 + dy * scale,
    );
    let at = |x: f32, y: f32| -> f32 {
        let (x, y) = (x - 0.5, y - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let px = |x: f32, y: f32| {
            let inside = x >= from as f32 && x < to as f32 && y >= 0.0 && y < ink.height() as f32;
            if inside {
                f32::from(ink.get_pixel(x as u32, y as u32).0[0])
            } else {
                0.0
            }
        };
        let (fx, fy) = (x - x0, y - y0);
        px(x0, y0) * (1.0 - fx) * (1.0 - fy)
            + px(x0 + 1.0, y0) * fx * (1.0 - fy)
            + px(x0, y0 + 1.0) * (1.0 - fx) * fy
            + px(x0 + 1.0, y0 + 1.0) * fx * fy
    };
    Some(GrayImage::from_fn(size.0, size.1, |x, y| {
        let mut sum = 0.0;
        for fy in 0..FINE {
            for fx in 0..FINE {
                let part = |pixel: u32, fine: u32, all: u32, len: f32| {
                    (pixel as f32 + (fine as f32 + 0.5) / FINE as f32) / all as f32 * len
                };
                sum += at(left + part(x, fx, size.0, w), top + part(y, fy, size.1, h));
            }
        }
        Luma([(sum / (FINE * FINE) as f32).round().clamp(0.0, 255.0) as u8])
    }))
}

/// Centroid-aligned sub-pixel letter cut (same method as `list::letter`, generalized for height).
fn cut_letter(
    ink: &GrayImage,
    span: (u32, u32),
    wide: f32,
    tall: f32,
    scale: f32,
    size: (u32, u32),
) -> Option<GrayImage> {
    cut_letter_shifted(ink, span, wide, tall, scale, size, (0.0, 0.0))
}

/// Extracts the rank digits and trailing "位" kanji from a row at `top`, for `make_refs`.
pub fn rank_letters(frame: &RgbImage, top: f32) -> Option<(Vec<GrayImage>, GrayImage)> {
    let sheet = Sheet::of(frame)?;
    let area = sheet.crop(part(RANK_AREA, top), 0.0)?;
    RankLine::from_area(&area, sheet.scale)?.cut_parts()
}

/// Star badge area for exposed card slot `slot` (`0` = D1, `4` = SP1, `5` = SP2).
fn star_area(top: f32, slot: usize) -> Area {
    let x0 = STAR_X0 + slot as f32 * STAR_STEP;
    (x0, top + STAR_DY0, x0 + STAR_W, top + STAR_DY1)
}

/// Star digit sub-area for exposed card slot `slot`, shifted by `(dx, dy)` measured px.
fn star_digit_area(top: f32, slot: usize, dx: f32, dy: f32) -> Area {
    let x0 = STAR_X0 + slot as f32 * STAR_STEP;
    (
        x0 + STAR_DIGIT_DX0 + dx,
        top + STAR_DIGIT_DY0 + dy,
        x0 + STAR_DIGIT_DX1 + dx,
        top + STAR_DIGIT_DY1 + dy,
    )
}

/// Classifies the star badge colour as solid yellow (`Normal`) or solid blue (`Weapon`),
/// rejecting mid-transition faded frames as `None`.
fn classify_star_kind(badge: &RgbImage) -> Option<StarKind> {
    let total = (badge.width() * badge.height()).max(1) as f32;
    let mut yel = 0u32;
    let mut blu = 0u32;
    for pixel in badge.pixels() {
        let [r, g, b] = pixel.0.map(i32::from);
        if r > 190 && g > 120 && b < 105 && r - b > 90 {
            yel += 1;
        }
        if b > 170 && g > 105 && r < 130 && b - r > 60 {
            blu += 1;
        }
    }
    let yel_share = yel as f32 / total;
    let blu_share = blu as f32 / total;
    if yel_share >= STAR_YELLOW_MIN && blu_share <= yel_share * STAR_OTHER_RATIO {
        Some(StarKind::Normal)
    } else if blu_share >= STAR_BLUE_MIN && yel_share <= blu_share * STAR_OTHER_RATIO {
        Some(StarKind::Weapon)
    } else {
        None
    }
}

fn normalize_peak(mut cut: GrayImage) -> Option<GrayImage> {
    let peak = cut.iter().copied().max().unwrap_or(0);
    if peak < 128 {
        return None;
    }
    if peak < 255 {
        let k = 255.0 / f32::from(peak);
        for px in cut.iter_mut() {
            *px = (f32::from(*px) * k).round().min(255.0) as u8;
        }
    }
    Some(cut)
}

/// Masked dark-ink image of a star digit crop, clearing the concave upper corners outside the
/// 5-pointed star so dark student portraits behind the badge do not affect centroid or distance.
fn star_digit_ink(digit_rgb: &RgbImage) -> GrayImage {
    let (w, h) = digit_rgb.dimensions();
    GrayImage::from_fn(w, h, |x, y| {
        let nx = (x as f32 + 0.5) / w.max(1) as f32;
        let ny = (y as f32 + 0.5) / h.max(1) as f32;
        let outside_top_left = nx + ny * 1.4 < 0.34;
        let outside_top_right = (1.0 - nx) + ny * 1.4 < 0.34;
        if outside_top_left || outside_top_right {
            Luma([0])
        } else {
            Luma([ink(digit_rgb.get_pixel(x, y))])
        }
    })
}

/// Centroid-aligned star digit cuts (nominal plus sub-pixel micro-shifts) for matching.
fn cut_star_digits(digit_rgb: &RgbImage, scale: f32) -> Option<Vec<GrayImage>> {
    let ink_img = star_digit_ink(digit_rgb);
    let mut cuts = Vec::with_capacity(STAR_MICRO.len());
    for off in STAR_MICRO {
        if let Some(cut) = cut_letter_shifted(
            &ink_img,
            (0, ink_img.width()),
            STAR_LETTER_WIDE,
            STAR_LETTER_TALL,
            scale,
            STAR_DIGIT_SIZE,
            off,
        ) && let Some(norm) = normalize_peak(cut)
        {
            cuts.push(norm);
        }
    }
    (!cuts.is_empty()).then_some(cuts)
}

/// Extracts the star kind and centroid-aligned digit cell for `make_refs`.
pub fn star_digit_cell(frame: &RgbImage, top: f32, slot: usize) -> Option<(StarKind, GrayImage)> {
    let sheet = Sheet::of(frame)?;
    let kind = classify_star_kind(&sheet.crop(star_area(top, slot), 0.0)?)?;
    let digit_rgb = sheet.crop(star_digit_area(top, slot, 0.0, 0.0), 0.0)?;
    let ink_img = star_digit_ink(&digit_rgb);
    let cut = cut_letter(
        &ink_img,
        (0, ink_img.width()),
        STAR_LETTER_WIDE,
        STAR_LETTER_TALL,
        sheet.scale,
        STAR_DIGIT_SIZE,
    )?;
    Some((kind, normalize_peak(cut)?))
}

/// Encodes a cropped named-player profile icon into normalized `PROFILE_ICON_SIZE` PNG bytes.
fn encode_profile_icon(crop: &RgbImage) -> Option<Vec<u8>> {
    let resized = imageops::resize(
        crop,
        PROFILE_ICON_SIZE,
        PROFILE_ICON_SIZE,
        FilterType::Triangle,
    );
    let mut png = Vec::new();
    resized
        .write_to(&mut std::io::Cursor::new(&mut png), ImageFormat::Png)
        .ok()?;
    Some(png)
}

/// Compares two profile icon PNGs to check whether the player changed their icon.
/// Returns `true` when the icons depict the same portrait (allowing slight scaling jitter).
pub fn profile_icons_similar(a_png: &[u8], b_png: &[u8]) -> bool {
    if a_png == b_png {
        return true;
    }
    let (Ok(a), Ok(b)) = (
        image::load_from_memory(a_png),
        image::load_from_memory(b_png),
    ) else {
        return false;
    };
    let (a, b) = (a.to_rgb8(), b.to_rgb8());
    if a.dimensions() != b.dimensions() || a.is_empty() {
        return false;
    }
    let sum: u64 = a
        .as_raw()
        .iter()
        .zip(b.as_raw())
        .map(|(&x, &y)| u64::from(x.abs_diff(y)))
        .sum();
    let mean = sum as f32 / a.as_raw().len() as f32;
    mean <= 12.0
}

/// Ensures `list::letter` remains linked only where needed; re-export constants for `make_refs`.
pub const _LIST_ANCHOR: (u32, u32) = list::DIGIT_SIZE;

impl Reader {
    /// Checks whether a frame shows the ranking list tab ("戦術対抗戦詳細" + active "順位リスト").
    pub fn ranking_titled(&self, frame: &RgbImage) -> bool {
        let Some(sheet) = Sheet::of(frame) else {
            return false;
        };
        let (Some(title), Some(tab), Some(left_bg), Some(right_bg)) = (
            sheet.crop(TITLE, 0.0),
            sheet.crop(TAB, 0.0),
            sheet.crop(TAB_LEFT_BG, 0.0),
            sheet.crop(TAB_RIGHT_BG, 0.0),
        ) else {
            return false;
        };
        likeness(&shape(&title, ink, TITLE_SIZE), &self.ranking_title) >= LIKE
            && likeness(&shape(&tab, ink, TAB_SIZE), &self.ranking_tab) >= LIKE
            && tabs_active(&left_bg, &right_bg)
    }

    /// Reads all complete ranking rows in full sight on a frame, or `None` for any other screen
    /// (including the "報酬詳細" tab).
    pub fn ranking(&self, frame: &RgbImage) -> Option<Vec<ShownRow>> {
        if !self.ranking_titled(frame) {
            return None;
        }
        let sheet = Sheet::of(frame)?;
        let tops = self.ranking_tops_cpu(&sheet)?;
        let rows = tops
            .into_iter()
            .map(|top| ShownRow {
                top,
                row: self.ranking_row_cpu(&sheet, top),
            })
            .collect();
        Some(rows)
    }

    fn ranking_tops_cpu(&self, sheet: &Sheet<'_>) -> Option<Vec<f32>> {
        let (_, y0) = sheet.spot((ROW_XS[0], SIGHT.0));
        let (_, y1) = sheet.spot((ROW_XS[0], SIGHT.1));
        let (y0, y1) = (y0.round() as u32, y1.round() as u32);
        if y1 > sheet.frame.height() || y1 <= y0 {
            return None;
        }
        let xs: [u32; 3] = ROW_XS.map(|mx| sheet.spot((mx, SIGHT.0)).0.round() as u32);
        if xs.iter().any(|&x| x >= sheet.frame.width()) {
            return None;
        }
        let gaps: Vec<bool> = (y0..y1)
            .map(|y| {
                xs.iter()
                    .all(|&x| is_gap_pixel(sheet.frame.get_pixel(x, y)))
            })
            .collect();
        Some(
            detect_tops(&gaps, ROW_TALL * sheet.scale, ROW_SLACK * sheet.scale)
                .into_iter()
                .map(|row| SIGHT.0 + row / sheet.scale)
                .collect(),
        )
    }

    fn read_rank(&self, line: &RankLine) -> Option<u32> {
        let has_ink = |cell: &GrayImage| cell.iter().copied().max().unwrap_or(0) >= INKED;
        let (digits, kanji) = line.cut_parts()?;
        let kz = likeness(&kanji, &self.ranking_kanji);
        if !has_ink(&kanji) || !kz.is_finite() || kz < RANK_ZNCC_MIN {
            return None;
        }
        let mut value = 0u32;
        for (idx, cell) in digits.iter().enumerate() {
            if !has_ink(cell) {
                return None;
            }
            let d = clear_zncc(
                self.ranking_digits.iter().map(|r| likeness(cell, r)),
                RANK_ZNCC_MIN,
                RANK_ZNCC_MARGIN,
            )? as u32;
            if idx == 0 && d == 0 {
                return None;
            }
            value = value * 10 + d;
        }
        (1..=100).contains(&value).then_some(value)
    }

    fn read_star_badge_cpu(&self, sheet: &Sheet<'_>, top: f32, slot: usize) -> Option<StarBadge> {
        let kind = classify_star_kind(&sheet.crop(star_area(top, slot), 0.0)?)?;
        let digit_rgb = sheet.crop(star_digit_area(top, slot, 0.0, 0.0), 0.0)?;
        let cuts = cut_star_digits(&digit_rgb, sheet.scale)?;
        self.match_star_digits(kind, &cuts)
    }

    fn match_star_digits(&self, kind: StarKind, cuts: &[GrayImage]) -> Option<StarBadge> {
        let limit = match kind {
            StarKind::Normal => 5,
            StarKind::Weapon => 4,
        };
        let candidates = self.ranking_stars.get(..limit)?;
        let matched = clear(
            candidates.iter().map(|tmpl| {
                cuts.iter()
                    .map(|cut| distance(cut, tmpl))
                    .fold(f32::MAX, f32::min)
            }),
            STAR_DIGIT_NEAR,
        )?;
        let zncc_matched = clear_zncc(
            candidates.iter().map(|tmpl| {
                cuts.iter()
                    .map(|cut| likeness(cut, tmpl))
                    .fold(f32::NEG_INFINITY, f32::max)
            }),
            STAR_ZNCC_MIN,
            STAR_ZNCC_MARGIN,
        )?;
        if zncc_matched != matched {
            return None;
        }
        let value = (matched + 1) as u8;
        Some(StarBadge { kind, value })
    }

    fn ranking_row_cpu(&self, sheet: &Sheet<'_>, top: f32) -> Option<RankingRow> {
        let rank_area = sheet.crop(part(RANK_AREA, top), 0.0)?;
        let rank = self.read_rank(&RankLine::from_area(&rank_area, sheet.scale)?)?;

        let icon = shape(&sheet.crop(part(ICON, top), 0.0)?, blue, ICON_SIZE);
        let hidden = likeness(&icon, &self.ranking_anonymous);
        let (plate_opt, profile_icon) = if hidden >= LIKE {
            // Anonymous "?": never extract or save profile icon.
            (None, None)
        } else if hidden <= UNLIKE {
            let name_plate = plate(&sheet.crop(part(NAME, top), 0.0)?, sheet.scale)?;
            if name_plate.hidden() {
                return None;
            }
            let portrait = sheet.crop(part(PROFILE_ICON, top), 0.0)?;
            (Some(name_plate), encode_profile_icon(&portrait))
        } else {
            return None;
        };

        let query = |slot: usize, squad: Squad| FaceQuery {
            middle: (CARD_X0 + slot as f32 * CARD_STEP, top + CARD_DY),
            side: CARD_SIDE,
            rows: CARD_ROWS,
            squad,
        };
        let queries = [
            query(0, Squad::Main),
            query(4, Squad::Support),
            query(5, Squad::Support),
        ];
        let matched = self.faces_cpu(sheet, &queries);
        let d1_id = matched[0]?;
        let d1 = ExposedUnit::from_single(d1_id, self.read_star_badge_cpu(sheet, top, 0));

        let mut sp1 = matched[1]
            .map(|id| ExposedUnit::from_single(id, self.read_star_badge_cpu(sheet, top, 4)));
        let mut sp2 = matched[2]
            .map(|id| ExposedUnit::from_single(id, self.read_star_badge_cpu(sheet, top, 5)));
        if let (Some(a), Some(b)) = (sp1, sp2)
            && a.student > b.student
        {
            sp1 = Some(b);
            sp2 = Some(a);
        }

        Some(RankingRow {
            rank,
            plate: plate_opt,
            profile_icon,
            d1,
            sp1,
            sp2,
        })
    }

    /// Reads the ranking screen directly from a GPU-resident frame.
    #[cfg(windows)]
    pub fn ranking_gpu(&self, gpu: &mut crate::gpu::GpuEngine) -> Option<Vec<ShownRow>> {
        let areas = gpu.crop_areas_opt(&[
            (TITLE, 0.0),
            (TAB, 0.0),
            (TAB_LEFT_BG, 0.0),
            (TAB_RIGHT_BG, 0.0),
        ]);
        let (Some(title), Some(tab), Some(left_bg), Some(right_bg)) =
            (&areas[0], &areas[1], &areas[2], &areas[3])
        else {
            return None;
        };
        if likeness(&shape(title, ink, TITLE_SIZE), &self.ranking_title) < LIKE
            || likeness(&shape(tab, ink, TAB_SIZE), &self.ranking_tab) < LIKE
            || !tabs_active(left_bg, right_bg)
        {
            return None;
        }
        self.ranking_gpu_body(gpu)
    }

    /// Reads visible ranking rows from a GPU-resident frame assuming the modal title and
    /// active "順位リスト" tab were already matched.
    #[cfg(windows)]
    pub(crate) fn ranking_gpu_body(
        &self,
        gpu: &mut crate::gpu::GpuEngine,
    ) -> Option<Vec<ShownRow>> {
        let size = gpu.frame_dimensions()?;
        let scale = gpu.frame_scale()?;
        let (left, top) = crate::history::spot(size, scale, (BAND.0, BAND.1));
        let (right, bottom) = crate::history::spot(size, scale, (BAND.2, BAND.3));
        let bx0 = (left.floor().max(0.0) as u32).min(size.0);
        let by0 = (top.floor().max(0.0) as u32).min(size.1);
        let bx1 = (right.ceil().max(0.0) as u32).min(size.0);
        let by1 = (bottom.ceil().max(0.0) as u32).min(size.1);
        if bx1 <= bx0 || by1 <= by0 {
            return None;
        }

        // Map the ranking scroll band once to detect rows and crop rank/icon/name/star ROIs.
        let raw_rows: Vec<(f32, Option<GpuRowParts>)> = gpu
            .with_mapped_roi((bx0, by0, bx1 - bx0, by1 - by0), |mapped| {
                let rect = |(l, t, r, b): Area| -> Option<(u32, u32, u32, u32)> {
                    let (x0, y0) = crate::history::spot(size, scale, (l, t));
                    let (x1, y1) = crate::history::spot(size, scale, (r, b));
                    let (x0, y0, x1, y1) = (x0.round(), y0.round(), x1.round(), y1.round());
                    if x0 < 0.0
                        || y0 < 0.0
                        || x1 > size.0 as f32
                        || y1 > size.1 as f32
                        || x1 <= x0
                        || y1 <= y0
                    {
                        return None;
                    }
                    let (x0, y0, x1, y1) = (x0 as u32, y0 as u32, x1 as u32, y1 as u32);
                    if x0 < bx0
                        || y0 < by0
                        || x1 > bx0 + mapped.width()
                        || y1 > by0 + mapped.height()
                    {
                        return None;
                    }
                    Some((x0 - bx0, y0 - by0, x1 - x0, y1 - y0))
                };

                let (_, sy0) = crate::history::spot(size, scale, (ROW_XS[0], SIGHT.0));
                let (_, sy1) = crate::history::spot(size, scale, (ROW_XS[0], SIGHT.1));
                let (sy0, sy1) = (sy0.round() as u32, sy1.round() as u32);
                if sy1 > size.1 || sy1 <= sy0 || sy0 < by0 || sy1 > by0 + mapped.height() {
                    return None;
                }
                let xs: [u32; 3] = ROW_XS
                    .map(|mx| crate::history::spot(size, scale, (mx, SIGHT.0)).0.round() as u32);
                if xs.iter().any(|&x| x < bx0 || x >= bx0 + mapped.width()) {
                    return None;
                }
                let gaps: Vec<bool> = (sy0 - by0..sy1 - by0)
                    .map(|ry| {
                        xs.iter()
                            .all(|&x| is_gap_pixel(&Rgb(mapped.rgb(x - bx0, ry))))
                    })
                    .collect();
                let tops: Vec<f32> = detect_tops(&gaps, ROW_TALL * scale, ROW_SLACK * scale)
                    .into_iter()
                    .map(|row| SIGHT.0 + row / scale)
                    .collect();

                let mut parsed = Vec::with_capacity(tops.len());
                for rtop in tops {
                    let parts = (|| -> Option<GpuRowParts> {
                        let rank_rgb = mapped.crop_rgb(rect(part(RANK_AREA, rtop))?)?;
                        let rank = self.read_rank(&RankLine::from_area(&rank_rgb, scale)?)?;

                        let icon_rgb = mapped.crop_rgb(rect(part(ICON, rtop))?)?;
                        let hidden =
                            likeness(&shape(&icon_rgb, blue, ICON_SIZE), &self.ranking_anonymous);
                        let (plate_opt, profile_icon) = if hidden >= LIKE {
                            (None, None)
                        } else if hidden <= UNLIKE {
                            let name_rgb = mapped.crop_rgb(rect(part(NAME, rtop))?)?;
                            let name_plate = plate(&name_rgb, scale)?;
                            if name_plate.hidden() {
                                return None;
                            }
                            let portrait = mapped.crop_rgb(rect(part(PROFILE_ICON, rtop))?)?;
                            (Some(name_plate), encode_profile_icon(&portrait))
                        } else {
                            return None;
                        };

                        let read_star = |slot: usize| -> Option<StarBadge> {
                            let badge = mapped.crop_rgb(rect(star_area(rtop, slot))?)?;
                            let kind = classify_star_kind(&badge)?;
                            let digit_rgb =
                                mapped.crop_rgb(rect(star_digit_area(rtop, slot, 0.0, 0.0))?)?;
                            let cuts = cut_star_digits(&digit_rgb, scale)?;
                            self.match_star_digits(kind, &cuts)
                        };

                        Some(GpuRowParts {
                            rank,
                            plate: plate_opt,
                            profile_icon,
                            stars: [read_star(0), read_star(4), read_star(5)],
                        })
                    })();
                    parsed.push((rtop, parts));
                }
                Some(parsed)
            })
            .ok()??;

        // Batch all face queries across all parsed rows into ONE GPU face match dispatch.
        let mut queries = Vec::with_capacity(raw_rows.len() * 3);
        let mut query_rows = Vec::with_capacity(raw_rows.len());
        for (idx, (rtop, parts)) in raw_rows.iter().enumerate() {
            if parts.is_some() {
                query_rows.push(idx);
                for (slot, squad) in [(0, Squad::Main), (4, Squad::Support), (5, Squad::Support)] {
                    queries.push(FaceQuery {
                        middle: (CARD_X0 + slot as f32 * CARD_STEP, rtop + CARD_DY),
                        side: CARD_SIDE,
                        rows: CARD_ROWS,
                        squad,
                    });
                }
            }
        }
        let matched = if queries.is_empty() {
            Vec::new()
        } else {
            self.faces_gpu(gpu, &queries)?
        };
        let mut face_iter = matched.as_chunks::<3>().0.iter();
        let mut shown = Vec::with_capacity(raw_rows.len());
        for (rtop, parts) in raw_rows {
            let row = if let Some(parts) = parts {
                let faces = face_iter.next().copied().unwrap_or([None; 3]);
                faces[0].map(|d1_id| {
                    let d1 = ExposedUnit::from_single(d1_id, parts.stars[0]);
                    let mut sp1 = faces[1].map(|id| ExposedUnit::from_single(id, parts.stars[1]));
                    let mut sp2 = faces[2].map(|id| ExposedUnit::from_single(id, parts.stars[2]));
                    if let (Some(a), Some(b)) = (sp1, sp2)
                        && a.student > b.student
                    {
                        sp1 = Some(b);
                        sp2 = Some(a);
                    }
                    RankingRow {
                        rank: parts.rank,
                        plate: parts.plate,
                        profile_icon: parts.profile_icon,
                        d1,
                        sp1,
                        sp2,
                    }
                })
            } else {
                None
            };
            shown.push(ShownRow { top: rtop, row });
        }
        Some(shown)
    }
}

#[cfg(windows)]
struct GpuRowParts {
    rank: u32,
    plate: Option<Plate>,
    profile_icon: Option<Vec<u8>>,
    stars: [Option<StarBadge>; 3],
}

#[cfg(test)]
mod tests {
    use super::{
        ExposedUnit, RankingRow, RankingTracker, RowStatus, ShownRow, StarBadge, StarKind,
    };

    fn unit(student: i64, star: Option<u8>, weapon: Option<u8>) -> ExposedUnit {
        ExposedUnit {
            student,
            star,
            weapon,
        }
    }

    fn row(
        rank: u32,
        d1: ExposedUnit,
        sp1: Option<ExposedUnit>,
        sp2: Option<ExposedUnit>,
    ) -> RankingRow {
        RankingRow {
            rank,
            plate: None,
            profile_icon: None,
            d1,
            sp1,
            sp2,
        }
    }

    #[test]
    fn exposed_unit_merges_yellow_and_blue_stars_without_guessing() {
        let mut u = ExposedUnit::from_single(
            10005,
            Some(StarBadge {
                kind: StarKind::Normal,
                value: 5,
            }),
        );
        assert_eq!(u, unit(10005, Some(5), None));
        assert!(!u.stars_complete(), "5-star still waits for weapon star");

        // Mid-transition frame with None leaves confirmed star untouched.
        assert!(!u.merge(ExposedUnit::from_single(10005, None)));
        assert_eq!(u, unit(10005, Some(5), None));

        // Blue weapon star frame completes the unit.
        assert!(u.merge(ExposedUnit::from_single(
            10005,
            Some(StarBadge {
                kind: StarKind::Weapon,
                value: 3,
            }),
        )));
        assert_eq!(u, unit(10005, Some(5), Some(3)));
        assert!(u.stars_complete());

        // A 4-star student cannot have a unique weapon and is already complete on yellow.
        let four = ExposedUnit::from_single(
            20016,
            Some(StarBadge {
                kind: StarKind::Normal,
                value: 4,
            }),
        );
        assert!(four.stars_complete());
        assert_eq!(four.weapon, None);
    }

    #[test]
    fn tracker_requires_two_frames_then_merges_blinking_stars() {
        let mut tracker = RankingTracker::new();
        let frame_blue = [ShownRow {
            top: 390.0,
            row: Some(row(
                1,
                unit(10135, None, Some(4)),
                Some(unit(20016, None, Some(3))),
                Some(unit(20053, None, Some(3))),
            )),
        }];
        let step1 = tracker.see(&frame_blue);
        assert!(step1.updated.is_empty(), "first frame stays pending");
        assert_eq!(step1.observed_count, 0);
        assert_eq!(step1.visible, vec![(390.0, RowStatus::Unread)]);

        let step2 = tracker.see(&frame_blue);
        assert_eq!(step2.updated.len(), 1, "second consistent frame confirms");
        assert_eq!(step2.observed_count, 1);
        assert_eq!(step2.visible, vec![(390.0, RowStatus::WaitingStar)]);
        assert_eq!(step2.updated[0].d1, unit(10135, None, Some(4)));

        // Mid-transition frame (stars None) does not clobber confirmed weapon stars.
        let frame_fade = [ShownRow {
            top: 390.0,
            row: Some(row(
                1,
                unit(10135, None, None),
                Some(unit(20016, None, None)),
                Some(unit(20053, None, None)),
            )),
        }];
        let step3 = tracker.see(&frame_fade);
        assert!(step3.updated.is_empty());
        assert_eq!(step3.visible, vec![(390.0, RowStatus::WaitingStar)]);

        // Yellow star frame completes both normal star and weapon star.
        let frame_yellow = [ShownRow {
            top: 390.0,
            row: Some(row(
                1,
                unit(10135, Some(5), None),
                Some(unit(20016, Some(5), None)),
                Some(unit(20053, Some(5), None)),
            )),
        }];
        let step4 = tracker.see(&frame_yellow);
        assert_eq!(step4.updated.len(), 1);
        assert_eq!(step4.visible, vec![(390.0, RowStatus::Complete)]);
        assert_eq!(step4.updated[0].d1, unit(10135, Some(5), Some(4)));
        assert_eq!(step4.updated[0].sp1, Some(unit(20016, Some(5), Some(3))));
        assert_eq!(step4.updated[0].sp2, Some(unit(20053, Some(5), Some(3))));
        assert!(tracker.all_visible_complete(&frame_yellow));
    }
}
