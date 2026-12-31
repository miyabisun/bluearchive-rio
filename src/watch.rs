//! Reading the game in a thread of its own: every frame of its window is read for a battle
//! record (kept), the list of records (its rows kept, for the times they tell), an
//! opponent's dialog and the formation dialog (what the records say against the opponent
//! goes to the window, and what the user chooses there is marked over the game), and the
//! attack screen the team stands on (marked for the attack chosen too). What it finds is
//! reported to the window (`app`).

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8},
    },
    time::{Duration, Instant},
};

use image::RgbImage;

#[cfg(windows)]
use crate::store::Who;
use crate::{
    guide::{self, Mark},
    history::{Plate, Reader},
    list::{self, ROW_ACROSS, ROW_TALL, Row, Shown},
    listing::{self, Band, Fight, Pointed, Told},
    live::LiveState,
    name,
    opponent::Front,
    ranking::ShownRow,
    sheet::SheetBiasPolicy,
    standby::{Sight, Team},
    store::{Counsel, Kept, RankingSnapshot, Store},
    tier::Tier,
};

/// A screen of the game that Rio reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    /// A battle record (戦闘履歴): whether it is kept, by now or from before. Not kept, it
    /// is being read, or has not stood still for long enough yet.
    Record { kept: bool },
    /// The list of battle records (戦闘履歴, the dialog that lists the battles).
    List,
    /// An opponent's dialog (対戦相手).
    Opponent,
    /// The formation dialog (編成).
    Formation,
    /// The attack screen (攻撃編成), where the team stands before a battle.
    Standby,
    /// The tactical challenge ranking list (戦術対抗戦詳細 → 順位リスト).
    Ranking,
}

/// Where the reading stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// No window of the game yet.
    NoGame,
    /// The game's frames are read; the screen on it, if it is one Rio reads.
    Watching(Option<Screen>),
    /// The user paused the reading.
    Paused,
    /// The game cannot be read, or the records not kept: why.
    Failed(String),
}

/// The opponent the game showed last, and what the records counsel against them.
#[derive(Debug, Clone, PartialEq)]
pub struct Opponent {
    pub front: Front,
    /// The opponent's name as the game draws it, where its dialog was read.
    pub name: Option<Plate>,
    pub counsel: Counsel,
    /// The students held, as Aoi wrote them when the opponent came up; `None` where its
    /// file does not read: nobody is known to be missing then.
    pub held: Option<Vec<i64>>,
}

#[cfg(windows)]
impl Opponent {
    /// What was counselled, in a line for the trail: the front, whether the game names the
    /// opponent, hides the name or told none, and where the first defense stands (so a
    /// hidden opponent not taken for the hidden player just fought shows afterwards).
    fn trail(&self) -> String {
        let who = match Who::of(self.name.as_ref()) {
            Who::Named(_) => "named",
            Who::Hidden => "hidden",
            Who::Untold => "untold",
        };
        let (front, first) = (self.front, self.counsel.likely.first());
        let first = first.map(|likely| likely.ground);
        format!(
            "opponent: front {} {:?}; name {who}; first {first:?}",
            front.first, front.specials
        )
    }
}

/// The defense the user takes an opponent to have behind its front, and the attack the
/// user chose against it: picked in the window, marked over the game here. Rio picks
/// neither (most defenses kept are the user's own, so the records alone would make every
/// opponent the user).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub front: Front,
    pub name: Option<Plate>,
    /// The strikers D2 to D4 taken to stand behind the front.
    pub rest: [i64; 3],
    /// The attack to pick in the formation dialog (A1 to A4, then the specials).
    pub attack: Option<[i64; 6]>,
}

impl Choice {
    /// Whether the choice was made for this opponent: the same front, the same name drawn.
    pub fn of(&self, opponent: &Opponent) -> bool {
        self.front == opponent.front && named_alike(self.name.as_ref(), opponent.name.as_ref())
    }
}

/// Whether two names the game drew are one name (see `Plate::same`), or both none.
fn named_alike(name: Option<&Plate>, other: Option<&Plate>) -> bool {
    match (name, other) {
        (Some(name), Some(other)) => name.same(other),
        (None, None) => true,
        _ => false,
    }
}

/// What the reading found.
#[derive(Debug, Clone)]
pub enum Update {
    /// The battles kept, the latest first: as the app starts, and after one more is kept.
    Battles(Vec<Kept>),
    Opponent(Opponent),
    /// The students the user keeps out of their attacks, as the app starts.
    Barred(Vec<i64>),
    /// The students the user sorted into tiers, as the app starts.
    Tiers(Vec<(i64, Tier)>),
    /// The latest top-100 ranking snapshot, at startup and whenever entries update.
    Ranking(RankingSnapshot),
}

/// A record is taken for opened from the list when it shows this shortly after the list:
/// the game may take its time to fetch a record.
const OPENING: Duration = Duration::from_secs(10);

/// The list of records from frame to frame: what its rows read in the frame before and what
/// each was told to be, the rows as they were last told with their tops, and which of those
/// the pointer was over last (a record opens from the row whose button is pressed).
#[derive(Default)]
pub struct Listing {
    before: Vec<Option<Row>>,
    tops: Vec<f32>,
    known: Vec<Option<Told>>,
    told: Option<(Instant, Vec<Option<Told>>, Vec<f32>)>,
    over: Pointed,
    picture: Vec<Band>,
    pressed: Option<(Instant, f32)>,
    settled: bool,
    /// Set whenever a non-list screen is observed so returning to the list clears any stale
    /// press position from a previous screen session.
    away: bool,
    /// Set while a battle record screen is active so leaving the record (to another screen
    /// or back to the list) clears any press position that opened that record.
    in_record: bool,
    /// Set whenever a list frame auto-links a battle or narrows a linked battle's time range.
    linked: bool,
}

impl Listing {
    /// Whether the last frame ran the confirmed two-frame path with every readable row
    /// already told (so subsequent static frames can safely skip SQLite re-queries).
    pub fn settled(&self) -> bool {
        self.settled
    }

    /// Returns and clears whether a list frame auto-linked or tightened a linked battle.
    pub fn take_linked(&mut self) -> bool {
        std::mem::take(&mut self.linked)
    }

    /// A frame of the list read at `now`: its rows in full sight, the list up `since` (see
    /// `listing::Up`), `clock` the seconds since 1970. The rows are told by the rows the
    /// frame before showed too, wherever the list moved between the two
    /// (`listing::shifts`, or `listing::shifts_one` validated by `picture` on fast scrolls):
    /// a row kept is told as it comes into sight, a row not kept yet is kept once two frames
    /// in a row read it the same (a list that comes up or goes is drawn faint for a few
    /// frames; see `Store::see`). On a multi-row jump with zero overlap, a read-only lookup
    /// (`twice = false`, zero DB inserts) immediately tells already-known rows while brand-new
    /// unseen rows or dimmed misreads still return `None`. A row that reads otherwise than a
    /// frame ago is the row it was then: the ring a press draws lies over it. For each row
    /// whose record is known to be read or not: its top, and which.
    pub fn see(
        &mut self,
        store: &Store,
        rows: &[Shown],
        picture: &[Band],
        since: Option<i64>,
        clock: i64,
        now: Instant,
    ) -> rusqlite::Result<Option<Vec<(f32, bool)>>> {
        if self.in_record {
            self.pressed = None;
            self.in_record = false;
        }
        if rows.is_empty() {
            return Ok(None);
        }
        if self.away {
            self.pressed = None;
            self.away = false;
        }
        let read: Vec<Option<Row>> = rows.iter().map(|shown| shown.row.clone()).collect();
        let tops: Vec<f32> = rows.iter().map(|shown| shown.top).collect();
        let (before, was) = (
            std::mem::take(&mut self.before),
            std::mem::take(&mut self.known),
        );
        // How far the list moved: by the rows both frames show; where those tell the same
        // (several moves fit them), it stood if they kept their tops, or else by the
        // pictures, which show the rows cut by the list's edges too. When fast scrolling
        // leaves only 1 overlapping full row, validate 1-row candidates via `picture`.
        let stood = || listing::still((&self.tops, &tops), &before, &read, Row::same);
        let down = |by: isize| {
            let both = (0..tops.len()).filter_map(|row| {
                let before = self.tops.get(usize::try_from(row as isize + by).ok()?)?;
                Some(tops[row] - before)
            });
            let (count, sum) = both.fold((0, 0.0), |(count, sum), down| (count + 1, sum + down));
            (by, sum / count.max(1) as f32)
        };
        let moves: Vec<(isize, f32)> = listing::shifts(&before, &read, Row::same)
            .into_iter()
            .map(down)
            .collect();
        let moved = match moves[..] {
            [(only, _)] => Some(only),
            _ if stood() => Some(0),
            _ => listing::moved(&moves, &self.picture, picture).or_else(|| {
                if !moves.is_empty() {
                    return None;
                }
                let one_moves: Vec<(isize, f32)> = listing::shifts_one(&before, &read, Row::same)
                    .into_iter()
                    .map(down)
                    .collect();
                listing::moved_one(&one_moves, &self.picture, picture)
            }),
        };
        self.picture = picture.to_vec();
        // The row of the frame before that a row of this one is, and the row as both
        // frames read it.
        let earlier = |row: usize| {
            let at = usize::try_from(row as isize + moved?).ok()?;
            (at < before.len()).then_some(at)
        };
        let twice = |row: usize| {
            let (before, now) = (before[earlier(row)?].as_ref()?, read[row].as_ref()?);
            before.same(now).then(|| now.clone())
        };
        // Zero overlap against the previous frame (fast multi-row jump, first frame, or
        // dimmed misread): run a read-only lookup (`twice = false` -> zero DB inserts). If
        // known rows match, return their badges on frame 1; otherwise return `None` without
        // disturbing `self.told`.
        if !(0..rows.len()).any(|row| earlier(row).is_some()) {
            let none_carried = vec![None; rows.len()];
            let no_twice = vec![false; rows.len()];
            let sights = store.see(&read, &none_carried, &no_twice, since, clock)?;
            let mut known = vec![None; rows.len()];
            let mut marks = Vec::new();
            for (row, sight) in sights.rows.iter().enumerate() {
                known[row] = sight.row;
                let told = known[row].map(|told| told.battle.is_some());
                if let Some(is_read) = sight.read.or(told) {
                    marks.push((rows[row].top, is_read));
                }
            }
            self.settled = false;
            if marks.is_empty() {
                (self.before, self.tops, self.known) = (read, tops, vec![None; rows.len()]);
                return Ok(None);
            }
            self.pressed = None;
            self.told = Some((now, known.clone(), tops.clone()));
            (self.before, self.tops, self.known) = (read, tops, known);
            return Ok(Some(marks));
        }
        // A row the frame before showed counts as both frames read it (not at all where
        // they differ: the ring a press draws lies over it); a row that came into sight,
        // as this frame reads it, to be told if it is a row kept.
        let came = |row: usize| earlier(row).is_none();
        let seen: Vec<Option<Row>> = (0..rows.len())
            .map(|row| {
                if came(row) {
                    read[row].clone()
                } else {
                    twice(row)
                }
            })
            .collect();
        let carried: Vec<Option<i64>> = (0..rows.len())
            .map(|row| Some(was[earlier(row)?].filter(|told| told.sure)?.id))
            .collect();
        let stayed: Vec<bool> = (0..rows.len()).map(|row| !came(row)).collect();
        let (sights, auto_linked) = store.see_with_links(&seen, &carried, &stayed, since, clock)?;
        self.linked |= auto_linked;
        let (mut known, mut marks) = (vec![None; rows.len()], Vec::new());
        for (row, sight) in sights.rows.iter().enumerate() {
            // A row not told now is the row it was a frame ago.
            known[row] = sight.row.or_else(|| was[earlier(row)?]);
            let told = known[row].map(|told| told.battle.is_some());
            if let Some(read) = sight.read.or(told) {
                marks.push((rows[row].top, read));
            }
        }
        let (mut above, mut below) = (sights.above, sights.below);
        // Scroll-continuity boundary stitching: when a boundary row stayed `Likely` (`sure =
        // false`, e.g. anonymous or consecutive same-opponent fight) on the previous frame and
        // scrolling just confirmed it (`sure = true`), safely bridge the open endpoints.
        if since.is_some()
            && let Some(step) = moved
            && step != 0
        {
            if let Some(lower) = known.first().copied().flatten().filter(|t| t.sure)
                && twice(0).is_some()
                && let Some(prev_idx) = earlier(0)
                && prev_idx >= 1
                && let Some(upper) = was[prev_idx - 1].filter(|t| t.sure)
                && store.join_boundary(upper.id, lower.id)?
            {
                self.linked = true;
                if above.is_none() {
                    above = Some(upper);
                }
            }
            let last = rows.len() - 1;
            if let Some(upper) = known.last().copied().flatten().filter(|t| t.sure)
                && twice(last).is_some()
                && let Some(prev_idx) = earlier(last)
                && let Some(lower) = was.get(prev_idx + 1).copied().flatten().filter(|t| t.sure)
                && store.join_boundary(upper.id, lower.id)?
            {
                self.linked = true;
                if below.is_none() {
                    below = Some(lower);
                }
            }
        }
        // With the rows the list's edges cut, where their buttons show: a record may be
        // opened from those too.
        let cut = list::cut(&tops);
        let ends = [(cut.0, above), (cut.1, below)].map(|(top, row)| top.map(|top| (top, row)));
        let full = tops.iter().copied().zip(known.iter().copied());
        let told = ends[0].into_iter().chain(full).chain(ends[1]);
        let (shown, told): (Vec<f32>, Vec<Option<Told>>) = told.unzip();
        if moved != Some(0) {
            self.pressed = None;
        }
        self.settled = stayed.iter().all(|&s| s)
            && read
                .iter()
                .zip(&known)
                .all(|(r, k)| r.is_none() || k.is_some());
        self.told = Some((now, told, shown));
        (self.before, self.tops, self.known) = (read, tops, known);
        Ok(Some(marks))
    }

    /// A frame that shows no list: a record (the list is still up under it, and comes back
    /// as it was), or another screen.
    pub fn miss(&mut self, record: bool) {
        self.away = true;
        if record {
            self.in_record = true;
        } else {
            if self.in_record {
                self.pressed = None;
                self.in_record = false;
            }
            self.before.clear();
            self.known.clear();
            self.settled = false;
        }
    }

    /// Clears any remembered press-ring position once a record opened from the list has
    /// been resolved, so it cannot carry over to a subsequent record.
    pub fn clear_pressed(&mut self) {
        self.pressed = None;
    }

    /// The tops of the rows last told, those the list's edges cut among them.
    pub fn tops(&self) -> &[f32] {
        self.told.as_ref().map_or(&[], |(_, _, tops)| tops)
    }

    /// Records the measured-screen Y coordinate of the row whose button showed a press ring
    /// in a frame read at `now` (see `list::pressed`).
    pub fn press(&mut self, top: Option<f32>, now: Instant) {
        if let Some(top) = top {
            self.pressed = Some((now, top));
        }
    }

    /// Where the pointer is on the measured screen (`None` off the game): which of the
    /// rows last told it is over.
    pub fn point(&mut self, at: Option<(f32, f32)>) {
        if let Some((_, _, tops)) = &self.told {
            self.over = listing::pointed(at, tops, ROW_TALL, ROW_ACROSS);
        }
    }

    /// The row a record was opened from (see `listing::opened`), if the record first
    /// showed at `shown`, not long after the list: the record's fight, the battle's number.
    pub fn opened(&self, shown: Instant, fight: Fight, battle: i64) -> Option<i64> {
        let (seen, rows, _) = self.told.as_ref()?;
        (shown.duration_since(*seen) <= OPENING)
            .then(|| listing::opened(rows, self.pointed(shown), fight, battle))?
    }

    /// What tells the row a record that first showed at `shown` was opened from: the press
    /// the game drew its ring for not long before, on a row that stands where it stood
    /// then (keeping the cursor row as fallback); or else the pointer.
    fn pointed(&self, shown: Instant) -> Pointed {
        let lately = |(at, _): &(Instant, f32)| shown.saturating_duration_since(*at) <= OPENING;
        let row = |(_, top): (Instant, f32)| {
            let near = |row: &f32| (row - top).abs() <= 2.0;
            self.tops().iter().position(near)
        };
        let over = match self.over {
            Pointed::Row(at) => Some(at),
            _ => None,
        };
        let pressed = self.pressed.filter(lately).and_then(row);
        pressed.map_or(self.over, |row| Pointed::Pressed { row, over })
    }

    /// What the list told last, in a line for the trail: for each row from the top its
    /// number ("?" for a row not told, "~" before one only likely) and whether its record
    /// is read ("r") or not ("u"); then what the pointer is over, if `pointer`.
    pub fn trail(&self, pointer: bool) -> String {
        let row = |row: &Option<Told>| match row {
            None => "?".to_owned(),
            Some(told) => format!(
                "{}{}{}",
                if told.sure { "" } else { "~" },
                told.id,
                if told.battle.is_some() { "r" } else { "u" }
            ),
        };
        let rows = self.told.iter().flat_map(|(_, rows, _)| rows).map(row);
        let rows: Vec<String> = rows.collect();
        let over = format!(" pointer {:?}", self.pointed(Instant::now()));
        format!(
            "rows [{}]{}",
            rows.join(" "),
            if pointer { &over } else { "" }
        )
    }
}

/// The attack screen from frame to frame: its names as they were read (see `Sight`), and
/// what was written down of it last.
#[derive(Default)]
pub struct Standing {
    sight: Sight,
    told: Option<String>,
}

impl Standing {
    /// The team a frame's attack screen shows, and whether the screen is turned to the
    /// specials; `None` for any other screen.
    pub fn read(&mut self, reader: &Reader, frame: &RgbImage) -> Option<(Team, bool)> {
        self.sight.read(reader, frame)
    }

    /// GPU-resident version of `read`, reading only the attack screen's title and name ROIs.
    #[cfg(windows)]
    pub fn read_gpu(
        &mut self,
        reader: &Reader,
        gpu: &mut crate::gpu::GpuEngine,
    ) -> Option<(Team, bool)> {
        self.sight.read_gpu(reader, gpu)
    }

    /// GPU-resident version of `read` assuming the attack screen title ROI was already matched.
    #[cfg(windows)]
    pub(crate) fn read_gpu_body(
        &mut self,
        reader: &Reader,
        gpu: &mut crate::gpu::GpuEngine,
    ) -> Option<(Team, bool)> {
        self.sight.read_gpu_body(reader, gpu)
    }

    /// The marks for a `team` the attack screen shows and the `attack` the user chose
    /// against the opponent (none where no attack is chosen: Rio picks none), and a line
    /// for the trail when the team, the attack or how the one stands to the other is not
    /// what was written down last. A student is the attack's by name: a student in two
    /// forms has two ids and one name. A screen `turned` to the specials tells no team:
    /// the button that turns it back is marked instead.
    pub fn see(
        &mut self,
        team: &Team,
        turned: bool,
        attack: Option<[i64; 6]>,
    ) -> (Vec<Mark>, Option<String>) {
        let attack = attack.map(|attack| attack.map(|student| name::names().told_as(student)));
        let (marks, line) = if turned {
            (
                attack.map_or_else(Vec::new, |_| guide::for_turned()),
                format!("standby: turned to the specials; attack {attack:?}"),
            )
        } else {
            let stand = attack.map(|attack| guide::stand(team, attack));
            (
                attack.map_or_else(Vec::new, |attack| guide::for_standby(team, attack)),
                format!("standby: team {team:?}; attack {attack:?}; {stand:?}"),
            )
        };
        let changed = self.told.as_ref() != Some(&line);
        if changed {
            self.told = Some(line.clone());
        }
        (marks, changed.then_some(line))
    }

    /// A frame that does not show the attack screen: the next one that does is written
    /// down anew.
    pub fn away(&mut self) {
        self.told = None;
    }
}

/// The time now, in seconds since 1970.
pub fn clock() -> i64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.map_or(0, |now| now.as_secs() as i64)
}

/// Handle to the active watch session's latest GPU-resident game frame, for on-demand
/// CPU screenshot readback (e.g. MCP tools). Returns `None` before `watch::start` runs.
#[cfg(windows)]
pub fn latest_frame() -> Option<crate::capture::LatestFrame> {
    LATEST_FRAME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

#[cfg(windows)]
static LATEST_FRAME: Mutex<Option<crate::capture::LatestFrame>> = Mutex::new(None);

/// Tracks whether the cached `ReadScreen` may be stale after frames were dropped while
/// paused or timed out so the next valid `Unchanged` frame forces a GPU re-inspection.
#[cfg(any(windows, test))]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct FrameResync {
    needed: bool,
}

#[cfg(any(windows, test))]
impl FrameResync {
    /// Marks the cached screen as potentially stale after a pause, timeout, or window change.
    fn mark_stale(&mut self) {
        self.needed = true;
    }

    /// Returns whether an incoming GPU frame must be inspected, either because its pixels
    /// changed or because a resync is pending after resuming from pause/timeout.
    fn should_inspect(&self, frame_changed: bool) -> bool {
        frame_changed || self.needed
    }

    /// Clears the pending resync once a fresh inspection has succeeded.
    fn mark_synced(&mut self) {
        self.needed = false;
    }
}

/// Active target-screen frame interval cap (`34ms`, ~29.4fps <= 30fps).
pub const ACTIVE_INTERVAL: Duration = Duration::from_millis(34);
/// Sustained-static target-screen frame interval (`150ms`, ~6.7fps).
pub const STATIC_INTERVAL: Duration = Duration::from_millis(150);
/// Non-target screen (`ReadScreen::Other`) frame interval (`180ms`, ~5.6fps).
pub const OTHER_INTERVAL: Duration = Duration::from_millis(180);
/// Background window (`!in_front`) frame interval (`220ms`, ~4.5fps).
pub const BACKGROUND_INTERVAL: Duration = Duration::from_millis(220);

/// Duration a settled target screen must stay unchanged before stepping down to `Static`.
pub const STATIC_HOLD: Duration = Duration::from_millis(750);
/// Minimum consecutive unchanged frames before stepping down to `Static`.
pub const STATIC_MIN_UNCHANGED_FRAMES: u32 = 4;
/// Hysteresis window before stepping down to `Other` after leaving a target screen or
/// waking on a static `Other` transition.
pub const OTHER_HOLD: Duration = Duration::from_millis(300);
/// Minimum consecutive `Other` frames before stepping down to `Other`.
pub const OTHER_MIN_FRAMES: u32 = 3;

/// Adaptive capture pacing modes ordered from highest to lowest frame cadence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaceMode {
    /// Target screen (`Record`, `List`, `Opponent`, `Formation`, `Standby`) with recent
    /// pixel changes or still settling: <= 30fps cap (`34ms`).
    Active,
    /// Target screen whose diff regions have stayed static for `STATIC_HOLD` and whose
    /// state is settled: low polling rate (`150ms`).
    Static,
    /// Non-target screen (`ReadScreen::Other`, e.g. lobby/combat/menu): low polling rate
    /// (`180ms`).
    Other,
    /// Game window is behind another window (`!in_front`): lowest active polling rate
    /// (`220ms`).
    Background,
    /// Reading is paused: WGC skips `client_area` and `CopySubresourceRegion` entirely.
    Paused,
}

impl PaceMode {
    /// Target minimum interval between captured frames for this mode, or `None` when paused.
    pub const fn interval(self) -> Option<Duration> {
        match self {
            Self::Active => Some(ACTIVE_INTERVAL),
            Self::Static => Some(STATIC_INTERVAL),
            Self::Other => Some(OTHER_INTERVAL),
            Self::Background => Some(BACKGROUND_INTERVAL),
            Self::Paused => None,
        }
    }
}

/// Snapshot of watch-loop state fed into `AdaptivePacer` after each frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaceInput {
    pub paused: bool,
    pub in_front: bool,
    pub screen: Option<Screen>,
    pub changed: bool,
    /// True while a target screen still needs rapid follow-up frames to confirm state
    /// (e.g. battle-history list before 2-frame settlement, or battle record before `Steady`).
    pub settling: bool,
}

/// Pure adaptive capture pacing state machine with hysteresis.
#[derive(Debug, Clone)]
pub struct AdaptivePacer {
    mode: PaceMode,
    last_in_front: Option<bool>,
    last_screen: Option<Screen>,
    static_since: Option<Instant>,
    unchanged_frames: u32,
    other_since: Option<Instant>,
    other_frames: u32,
    other_was_static: bool,
}

impl Default for AdaptivePacer {
    fn default() -> Self {
        Self::new()
    }
}

impl AdaptivePacer {
    pub const fn new() -> Self {
        Self {
            mode: PaceMode::Active,
            last_in_front: None,
            last_screen: None,
            static_since: None,
            unchanged_frames: 0,
            other_since: None,
            other_frames: 0,
            other_was_static: false,
        }
    }

    /// Current pacing mode.
    pub const fn mode(&self) -> PaceMode {
        self.mode
    }

    /// Target capture interval for the current mode, or `None` while paused.
    pub const fn interval(&self) -> Option<Duration> {
        self.mode.interval()
    }

    /// Transitions to `PaceMode::Paused` and clears accumulated hysteresis timers so resume
    /// immediately starts at `PaceMode::Active`.
    pub fn note_paused(&mut self) {
        self.clear_timers();
        self.last_in_front = None;
        self.last_screen = None;
        self.mode = PaceMode::Paused;
    }

    /// Resets back to `PaceMode::Active` (e.g. when the game window closes or times out).
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    fn clear_timers(&mut self) {
        self.static_since = None;
        self.unchanged_frames = 0;
        self.other_since = None;
        self.other_frames = 0;
        self.other_was_static = false;
    }

    /// Advances the pacing state machine from one frame observation at `now`.
    pub fn update(&mut self, input: PaceInput, now: Instant) -> PaceMode {
        if input.paused {
            self.note_paused();
            return self.mode;
        }
        if !input.in_front {
            self.clear_timers();
            self.last_in_front = Some(false);
            self.last_screen = input.screen;
            self.mode = PaceMode::Background;
            return self.mode;
        }

        let focus_gained = self.last_in_front == Some(false);
        let screen_changed = self.last_screen != input.screen;
        self.last_in_front = Some(true);
        self.last_screen = input.screen;

        if input.screen.is_some() {
            self.other_since = None;
            self.other_frames = 0;
            self.other_was_static = false;
            if focus_gained
                || screen_changed
                || input.changed
                || input.settling
                || matches!(
                    self.mode,
                    PaceMode::Paused | PaceMode::Background | PaceMode::Other
                )
            {
                self.static_since = None;
                self.unchanged_frames = 0;
                self.mode = PaceMode::Active;
                return self.mode;
            }
            self.unchanged_frames = self.unchanged_frames.saturating_add(1);
            let since = *self.static_since.get_or_insert(now);
            if self.unchanged_frames >= STATIC_MIN_UNCHANGED_FRAMES
                && now.saturating_duration_since(since) >= STATIC_HOLD
            {
                self.mode = PaceMode::Static;
            } else {
                self.mode = PaceMode::Active;
            }
            return self.mode;
        }

        // Non-target screen (`ReadScreen::Other`).
        self.static_since = None;
        self.unchanged_frames = 0;
        if focus_gained
            || screen_changed
            || matches!(self.mode, PaceMode::Paused | PaceMode::Background)
        {
            self.other_since = Some(now);
            self.other_frames = 1;
            self.other_was_static = !input.changed;
            self.mode = PaceMode::Active;
            return self.mode;
        }
        if self.mode == PaceMode::Other && self.other_was_static && input.changed {
            // Static non-target screen started changing (e.g. modal fade-in): wake briefly
            // to active rate for `OTHER_HOLD` to capture transitions promptly.
            self.other_since = Some(now);
            self.other_frames = 1;
            self.other_was_static = false;
            self.mode = PaceMode::Active;
            return self.mode;
        }
        self.other_frames = self.other_frames.saturating_add(1);
        let since = *self.other_since.get_or_insert(now);
        self.other_was_static = !input.changed;
        if self.mode == PaceMode::Other
            || (self.other_frames >= OTHER_MIN_FRAMES
                && now.saturating_duration_since(since) >= OTHER_HOLD)
        {
            self.mode = PaceMode::Other;
        } else {
            self.mode = PaceMode::Active;
        }
        self.mode
    }
}

/// Tracks whether GPU scratch buffers have already been trimmed for the current
/// paused/idle period so repeated paused/idle ticks do not call `trim_idle()` repeatedly.
#[cfg(any(windows, test))]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct IdleTrim {
    trimmed: bool,
}

#[cfg(any(windows, test))]
impl IdleTrim {
    /// Returns `true` only on the first idle/paused tick since the last active frame.
    fn should_trim_on_idle(&mut self) -> bool {
        if self.trimmed {
            return false;
        }
        self.trimmed = true;
        true
    }

    /// Re-arms idle trimming once a live frame is processed again.
    fn note_active(&mut self) {
        self.trimmed = false;
    }
}

/// Starts reading the game, the records kept in the database at `database`. `paused` stops
/// the reading while it is set; `chosen` is what the user chose in the window, marked over
/// the game; what is found goes to `report` with the status then.
pub fn start(
    database: PathBuf,
    paused: Arc<AtomicBool>,
    chosen: Arc<Mutex<Option<Choice>>>,
    report: impl Fn(Status, Option<Update>) + Send + 'static,
) {
    start_observing(
        database,
        paused,
        Arc::new(AtomicBool::new(false)),
        chosen,
        Arc::new(AtomicU8::new(SheetBiasPolicy::default().to_u8())),
        LiveState::new(),
        report,
    );
}

/// Starts reading the game while publishing live window, recognition, and overlay metadata
/// to `live` for on-demand MCP queries without impacting the capture loop.
pub fn start_observing(
    database: PathBuf,
    paused: Arc<AtomicBool>,
    overlay_enabled: Arc<AtomicBool>,
    chosen: Arc<Mutex<Option<Choice>>>,
    sheet_bias: Arc<AtomicU8>,
    live: LiveState,
    report: impl Fn(Status, Option<Update>) + Send + 'static,
) {
    std::thread::spawn(move || {
        if let Err(error) = run(
            &database,
            &paused,
            &overlay_enabled,
            &chosen,
            &sheet_bias,
            &live,
            &report,
        ) {
            live.note_idle_or_paused(Status::Failed(error.clone()), false);
            report(Status::Failed(error), None);
        }
    });
}

#[cfg(not(windows))]
fn run(
    _database: &std::path::Path,
    _paused: &Arc<AtomicBool>,
    _overlay_enabled: &Arc<AtomicBool>,
    _chosen: &Mutex<Option<Choice>>,
    _sheet_bias: &Arc<AtomicU8>,
    _live: &LiveState,
    _report: &dyn Fn(Status, Option<Update>),
) -> Result<(), String> {
    Err("ゲームのウィンドウを読めるのは Windows だけです。".to_owned())
}

/// Result of classifying and reading a single changed frame with title short-circuiting.
#[derive(Debug, PartialEq)]
pub enum ReadScreen {
    Record {
        battle: Option<crate::history::Battle>,
    },
    List {
        rows: Vec<Shown>,
        picture: Vec<Band>,
        pressed: Option<f32>,
    },
    Opponent {
        front: Front,
        name: Option<Plate>,
    },
    Formation(crate::formation::Formation),
    Standby {
        team: Team,
        turned: bool,
    },
    Ranking {
        rows: Vec<ShownRow>,
    },
    Other,
}

/// Anchored measured-screen areas compared by GPU `diff_cs` while `last_read` is displayed.
/// Modal dialogs restrict diffing to their interior so outer lobby animations and the
/// battle-history countdown timer do not trigger false diffs. Returns an empty slice for
/// `ReadScreen::Other` so full-frame diffing catches any screen transition or fade-in.
pub fn diff_areas_for_screen(
    last_read: &ReadScreen,
) -> &'static [(crate::history::Area, crate::history::Anchor)] {
    use crate::{
        history::{self, Anchor, Area},
        list, opponent, ranking, standby,
    };

    const LIST_AREAS: [(Area, Anchor); 2] =
        [(list::TITLE, Anchor::Middle), (list::BAND, Anchor::Middle)];
    const RECORD_AREAS: [(Area, Anchor); 2] = [
        (history::TITLE, Anchor::Middle),
        ((90.0, 300.0, 2280.0, 1090.0), Anchor::Middle),
    ];
    const OPPONENT_AREAS: [(Area, Anchor); 2] = [
        (opponent::TITLE, Anchor::Middle),
        ((470.0, 320.0, 1720.0, 550.0), Anchor::Middle),
    ];
    const FORMATION_AREAS: [(Area, Anchor); 3] = [
        (opponent::TITLE, Anchor::Middle),
        ((1035.0, 255.0, 2280.0, 965.0), Anchor::Middle),
        ((65.0, 805.0, 1225.0, 1205.0), Anchor::Middle),
    ];
    const STANDBY_AREAS: [(Area, Anchor); 4] = [
        (standby::TITLE, Anchor::Top),
        (standby::TURN, Anchor::Middle),
        ((425.0, 960.0, 1960.0, 1052.0), Anchor::Middle),
        ((852.0, 1203.0, 1736.0, 1295.0), Anchor::Middle),
    ];
    const RANKING_AREAS: [(Area, Anchor); 3] = [
        (ranking::TITLE, Anchor::Middle),
        (ranking::TABS_AREA, Anchor::Middle),
        (ranking::BAND, Anchor::Middle),
    ];

    match last_read {
        ReadScreen::List { .. } => &LIST_AREAS,
        ReadScreen::Record { .. } => &RECORD_AREAS,
        ReadScreen::Opponent { .. } => &OPPONENT_AREAS,
        ReadScreen::Formation(_) => &FORMATION_AREAS,
        ReadScreen::Standby { .. } => &STANDBY_AREAS,
        ReadScreen::Ranking { .. } => &RANKING_AREAS,
        ReadScreen::Other => &[],
    }
}

/// Classifies and reads a GPU-resident frame using batched Phase 1 title readback
/// (1 GPU sync for all screen titles) and batched Phase 2 screen reading (at most 1 GPU
/// sync for the entire battle-history list rectangle, totaling <= 2 GPU syncs on `list`).
#[cfg(windows)]
pub fn inspect_gpu(
    reader: &Reader,
    standing: &mut Standing,
    gpu: &mut crate::gpu::GpuEngine,
    listing_tops: &[f32],
) -> ReadScreen {
    use crate::{
        history::{self, Anchor, LIKE, TITLE_SIZE, ink, likeness, shape},
        opponent, ranking, standby,
    };

    // Phase 1: read record, list, opponent/formation, standby, and ranking title ROIs in ONE GPU sync.
    let titles = gpu.crop_areas_opt_at(&[
        (history::TITLE, 0.0, Anchor::Middle),
        (list::TITLE, 0.0, Anchor::Middle),
        (opponent::TITLE, 0.0, Anchor::Middle),
        (standby::TITLE, 0.0, Anchor::Top),
        (ranking::TITLE, 0.0, Anchor::Middle),
    ]);

    if let Some(title) = &titles[0]
        && likeness(&shape(title, ink, TITLE_SIZE), &reader.title) >= LIKE
    {
        return ReadScreen::Record {
            battle: reader.read_gpu_body(gpu),
        };
    }
    if let Some(title) = &titles[1]
        && likeness(&shape(title, ink, TITLE_SIZE), &reader.title) >= LIKE
        && let Some((rows, picture, pressed)) = reader.list_screen_gpu_body(gpu, listing_tops)
    {
        return ReadScreen::List {
            rows,
            picture,
            pressed,
        };
    }
    // Opponent and formation share the exact same title ROI.
    if let Some(title) = &titles[2] {
        let shaped = shape(title, ink, TITLE_SIZE);
        if likeness(&shaped, &reader.front) >= LIKE {
            if let Some(front) = reader.front_gpu_body(gpu) {
                return ReadScreen::Opponent {
                    front,
                    name: opponent::name_gpu(gpu),
                };
            }
        } else if likeness(&shaped, &reader.forming) >= LIKE
            && let Some(shown) = reader.formation_gpu_body(gpu)
        {
            return ReadScreen::Formation(shown);
        }
    }
    if let Some(title) = &titles[3]
        && standby::title_matches(reader, title)
        && let Some((team, turned)) = standing.read_gpu_body(reader, gpu)
    {
        return ReadScreen::Standby { team, turned };
    }
    if let Some(title) = &titles[4]
        && likeness(
            &shape(title, ink, ranking::TITLE_SIZE),
            &reader.ranking_title,
        ) >= LIKE
    {
        let tabs = gpu.crop_areas_opt(&[
            (ranking::TAB, 0.0),
            (ranking::TAB_LEFT_BG, 0.0),
            (ranking::TAB_RIGHT_BG, 0.0),
        ]);
        if let (Some(tab), Some(left_bg), Some(right_bg)) = (&tabs[0], &tabs[1], &tabs[2])
            && likeness(&shape(tab, ink, ranking::TAB_SIZE), &reader.ranking_tab) >= LIKE
            && ranking::tabs_active(left_bg, right_bg)
            && let Some(rows) = reader.ranking_gpu_body(gpu)
        {
            return ReadScreen::Ranking { rows };
        }
    }
    ReadScreen::Other
}

/// CPU fallback screen classifier with the same short-circuiting title order.
pub fn inspect_cpu(
    reader: &Reader,
    standing: &mut Standing,
    frame: &RgbImage,
    listing_tops: &[f32],
) -> ReadScreen {
    use crate::{
        history::{LIKE, likeness},
        opponent,
    };

    if reader.titled(frame) {
        return ReadScreen::Record {
            battle: reader.read(frame),
        };
    }
    if let Some(rows) = reader.list(frame) {
        let picture = list::picture(frame).unwrap_or_default();
        let row_tops: Vec<f32> = rows.iter().map(|shown| shown.top).collect();
        let candidates = list::press_tops(&row_tops, listing_tops);
        let pressed = list::pressed(frame, &candidates).map(|idx| candidates[idx]);
        return ReadScreen::List {
            rows,
            picture,
            pressed,
        };
    }
    if let Some(title) = opponent::title_shape(frame) {
        if likeness(&title, &reader.front) >= LIKE {
            if let Some(front) = reader.front(frame) {
                return ReadScreen::Opponent {
                    front,
                    name: opponent::name(frame),
                };
            }
        } else if likeness(&title, &reader.forming) >= LIKE
            && let Some(shown) = reader.formation(frame)
        {
            return ReadScreen::Formation(shown);
        }
    }
    if let Some((team, turned)) = standing.read(reader, frame) {
        return ReadScreen::Standby { team, turned };
    }
    if let Some(rows) = reader.ranking(frame) {
        return ReadScreen::Ranking { rows };
    }
    ReadScreen::Other
}

#[cfg(windows)]
fn run(
    database: &std::path::Path,
    paused: &Arc<AtomicBool>,
    overlay_enabled: &Arc<AtomicBool>,
    chosen: &Mutex<Option<Choice>>,
    sheet_bias: &Arc<AtomicU8>,
    live: &LiveState,
    report: &dyn Fn(Status, Option<Update>),
) -> Result<(), String> {
    use std::sync::{
        PoisonError,
        atomic::Ordering,
        mpsc::{RecvTimeoutError, channel},
    };

    use crate::{
        aoi,
        capture::{self, CapturePace, FrameEvent, GpuFallbackState, LatestFrame, Seen},
        gpu::GpuEngine,
        guide::{self, Visit, Words},
        history::{self, Battle, Steady},
        listing::{Shows, Up},
        live::{CaptureBackend, FrameObservation, RecognitionDiagnostics},
        overlay::Overlay,
        ranking::RankingTracker,
        trail::Trail,
    };

    /// Where the pointer is on the measured screen, if it is over the game's screen. The
    /// pointer is only asked for: nothing is sent to the game.
    fn pointer(origin: Option<(i32, i32)>, size: (u32, u32)) -> Option<(f32, f32)> {
        use windows_sys::Win32::{Foundation::POINT, UI::WindowsAndMessaging::GetCursorPos};
        let origin = origin?;
        let scale = history::scale(size.0, size.1)?;
        let mut at = POINT { x: 0, y: 0 };
        // SAFETY: the point outlives the call.
        if unsafe { GetCursorPos(&raw mut at) } == 0 {
            return None;
        }
        let (x, y) = ((at.x - origin.0) as f32, (at.y - origin.1) as f32);
        let inside = x >= 0.0 && y >= 0.0 && x < size.0 as f32 && y < size.1 as f32;
        inside.then(|| history::measured(size, scale, (x, y)))
    }

    fn diagnostics_for(read: &ReadScreen) -> RecognitionDiagnostics {
        match read {
            ReadScreen::Record { .. } => RecognitionDiagnostics {
                last_read_kind: "record",
                ..Default::default()
            },
            ReadScreen::List { rows, .. } => RecognitionDiagnostics {
                last_read_kind: "list",
                list_row_count: Some(rows.len()),
                ..Default::default()
            },
            ReadScreen::Opponent { .. } => RecognitionDiagnostics {
                last_read_kind: "opponent",
                ..Default::default()
            },
            ReadScreen::Formation(shown) => RecognitionDiagnostics {
                last_read_kind: "formation",
                formation_tab: Some(shown.tab),
                formation_placed: Some(shown.placed),
                formation_visible_cards: Some(shown.cards.len()),
                ..Default::default()
            },
            ReadScreen::Standby { team, turned } => RecognitionDiagnostics {
                last_read_kind: "standby",
                standby_turned: Some(*turned),
                standby_team: Some(*team),
                ..Default::default()
            },
            ReadScreen::Ranking { rows } => RecognitionDiagnostics {
                last_read_kind: "ranking",
                ranking_row_count: Some(rows.len()),
                ..Default::default()
            },
            ReadScreen::Other => RecognitionDiagnostics {
                last_read_kind: "other",
                ..Default::default()
            },
        }
    }

    let records = |error: rusqlite::Error| format!("戦闘の記録を読み書きできません: {error}");
    if let Some(dir) = database.parent() {
        std::fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    }
    let (reader, store) = (Reader::new(), Store::open(database).map_err(records)?);
    let mut trail = Trail::open(database.parent().unwrap_or(std::path::Path::new(".")));
    report(
        Status::NoGame,
        Some(Update::Battles(store.battles().map_err(records)?)),
    );
    let barred = store.barred().map_err(records)?;
    report(Status::NoGame, Some(Update::Barred(barred)));
    let tiers = store.tiers().map_err(records)?;
    report(Status::NoGame, Some(Update::Tiers(tiers)));
    let ranking_snap = store.latest_ranking().map_err(records)?;
    report(Status::NoGame, Some(Update::Ranking(ranking_snap)));
    // Without the window over the game, the counsel still shows in Rio's own.
    let mut overlay = Overlay::new();
    let (mut steady, mut visit) = (Steady::new(Battle::alike), Visit::default());
    // The opponent whose dialog was open last: the formation dialog shows the front again,
    // without the name.
    let mut met: Option<(Front, Option<Plate>)> = None;
    let mut counselled: Option<Opponent> = None;
    // The roll of the students held, as Aoi wrote them when the opponent came up; the
    // snapshot's students give their schools and names.
    let students = crate::cached_students();
    let mut roll = guide::Roll::default();
    let mut roll_mtime: Option<std::time::SystemTime> = None;
    // The list of records: how long it is up, and what it told from frame to frame.
    let mut up = Up::default();
    let mut listing = Listing::default();
    // Since when a record shows, and whether the one told last was kept just then.
    let mut record_since: Option<Instant> = None;
    let mut fresh = false;
    // The attack screen, from frame to frame.
    let mut standing = Standing::default();
    // Ranking screen tracker and active DB session (reset after leaving ranking for 15s).
    const RANKING_SESSION_GAP: Duration = Duration::from_secs(15);
    let mut ranking_tracker = RankingTracker::new();
    let mut ranking_session: Option<(i64, Instant)> = None;
    let mut last_ranking_marks: Option<Vec<Mark>> = None;

    /// Minimum interval between periodic frame/diff/inspect cadence lines in `list-trail.log`.
    const STATS_TRAIL_INTERVAL: Duration = Duration::from_secs(10);
    /// Maximum wait slice per watch loop iteration so overlay messages and pause toggles
    /// respond quickly while sleeping cleanly with near-zero CPU when paused or idle.
    const WATCH_POLL_SLICE: Duration = Duration::from_millis(100);
    /// Duration without a game frame before hiding the overlay and reporting idle/NoGame.
    const NO_FRAME_TIMEOUT: Duration = Duration::from_secs(1);

    // Watch-thread-exclusive GPU compute engine (never shared under a mutex with WGC).
    let mut gpu: Option<GpuEngine> = None;
    let gpu_fallback = GpuFallbackState::new();
    let mut logged_cpu_fallback: Option<String> = None;
    let mut last_stats_trail: Option<Instant> = None;

    // Cached screen state reused across static (GPU diff == 0) frames.
    let mut last_read = ReadScreen::Other;
    let mut last_list_marks: Option<Vec<Mark>> = None;
    let mut resync = FrameResync::default();
    let mut idle_trim = IdleTrim::default();
    let mut pacer = AdaptivePacer::new();
    let mut last_frame_at: Option<Instant> = None;

    let latest = LatestFrame::new();
    *LATEST_FRAME.lock().unwrap_or_else(PoisonError::into_inner) = Some(latest.clone());
    live.attach_gpu_frame(latest.clone());

    let capture_pace = CapturePace::new(Arc::clone(paused), ACTIVE_INTERVAL);
    let (seen, window) = channel();
    let frames = capture::frames(
        latest.clone(),
        gpu_fallback.clone(),
        capture_pace.clone(),
        move |what| {
            let _ = seen.send(what);
        },
    );
    let (mut status, mut trouble) = (Status::NoGame, None);
    let tell = |now: Status, status: &mut Status| {
        if now != *status {
            *status = now.clone();
            report(now, None);
        }
    };
    loop {
        if let Some(overlay) = &mut overlay {
            overlay.pump();
            if !overlay_enabled.load(Ordering::Relaxed) {
                overlay.hide();
            }
        }
        for what in window.try_iter() {
            trouble = match what {
                Seen::Failed(message) => {
                    let formatted = format!("ゲームのウィンドウを取り込めません: {message}");
                    live.note_capture_error(Some(formatted.clone()));
                    Some(formatted)
                }
                Seen::Found => {
                    resync.mark_stale();
                    pacer.reset();
                    capture_pace.set_target_interval(ACTIVE_INTERVAL);
                    logged_cpu_fallback = None;
                    live.note_window_found();
                    None
                }
                Seen::Gone => {
                    resync.mark_stale();
                    pacer.reset();
                    capture_pace.set_target_interval(ACTIVE_INTERVAL);
                    last_frame_at = None;
                    logged_cpu_fallback = None;
                    last_stats_trail = None;
                    if let Some(mut engine) = gpu.take() {
                        engine.clear_frame();
                    }
                    if let Some(overlay) = &mut overlay {
                        overlay.release_buffers();
                    }
                    live.note_window_gone();
                    None
                }
            };
        }
        let event = if paused.load(Ordering::Relaxed) {
            if let Some(FrameEvent::Gpu { frame, .. }) = frames.try_take() {
                latest.recycle(frame.into_inner());
            }
            resync.mark_stale();
            pacer.note_paused();
            capture_pace.set_target_interval(ACTIVE_INTERVAL);
            last_frame_at = None;
            if let Some(overlay) = &mut overlay {
                overlay.hide();
            }
            if idle_trim.should_trim_on_idle() {
                if let Some(overlay) = &mut overlay {
                    overlay.release_buffers();
                }
                if let Some(engine) = &mut gpu {
                    engine.trim_scratch();
                }
                latest.trim_idle();
            }
            live.note_idle_or_paused(Status::Paused, true);
            tell(Status::Paused, &mut status);
            match frames.recv_timeout(WATCH_POLL_SLICE) {
                Ok(event) if !paused.load(Ordering::Relaxed) => {
                    // Unpaused mid-sleep and a fresh frame arrived: process immediately.
                    last_frame_at = Some(Instant::now());
                    event
                }
                Ok(FrameEvent::Gpu { frame, .. }) => {
                    latest.recycle(frame.into_inner());
                    continue;
                }
                Ok(FrameEvent::Cpu(_)) | Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
        } else {
            match frames.recv_timeout(WATCH_POLL_SLICE) {
                Ok(event) if !paused.load(Ordering::Relaxed) => {
                    last_frame_at = Some(Instant::now());
                    event
                }
                Ok(dropped) => {
                    if let FrameEvent::Gpu { frame, .. } = dropped {
                        latest.recycle(frame.into_inner());
                    }
                    continue;
                }
                Err(RecvTimeoutError::Timeout) => {
                    if paused.load(Ordering::Relaxed) {
                        continue;
                    }
                    if last_frame_at.is_some_and(|t| t.elapsed() < NO_FRAME_TIMEOUT) {
                        continue;
                    }
                    resync.mark_stale();
                    pacer.reset();
                    capture_pace.set_target_interval(ACTIVE_INTERVAL);
                    if let Some(overlay) = &mut overlay {
                        overlay.hide();
                    }
                    if idle_trim.should_trim_on_idle() {
                        if let Some(overlay) = &mut overlay {
                            overlay.release_buffers();
                        }
                        if let Some(engine) = &mut gpu {
                            engine.trim_scratch();
                        }
                        latest.trim_idle();
                    }
                    let now = trouble.clone().map_or(Status::NoGame, Status::Failed);
                    live.note_idle_or_paused(now.clone(), false);
                    tell(now, &mut status);
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
        };
        idle_trim.note_active();
        let now = Instant::now();
        let (origin, in_front, size, frame_changed, diff_changed, inspected, backend) = match event
        {
            FrameEvent::Gpu {
                origin,
                in_front,
                size,
                frame,
            } => {
                let tex = frame.into_inner();
                let needs_init = gpu.as_ref().is_none_or(|e| !e.same_device(&tex.device));
                let mut init_err: Option<String> = None;
                if needs_init {
                    match reader.gpu_on_device(tex.device.clone(), tex.context.clone()) {
                        Ok(engine) => {
                            let adapter = engine.adapter_name().map(str::to_owned);
                            live.set_gpu_backend_info(adapter.clone(), None);
                            trail.note(
                                clock(),
                                format!(
                                    "backend: gpu; adapter {}",
                                    adapter.as_deref().unwrap_or("unknown")
                                ),
                            );
                            logged_cpu_fallback = None;
                            gpu = Some(engine);
                            resync.mark_stale();
                        }
                        Err(err) => {
                            let reason = format!("gpu init failed: {err}");
                            let adapter = crate::gpu::adapter_name(&tex.device);
                            gpu = None;
                            gpu_fallback.disable(reason.clone());
                            live.set_gpu_backend_info(adapter.clone(), Some(reason.clone()));
                            trail.note(
                                clock(),
                                format!(
                                    "backend: cpu; adapter {}; fallback {reason}",
                                    adapter.as_deref().unwrap_or("unknown")
                                ),
                            );
                            logged_cpu_fallback = Some(reason.clone());
                            init_err = Some(reason);
                        }
                    }
                }
                let diff_areas = diff_areas_for_screen(&last_read);
                let diff_outcome = gpu
                    .as_mut()
                    .map(|engine| engine.accept_incoming_in_areas(Arc::clone(&tex), diff_areas));
                match diff_outcome {
                    Some(Ok((diff_changed, prev))) => {
                        if let Some(prev) = prev {
                            latest.recycle(prev);
                        }
                        if resync.should_inspect(diff_changed) {
                            let tops = listing.tops().to_vec();
                            let engine = gpu.as_mut().expect("gpu engine initialized");
                            last_read = inspect_gpu(&reader, &mut standing, engine, &tops);
                            resync.mark_synced();
                            last_list_marks = None;
                            (
                                origin,
                                in_front,
                                size,
                                true,
                                diff_changed,
                                true,
                                CaptureBackend::Gpu,
                            )
                        } else {
                            (
                                origin,
                                in_front,
                                size,
                                false,
                                false,
                                false,
                                CaptureBackend::Gpu,
                            )
                        }
                    }
                    Some(Err(err)) => {
                        let reason = format!("gpu diff failed: {err}");
                        let adapter = gpu
                            .as_ref()
                            .and_then(|e| e.adapter_name().map(str::to_owned))
                            .or_else(|| crate::gpu::adapter_name(&tex.device));
                        gpu = None;
                        gpu_fallback.disable(reason.clone());
                        live.set_gpu_backend_info(adapter.clone(), Some(reason.clone()));
                        trail.note(
                            clock(),
                            format!(
                                "backend: cpu; adapter {}; fallback {reason}",
                                adapter.as_deref().unwrap_or("unknown")
                            ),
                        );
                        logged_cpu_fallback = Some(reason);
                        if let Ok(img) = tex.readback_full_rgb() {
                            let frame = Arc::new(img);
                            live.set_cpu_frame(Some(Arc::clone(&frame)));
                            let size = frame.dimensions();
                            let tops = listing.tops().to_vec();
                            last_read = inspect_cpu(&reader, &mut standing, &frame, &tops);
                            last_list_marks = None;
                            resync.mark_synced();
                            (
                                origin,
                                in_front,
                                size,
                                true,
                                true,
                                true,
                                CaptureBackend::Cpu,
                            )
                        } else {
                            last_read = ReadScreen::Other;
                            last_list_marks = None;
                            (
                                origin,
                                in_front,
                                size,
                                false,
                                false,
                                false,
                                CaptureBackend::Cpu,
                            )
                        }
                    }
                    None => {
                        let reason = init_err
                            .or_else(|| gpu_fallback.reason())
                            .unwrap_or_else(|| "gpu engine unavailable".to_owned());
                        if logged_cpu_fallback.as_deref() != Some(reason.as_str()) {
                            let adapter = crate::gpu::adapter_name(&tex.device);
                            gpu_fallback.disable(reason.clone());
                            live.set_gpu_backend_info(adapter.clone(), Some(reason.clone()));
                            trail.note(
                                clock(),
                                format!(
                                    "backend: cpu; adapter {}; fallback {reason}",
                                    adapter.as_deref().unwrap_or("unknown")
                                ),
                            );
                            logged_cpu_fallback = Some(reason);
                        }
                        if let Ok(img) = tex.readback_full_rgb() {
                            let frame = Arc::new(img);
                            live.set_cpu_frame(Some(Arc::clone(&frame)));
                            let size = frame.dimensions();
                            let tops = listing.tops().to_vec();
                            last_read = inspect_cpu(&reader, &mut standing, &frame, &tops);
                            last_list_marks = None;
                            resync.mark_synced();
                            (
                                origin,
                                in_front,
                                size,
                                true,
                                true,
                                true,
                                CaptureBackend::Cpu,
                            )
                        } else {
                            last_read = ReadScreen::Other;
                            last_list_marks = None;
                            (
                                origin,
                                in_front,
                                size,
                                false,
                                false,
                                false,
                                CaptureBackend::Cpu,
                            )
                        }
                    }
                }
            }
            FrameEvent::Cpu(shot) => {
                let reason = gpu_fallback
                    .reason()
                    .unwrap_or_else(|| "gpu capture unavailable".to_owned());
                if logged_cpu_fallback.as_deref() != Some(reason.as_str()) {
                    live.set_gpu_backend_info(None, Some(reason.clone()));
                    trail.note(clock(), format!("backend: cpu; fallback {reason}"));
                    logged_cpu_fallback = Some(reason);
                }
                let frame = Arc::new(shot.image);
                live.set_cpu_frame(Some(Arc::clone(&frame)));
                let size = frame.dimensions();
                let tops = listing.tops().to_vec();
                last_read = inspect_cpu(&reader, &mut standing, &frame, &tops);
                last_list_marks = None;
                resync.mark_synced();
                (
                    shot.origin,
                    shot.in_front,
                    size,
                    true,
                    true,
                    true,
                    CaptureBackend::Cpu,
                )
            }
        };

        let recorded = matches!(last_read, ReadScreen::Record { .. });
        let is_list = matches!(last_read, ReadScreen::List { .. });
        let shows = match (recorded, is_list) {
            (true, _) => Shows::Record,
            (false, true) => Shows::List,
            (false, false) => Shows::Other,
        };
        let since = up.see(shows, now, clock());
        record_since = recorded.then(|| record_since.unwrap_or(now));

        let record_opt = match &last_read {
            ReadScreen::Record { battle } => battle.clone(),
            _ => None,
        };
        if let Some(battle) = steady.see(record_opt, now) {
            let saved = store.keep(battle).map_err(records)?;
            fresh = saved.new;
            // The row the record was opened from, where the list showed just before it: the
            // row's time is the battle's.
            let opponent = if battle.user_attacked {
                &battle.defender
            } else {
                &battle.attacker
            };
            let fight = Fight {
                attacked: battle.user_attacked,
                won: battle.attacker_won == battle.user_attacked,
                opponent: match &opponent.plate {
                    Some(name) => store.known(name).map_err(records)?,
                    None => None,
                },
            };
            let row = record_since.and_then(|shown| listing.opened(shown, fight, saved.id));
            let linked = row.is_some();
            let (battle, new, list) = (saved.id, saved.new, listing.trail(true));
            trail.note(
                clock(),
                format!("record: battle {battle} (new {new}) of {fight:?}; {list}; row {row:?}"),
            );
            listing.clear_pressed();
            if let Some(row) = row {
                store.link(row, saved.id).map_err(records)?;
            }
            if saved.new || linked {
                report(
                    status.clone(),
                    Some(Update::Battles(store.battles().map_err(records)?)),
                );
            }
            // What is counselled may change with the battle just kept.
            if saved.new
                && let Some(mut opponent) = counselled.take()
            {
                let (front, who) = (&opponent.front, Who::of(opponent.name.as_ref()));
                let bias = SheetBiasPolicy::from_u8(sheet_bias.load(Ordering::Relaxed));
                opponent.counsel = store
                    .counsel_with(front, who, clock(), bias)
                    .map_err(records)?;
                trail.note(clock(), opponent.trail());
                live.set_opponent(Some(&opponent));
                report(status.clone(), Some(Update::Opponent(opponent.clone())));
                counselled = Some(opponent);
            }
        }

        let mut screen = recorded.then_some(Screen::Record {
            kept: steady.told(),
        });
        let mut marks = Vec::new();
        if recorded {
            marks = guide::for_record(match (steady.told(), fresh) {
                (false, _) => Words::Reading,
                (true, true) => Words::Kept,
                (true, false) => Words::Known,
            });
        }
        if let ReadScreen::List {
            rows,
            picture,
            pressed,
        } = &last_read
        {
            screen = Some(Screen::List);
            // On unchanged frames where the list already settled, reuse cached badges without
            // re-querying SQLite; if still settling (first frame or after jump/scroll onto
            // new rows), advance `listing.see` on the next tick.
            if frame_changed || last_list_marks.is_none() || !listing.settled() {
                let told = listing.see(&store, rows, picture, since, clock(), now);
                if let Some(read) = told.map_err(records)? {
                    let list_marks = guide::for_list(&read, since.is_some());
                    let list = listing.trail(false);
                    trail.note(clock(), format!("list: up since {since:?}; {list}"));
                    last_list_marks = Some(list_marks);
                    if listing.take_linked() {
                        report(
                            status.clone(),
                            Some(Update::Battles(store.battles().map_err(records)?)),
                        );
                    }
                }
            }
            if let Some(cached) = &last_list_marks {
                marks = cached.clone();
            }
            if frame_changed {
                listing.press(*pressed, now);
            }
        } else {
            listing.miss(recorded);
        }
        if is_list || record_since == Some(now) {
            listing.point(overlay.as_ref().and_then(|_| pointer(origin, size)));
        }

        let (dialog, forming_ref) = match &last_read {
            ReadScreen::Opponent { front, name } => {
                if frame_changed {
                    met = Some((*front, name.clone()));
                }
                (Some(*front), None)
            }
            ReadScreen::Formation(shown) => (None, Some(shown)),
            _ => (None, None),
        };
        match &last_read {
            ReadScreen::Formation(_) => {}
            ReadScreen::Other => visit.away(now),
            _ => visit.closed(),
        }
        if dialog.is_some() {
            screen = Some(Screen::Opponent);
        } else if forming_ref.is_some() {
            screen = Some(Screen::Formation);
        }
        if let Some(front) = dialog.or(forming_ref.map(|shown| shown.front)) {
            let name = met.as_ref().filter(|(met, _)| *met == front);
            let name = name.and_then(|(_, name)| name.clone());
            let same = |known: &Opponent| {
                known.front == front
                    && named_alike(known.name.as_ref(), name.as_ref())
                    && known.counsel.holds(clock())
            };
            let aoi_mtime = || {
                aoi::latest()
                    .and_then(|path| std::fs::metadata(path).ok())
                    .and_then(|meta| meta.modified().ok())
            };
            if !counselled.as_ref().is_some_and(same) {
                let held = aoi::held().ok();
                roll = guide::roll(held.as_deref().unwrap_or_default(), students);
                roll_mtime = aoi_mtime();
                let bias = SheetBiasPolicy::from_u8(sheet_bias.load(Ordering::Relaxed));
                let counsel = store
                    .counsel_with(&front, Who::of(name.as_ref()), clock(), bias)
                    .map_err(records)?;
                let opponent = Opponent {
                    front,
                    name,
                    counsel,
                    held: held.map(|held| held.iter().filter_map(|one| one.id).collect()),
                };
                trail.note(clock(), opponent.trail());
                live.set_opponent(Some(&opponent));
                report(status.clone(), Some(Update::Opponent(opponent.clone())));
                counselled = Some(opponent);
            } else if forming_ref.is_some() {
                let current_mtime = aoi_mtime();
                if current_mtime != roll_mtime {
                    let held = aoi::held().ok();
                    roll = guide::roll(held.as_deref().unwrap_or_default(), students);
                    roll_mtime = current_mtime;
                }
            }
            if let Some(opponent) = &counselled {
                let chosen = chosen.lock().unwrap_or_else(PoisonError::into_inner);
                let choice = chosen.as_ref().filter(|choice| choice.of(opponent));
                let behind = choice.map(|choice| choice.rest);
                marks = match forming_ref {
                    Some(shown) => guide::for_formation(
                        shown,
                        behind,
                        choice.and_then(|choice| choice.attack),
                        visit.enter(shown, &roll, now),
                        &roll,
                    ),
                    None => behind.map_or_else(Vec::new, guide::for_opponent),
                };
            }
        }
        match &last_read {
            ReadScreen::Standby { team, turned } => {
                screen = Some(Screen::Standby);
                let chosen = chosen.lock().unwrap_or_else(PoisonError::into_inner);
                let choice = counselled
                    .as_ref()
                    .and_then(|opponent| chosen.as_ref().filter(|choice| choice.of(opponent)));
                let attack = choice.and_then(|choice| choice.attack);
                let (told, line) = standing.see(team, *turned, attack);
                marks = told;
                if let Some(line) = line {
                    trail.note(clock(), line);
                }
            }
            _ => standing.away(),
        }
        let mut ranking_settling = false;
        if let ReadScreen::Ranking { rows } = &last_read {
            screen = Some(Screen::Ranking);
            if let Some((_, last_seen)) = ranking_session
                && now.saturating_duration_since(last_seen) > RANKING_SESSION_GAP
            {
                ranking_tracker.reset();
                ranking_session = None;
            }
            if frame_changed
                || last_ranking_marks.is_none()
                || !ranking_tracker.all_visible_complete(rows)
            {
                let step = ranking_tracker.see(rows);
                if !step.updated.is_empty() {
                    let now_clock = clock();
                    let sid = match ranking_session {
                        Some((id, _)) => id,
                        None => store.start_ranking_session(now_clock).map_err(records)?,
                    };
                    ranking_session = Some((sid, now));
                    for entry in &step.updated {
                        store
                            .record_ranking_row(sid, entry, now_clock)
                            .map_err(records)?;
                    }
                    let snap = store.latest_ranking().map_err(records)?;
                    report(Status::Watching(screen), Some(Update::Ranking(snap)));
                    trail.note(
                        now_clock,
                        format!(
                            "ranking: session {sid} observed {}/100 updated {}",
                            step.observed_count,
                            step.updated.len()
                        ),
                    );
                } else if let Some((sid, _)) = ranking_session {
                    ranking_session = Some((sid, now));
                }
                last_ranking_marks = Some(guide::for_ranking(&step.visible, step.observed_count));
            }
            if let Some(cached) = &last_ranking_marks {
                marks = cached.clone();
            }
            ranking_settling = !ranking_tracker.all_visible_complete(rows);
        } else {
            last_ranking_marks = None;
            if let Some((_, last_seen)) = ranking_session
                && now.saturating_duration_since(last_seen) > RANKING_SESSION_GAP
            {
                ranking_tracker.reset();
                ranking_session = None;
            }
        }
        let overlay_on = overlay_enabled.load(Ordering::Relaxed);
        if let Some(overlay) = &mut overlay {
            match origin {
                Some(origin) if overlay_on && in_front => overlay.show(&marks, origin, size),
                _ => overlay.hide(),
            }
        }
        let overlay_visible =
            overlay_on && overlay.is_some() && origin.is_some() && in_front && !marks.is_empty();
        let shown_marks: &[Mark] = if overlay_on { &marks } else { &[] };
        if let Some(rates) = live.record_frame(FrameObservation {
            origin,
            size,
            in_front,
            backend,
            frame_changed: diff_changed,
            inspected,
            now,
            screen,
            marks: shown_marks,
            overlay_visible,
            diagnostics: frame_changed.then(|| diagnostics_for(&last_read)),
        }) && last_stats_trail
            .is_none_or(|prev| now.saturating_duration_since(prev) >= STATS_TRAIL_INTERVAL)
        {
            trail.note(
                clock(),
                format!(
                    "stats: backend {} frames {}/s diff {}/s inspect {}/s",
                    backend.as_str(),
                    rates.frames_per_sec,
                    rates.diff_changed_per_sec,
                    rates.inspect_per_sec
                ),
            );
            last_stats_trail = Some(now);
        }
        let settling = match screen {
            Some(Screen::List) => !listing.settled() || last_list_marks.is_none(),
            Some(Screen::Record { kept }) => !kept,
            Some(Screen::Ranking) => ranking_settling,
            _ => false,
        };
        let pace_mode = pacer.update(
            PaceInput {
                paused: paused.load(Ordering::Relaxed),
                in_front,
                screen,
                changed: frame_changed,
                settling,
            },
            now,
        );
        capture_pace.set_target_interval(pace_mode.interval().unwrap_or(ACTIVE_INTERVAL));
        tell(Status::Watching(screen), &mut status);
    }
}

#[cfg(test)]
mod tests {
    use std::{
        path::Path,
        time::{Duration, Instant},
    };

    use image::{GrayImage, Luma};

    use super::Listing;
    use crate::{
        history::{Battle, Fighter, Party, Plate},
        list::{Ago, Row, Shown, Unit},
        listing::{Band, Fight},
        store::Store,
    };

    /// A name of `strokes` upright strokes.
    fn plate(strokes: u32) -> Plate {
        let mut drawn = GrayImage::new(80, 32);
        for stroke in 0..strokes {
            for y in 4..28 {
                for x in 0..4 {
                    drawn.put_pixel(4 + stroke * 12 + x, y, Luma([255]));
                }
            }
        }
        Plate(drawn)
    }

    /// A row with its top at `top`: a defense won `minutes` ago against the player of a name.
    fn shown(top: f32, name: u32, minutes: u32) -> Shown {
        let ago = Ago {
            count: minutes,
            unit: Unit::Minute,
        };
        Shown {
            top,
            row: Some(Row {
                attacked: false,
                won: true,
                opponent: Some(plate(name)),
                ago,
            }),
        }
    }

    /// The record of a defense the user won against the player of a name.
    fn record(name: u32) -> Battle {
        let party = |strokes: u32, first: i64| Party {
            plate: Some(plate(strokes)),
            team: [0, 1, 2, 3, 4, 5].map(|n| Fighter {
                student: first + n,
                damage: 100 + n as u32,
            }),
        };
        Battle {
            attacker: party(name, 10000),
            defender: party(1, 20000),
            attacker_won: false,
            user_attacked: false,
        }
    }

    #[test]
    fn a_record_is_the_row_whose_button_was_pressed_though_the_list_dims_under_it() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let start = Instant::now();
        let after = |millis: u64| start + Duration::from_millis(millis);
        let mut listing = Listing::default();
        let rows = [shown(398.0, 5, 1), shown(572.0, 7, 9)];
        // The list comes up: told once two frames read the same, no record read yet.
        assert_eq!(
            listing
                .see(&store, &rows, &[], Some(1000), 1000, start)
                .unwrap(),
            None,
            "one frame is not enough"
        );
        let told = listing.see(&store, &rows, &[], Some(1000), 1000, after(100));
        assert_eq!(told.unwrap(), Some(vec![(398.0, false), (572.0, false)]));
        // The first row's button is pressed. The record comes up over the list, which dims:
        // a frame reads its rows as they are not, then for some frames it shows no row in
        // full.
        listing.point(Some((1750.0, 480.0)));
        let faint = [shown(398.0, 2, 3), shown(572.0, 3, 4)];
        let told = listing.see(&store, &faint, &[], Some(1000), 1000, after(150));
        assert_eq!(told.unwrap(), None, "nothing is told of it");
        listing.point(Some((1750.0, 480.0)));
        for frame in 2..5 {
            let dimmed = listing.see(&store, &[], &[], Some(1000), 1000, after(frame * 100));
            assert_eq!(dimmed.unwrap(), None, "nothing to tell");
            listing.point(Some((1750.0, 480.0)));
        }
        // The record is read: the user defended and won against the first row's player.
        listing.miss(true);
        let battle = store.keep(&record(5)).unwrap();
        let fight = Fight {
            attacked: false,
            won: true,
            opponent: store.known(&plate(5)).unwrap(),
        };
        let first = store.listed(0).unwrap()[0].id;
        assert_eq!(listing.opened(after(600), fight, battle.id), Some(first));
        assert_eq!(
            listing.opened(after(60_000), fight, battle.id),
            None,
            "a record that shows long after the list is no row's"
        );
        // Back on the list, the row tells that its record is read.
        store.link(first, battle.id).unwrap();
        listing
            .see(&store, &rows, &[], Some(1000), 1002, after(2000))
            .unwrap();
        let told = listing.see(&store, &rows, &[], Some(1000), 1002, after(2100));
        assert_eq!(told.unwrap(), Some(vec![(398.0, true), (572.0, false)]));
    }

    #[test]
    fn the_rows_are_told_as_the_list_moves_under_them() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let start = Instant::now();
        let mut frame = 0;
        let mut listing = Listing::default();
        let mut see = |listing: &mut Listing, rows: &[Shown]| {
            frame += 1;
            let now = start + Duration::from_millis(frame * 100);
            listing
                .see(&store, rows, &[], Some(1000), 1000, now)
                .unwrap()
        };
        // Rows from the tops down: the names of so many strokes, as many minutes ago.
        let tops = [516.0, 691.0, 866.0];
        let rows = |names: &[u32]| -> Vec<Shown> {
            let row = |(top, name): (&f32, &u32)| shown(*top, *name, *name);
            tops.iter().zip(names).map(row).collect()
        };
        see(&mut listing, &rows(&[2, 3, 4]));
        see(&mut listing, &rows(&[2, 3, 4]));
        // The list moves up by a row: the two rows seen before are told at once, where they
        // are now; the row that came into sight, a frame later.
        let moved = rows(&[3, 4, 5]);
        assert_eq!(
            see(&mut listing, &moved),
            Some(vec![(516.0, false), (691.0, false)])
        );
        assert_eq!(see(&mut listing, &moved).map(|told| told.len()), Some(3));
        let ids: Vec<i64> = store.listed(0).unwrap().iter().map(|row| row.id).collect();
        let above: Vec<Option<i64>> = store
            .listed(0)
            .unwrap()
            .iter()
            .map(|row| row.above)
            .collect();
        assert_eq!(ids.len(), 4, "four rows, none twice");
        assert_eq!(above, [None, Some(ids[0]), Some(ids[1]), Some(ids[2])]);
        // The row the list's top cuts now is the first one kept: its button shows still,
        // and a record opened from there is its record.
        let battle = store.keep(&record(2)).unwrap();
        let fight = Fight {
            attacked: false,
            won: true,
            opponent: store.known(&plate(2)).unwrap(),
        };
        listing.point(Some((1750.0, 450.0)));
        let now = start + Duration::from_millis(1000);
        assert_eq!(listing.opened(now, fight, battle.id), Some(ids[0]));
        // The list jumps: nothing is told of rows no frame before showed.
        assert_eq!(see(&mut listing, &rows(&[6, 7])), None);
    }

    #[test]
    fn a_row_keeps_what_it_was_told_while_a_press_hides_it() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let start = Instant::now();
        let after = |millis: u64| start + Duration::from_millis(millis);
        let mut listing = Listing::default();
        let rows = [shown(398.0, 5, 1), shown(572.0, 7, 9)];
        listing
            .see(&store, &rows, &[], Some(1000), 1000, start)
            .unwrap();
        let told = listing.see(&store, &rows, &[], Some(1000), 1000, after(100));
        assert_eq!(told.unwrap().map(|told| told.len()), Some(2));
        // The ring a press draws lies over the first row: it does not read, then reads as
        // another name.
        let pressed = [
            Shown {
                top: 398.0,
                row: None,
            },
            shown(572.0, 7, 9),
        ];
        let told = listing.see(&store, &pressed, &[], Some(1000), 1000, after(200));
        assert_eq!(told.unwrap(), Some(vec![(398.0, false), (572.0, false)]));
        let pressed = [shown(398.0, 6, 1), shown(572.0, 7, 9)];
        for frame in 3..5 {
            let told = listing.see(&store, &pressed, &[], Some(1000), 1000, after(frame * 100));
            assert_eq!(told.unwrap(), Some(vec![(398.0, false), (572.0, false)]));
        }
        assert_eq!(store.listed(0).unwrap().len(), 2, "no row is made of it");
        assert_eq!(
            store.known(&plate(6)).unwrap(),
            None,
            "misread opponent during press ring must not insert into players"
        );
        let battle = store.keep(&record(5)).unwrap();
        let fight = Fight {
            attacked: false,
            won: true,
            opponent: store.known(&plate(5)).unwrap(),
        };
        let first = store.listed(0).unwrap()[0].id;
        assert_eq!(listing.opened(after(700), fight, battle.id), Some(first));
    }

    #[test]
    fn a_choice_is_of_the_opponent_it_was_made_for() {
        use super::{Choice, Opponent};
        use crate::{opponent::Front, store::Counsel};
        let front = Front {
            first: 1,
            specials: [2, 3],
        };
        let opponent = |front: Front, name: Option<u32>| Opponent {
            front,
            name: name.map(plate),
            counsel: Counsel::default(),
            held: None,
        };
        let choice = Choice {
            front,
            name: Some(plate(5)),
            rest: [4, 5, 6],
            attack: None,
        };
        assert!(choice.of(&opponent(front, Some(5))));
        assert!(!choice.of(&opponent(front, Some(3))), "another name");
        assert!(!choice.of(&opponent(front, None)), "no name");
        let other = Front { first: 9, ..front };
        assert!(!choice.of(&opponent(other, Some(5))), "another front");
    }

    #[test]
    fn the_attack_screen_is_marked_for_the_attack_chosen_and_written_down_once() {
        use super::Standing;
        use crate::{
            guide::{Mark, Words},
            standby::Place,
        };
        let mut standing = Standing::default();
        let team = [1, 2, 3, 4, 21, 22].map(Place::Student);
        // No attack chosen: nothing is marked; the team is written down, once.
        let (marks, line) = standing.see(&team, false, None);
        assert_eq!(marks, []);
        assert!(line.is_some_and(|line| line.contains("attack None")));
        assert_eq!(standing.see(&team, false, None).1, None, "once");
        // An attack chosen that has the last two strikers the other way round.
        let attack = Some([1, 2, 4, 3, 21, 22]);
        let (marks, line) = standing.see(&team, false, attack);
        assert!(matches!(marks[..], [Mark::Swap(..), Mark::Note { .. }]));
        assert!(line.is_some_and(|line| line.contains("Swap(2, 3)")));
        let (marks, line) = standing.see(&team, false, attack);
        assert_eq!(
            (marks.len(), line),
            (2, None),
            "marked in every frame, written once"
        );
        // The two dragged onto each other.
        let dragged = [1, 2, 4, 3, 21, 22].map(Place::Student);
        let (marks, line) = standing.see(&dragged, false, attack);
        let fits = |marks: &[Mark]| {
            matches!(
                marks[..],
                [Mark::Note {
                    words: Words::Fits,
                    ..
                }]
            )
        };
        assert!(fits(&marks) && line.is_some_and(|line| line.contains("Fits")));
        // Away from the screen and back: written down anew.
        standing.away();
        assert!(standing.see(&dragged, false, attack).1.is_some());
        // ホシノ（臨戦） has two ids and one name: the attack's under either.
        let team = [10098, 2, 3, 4, 21, 22].map(Place::Student);
        let (marks, _) = standing.see(&team, false, Some([10099, 2, 3, 4, 21, 22]));
        assert!(fits(&marks), "{marks:?}");
    }

    #[test]
    fn an_attack_screen_turned_to_the_specials_has_its_button_marked() {
        use super::Standing;
        use crate::{guide::Mark, standby::Place};
        let mut standing = Standing::default();
        // Turned to the specials the screen names no striker: nobody is told.
        let nobody = [Place::Untold; 6];
        let attack = Some([1, 2, 3, 4, 21, 22]);
        // No attack chosen: nothing is marked, as on the screen that shows the strikers.
        let (marks, line) = standing.see(&nobody, true, None);
        assert_eq!(marks, []);
        assert!(line.is_some_and(|line| line.contains("turned to the specials")));
        // An attack chosen: the button that turns the screen back, and no words.
        let (marks, line) = standing.see(&nobody, true, attack);
        assert!(matches!(marks[..], [Mark::Pick(_, _)]), "{marks:?}");
        assert!(line.is_some_and(|line| line.contains("turned to the specials")));
        assert_eq!(standing.see(&nobody, true, attack).1, None, "written once");
        // Turned back, with a name not read yet: nothing is told, and nothing marked.
        let (marks, line) = standing.see(&nobody, false, attack);
        assert_eq!(marks, []);
        assert!(line.is_some_and(|line| !line.contains("turned")));
    }

    #[test]
    fn the_pointer_tells_nothing_before_a_row_is_told() {
        let mut listing = Listing::default();
        listing.point(Some((1750.0, 480.0)));
        let fight = Fight {
            attacked: false,
            won: true,
            opponent: None,
        };
        assert_eq!(listing.opened(Instant::now(), fight, 1), None);
    }

    /// A name whose strokes stand where the bits of `name` are set (1 to 63).
    fn named(name: u32) -> Plate {
        let mut drawn = GrayImage::new(80, 32);
        for stroke in (0..6).filter(|bit| name >> bit & 1 == 1) {
            for y in 4..28 {
                for x in 0..4 {
                    drawn.put_pixel(4 + stroke * 12 + x, y, Luma([255]));
                }
            }
        }
        Plate(drawn)
    }

    /// A battle of the game's list: the opponent's name (0 for an anonymous one), whether
    /// the user attacked and won, and how many seconds before the first look it was.
    type Fought = (u32, bool, bool, i64);
    const HOUR: i64 = 3600;
    const DAY: i64 = 86400;
    /// A list from the newest battle down: the same opponent beaten twice within the hour
    /// (rows that tell the same, side by side), and the players 5 and 6 fought day after
    /// day in the same order (rows that tell the same but for the day).
    const LIST: [Fought; 18] = [
        (1, true, true, 120),
        (1, true, false, 400),
        (2, false, true, 3000),
        (0, false, true, 4 * HOUR),
        (3, true, true, 9 * HOUR),
        (3, true, true, 9 * HOUR + 60),
        (4, false, false, 20 * HOUR),
        (5, true, true, DAY + 3000),
        (6, true, true, DAY + 3600),
        (7, false, true, DAY + 9000),
        (5, true, true, 2 * DAY + 3000),
        (6, true, true, 2 * DAY + 3600),
        (8, false, false, 2 * DAY + 9000),
        (5, true, true, 3 * DAY + 3000),
        (6, true, true, 3 * DAY + 3600),
        (9, true, false, 3 * DAY + 5000),
        (9, true, false, 3 * DAY + 5100),
        (10, true, true, 5 * DAY),
    ];
    /// When the first look is (seconds since 1970).
    const FIRST: i64 = 1_000_000;

    /// What the game writes of a battle so many seconds ago.
    fn ago(seconds: i64) -> Ago {
        let (count, unit) = match seconds {
            ..HOUR => (seconds / 60, Unit::Minute),
            HOUR..DAY => (seconds / HOUR, Unit::Hour),
            _ => (seconds / DAY, Unit::Day),
        };
        Ago {
            count: count as u32,
            unit,
        }
    }

    /// The rows in full sight of a list that came up `later` seconds after the first look
    /// and is scrolled `down` pixels.
    fn sight(list: &[Fought], later: i64, down: f32) -> Vec<Shown> {
        let row = |(at, &(name, attacked, won, age)): (usize, &Fought)| {
            let top = 396.0 + at as f32 * 174.7 - down;
            (387.0..=884.0).contains(&top).then(|| Shown {
                top,
                row: Some(Row {
                    attacked,
                    won,
                    opponent: (name > 0).then(|| named(name)),
                    ago: ago(age + later),
                }),
            })
        };
        list.iter().enumerate().filter_map(row).collect()
    }

    /// The picture of a list scrolled `down` pixels (see `list::picture`): a row's lines
    /// are as bright as its fight says, the lines between two rows white.
    fn drawn(list: &[Fought], down: f32) -> Vec<Band> {
        let line = |line: usize| {
            let at = line as f32 + 387.0 - 396.0 + down;
            let row = list.get((at / 174.7).floor() as usize);
            match row.filter(|_| at >= 0.0 && at.rem_euclid(174.7) < 165.0) {
                Some(&(name, attacked, won, _)) => {
                    [(name * 37 + u32::from(attacked) * 101 + u32::from(won) * 53) as u8; 12]
                }
                None => [255; 12],
            }
        };
        (0..662).map(line).collect()
    }

    /// Shows a list that comes up `later` seconds after the first look, scrolled frame by
    /// frame as `scroll` says: whether the record of each row in the last frame is read.
    fn look(
        listing: &mut Listing,
        store: &Store,
        list: &[Fought],
        later: i64,
        scroll: impl Iterator<Item = f32>,
    ) -> Vec<bool> {
        let start = Instant::now();
        let mut told = None;
        listing.miss(false);
        for (frame, down) in scroll.enumerate() {
            let now = start + Duration::from_millis(frame as u64 * 100);
            let (since, clock) = (FIRST + later, FIRST + later + frame as i64 / 10);
            let (rows, picture) = (sight(list, later, down), drawn(list, down));
            told = listing
                .see(store, &rows, &picture, Some(since), clock, now)
                .unwrap();
        }
        told.iter().flatten().map(|(_, read)| *read).collect()
    }

    /// The list scrolled from `from` to `to` pixels, `step` a frame, and left there for
    /// two frames more.
    fn scrolled(from: f32, to: f32, step: f32) -> impl Iterator<Item = f32> {
        let frames = ((to - from) / step).abs() as usize;
        let at = move |frame: usize| from + (to - from).signum() * step * frame as f32;
        (0..=frames).map(at).chain([to, to])
    }

    /// The fights the rows of a list tell, from the top.
    fn fights(store: &Store, list: &[Fought]) -> Vec<Fight> {
        let fight = |&(name, attacked, won, _): &Fought| Fight {
            attacked,
            won,
            opponent: (name > 0).then(|| store.known(&named(name)).unwrap().expect("met")),
        };
        list.iter().map(fight).collect()
    }

    /// The rows kept, in runs of rows that stand side by side, each from its top: what
    /// they tell.
    fn runs(store: &Store) -> Vec<Vec<Fight>> {
        let rows = store.listed(0).unwrap();
        let under = |id: i64| rows.iter().find(|row| row.above == Some(id));
        let run = |top: &crate::listing::Listed| {
            let rest = std::iter::successors(under(top.id), |row| under(row.id));
            std::iter::once(top)
                .chain(rest)
                .map(|row| row.fight)
                .collect()
        };
        rows.iter()
            .filter(|row| row.above.is_none())
            .map(run)
            .collect()
    }

    #[test]
    fn a_list_scrolled_through_is_kept_as_it_stands() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let mut listing = Listing::default();
        let scroll = [0.0; 3].into_iter().chain(scrolled(0.0, 2500.0, 25.0));
        look(&mut listing, &store, &LIST, 0, scroll);
        assert_eq!(
            runs(&store),
            [fights(&store, &LIST)],
            "one run, each row once"
        );
        // The record of the second row is read.
        let read = store.keep(&record(1)).unwrap();
        store.link(store.listed(0).unwrap()[1].id, read.id).unwrap();
        // An hour on, two battles more: the list is opened anew and scrolled through, a
        // row a frame this time.
        let more = [(11, false, true, 300 - HOUR), (1, true, true, 900 - HOUR)];
        let list = [&more[..], &LIST[..]].concat();
        // At its top: the two new rows, and the row that was on top. Then a row down: the
        // row whose record is read comes into sight, and is told at once.
        let top = look(&mut listing, &store, &list, HOUR, [0.0; 3].into_iter());
        assert_eq!(top, [false, false, false]);
        let down = look(
            &mut listing,
            &store,
            &list,
            HOUR,
            [0.0, 0.0, 174.7].into_iter(),
        );
        assert_eq!(down, [false, false, true]);
        let scroll = [0.0; 3].into_iter().chain(scrolled(0.0, 2900.0, 174.7));
        look(&mut listing, &store, &list, HOUR, scroll);
        assert_eq!(runs(&store), [fights(&store, &list)], "the new rows on top");
    }

    #[test]
    fn a_list_flung_and_scrolled_back_is_kept_as_it_stands() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let mut listing = Listing::default();
        // The top, a fling down to the rows of two days ago, and slowly back up.
        let scroll = [0.0, 0.0, 0.0, 700.0, 1500.0, 1500.0, 1500.0];
        let scroll = scroll.into_iter().chain(scrolled(1500.0, 0.0, 40.0));
        look(&mut listing, &store, &LIST, 0, scroll);
        assert_eq!(runs(&store), [fights(&store, &LIST[..12])]);
        // The day after, the list opens on rows never seen and is flung to the rows that
        // tell what the rows of the day before told then: none is taken for another.
        let more: Vec<Fought> = (0..6)
            .map(|n| (20 + n, false, true, 600 * (n as i64 + 1) - DAY))
            .collect();
        let list = [&more[..], &LIST[..]].concat();
        let scroll = [0.0, 0.0, 2800.0, 2800.0, 2800.0];
        let scroll = scroll.into_iter().chain(scrolled(2800.0, 0.0, 40.0));
        look(&mut listing, &store, &list, DAY, scroll);
        assert_eq!(runs(&store), [fights(&store, &list[..19])]);
    }

    #[test]
    fn of_two_rows_that_tell_the_same_the_one_pressed_has_the_record() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let mut listing = Listing::default();
        // The rows 4 and 5 tell the same: the player 3 beaten twice within the hour.
        look(&mut listing, &store, &LIST, 0, scrolled(0.0, 500.0, 25.0));
        let shown = sight(&LIST, 0, 500.0);
        let tops: Vec<f32> = shown.iter().map(|row| row.top).collect();
        assert_eq!(tops.len(), 3, "the rows 3, 4 and 5");
        let fight = fights(&store, &LIST[..6])[5];
        let twins: Vec<i64> = store
            .listed(0)
            .unwrap()
            .iter()
            .filter(|row| row.fight == fight)
            .map(|row| row.id)
            .collect();
        let now = Instant::now();
        assert_eq!(
            listing.opened(now, fight, 1),
            Some(twins[0]),
            "the upper, unless told"
        );
        // The lower one's button is pressed.
        listing.point(Some((1750.0, tops[2] + 80.0)));
        assert_eq!(listing.opened(now, fight, 1), Some(twins[1]));
    }

    /// A list with three rows that tell the same: the player 3 beaten three times a day ago
    /// (seen on 2026-11-18).
    const THRICE: [Fought; 8] = [
        (1, true, true, 4 * HOUR),
        (2, false, false, 22 * HOUR),
        (3, false, true, DAY + 100),
        (3, false, true, DAY + 200),
        (3, false, true, DAY + 300),
        (4, false, false, DAY + 400),
        (5, true, true, DAY + 500),
        (6, true, true, DAY + 600),
    ];

    #[test]
    fn rows_that_tell_the_same_keep_their_places_as_the_list_moves() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let mut listing = Listing::default();
        // Down slowly, back up faster, down again a hundred pixels a frame: through the
        // places where only two of the three show in full, and no other row.
        let top = [0.0; 3].into_iter();
        let scroll = top
            .chain(scrolled(0.0, 800.0, 25.0))
            .chain(scrolled(800.0, 0.0, 60.0))
            .chain(scrolled(0.0, 800.0, 100.0));
        look(&mut listing, &store, &THRICE, 0, scroll);
        assert_eq!(runs(&store), [fights(&store, &THRICE)], "each row once");
        // Left where the second and the third show in full, the first cut by the list's
        // top: a press on the third opens the third's record, wherever the pointer is.
        look(
            &mut listing,
            &store,
            &THRICE,
            0,
            scrolled(800.0, 375.0, 25.0),
        );
        let thrice: Vec<i64> = store.listed(0).unwrap()[2..5]
            .iter()
            .map(|row| row.id)
            .collect();
        let fight = fights(&store, &THRICE)[2];
        let tops = listing.tops().to_vec();
        assert_eq!(
            tops.len(),
            4,
            "the first of the three (cut), two in full, the row under"
        );
        let now = Instant::now();
        listing.point(Some((1750.0, tops[0] + 100.0)));
        listing.press(Some(tops[2]), now);
        assert_eq!(listing.opened(now, fight, 1), Some(thrice[2]));
        // A press somewhere else since (the list did not move) is the press that counts.
        listing.press(Some(tops[1]), now);
        assert_eq!(listing.opened(now, fight, 1), Some(thrice[1]));
        // The list moved since the press: the press is of no row there now.
        listing.point(None);
        look(
            &mut listing,
            &store,
            &THRICE,
            0,
            scrolled(375.0, 350.0, 25.0),
        );
        assert_eq!(
            listing.opened(now, fight, 1),
            Some(thrice[0]),
            "the first without a record"
        );
    }

    #[test]
    fn two_rows_that_tell_the_same_then_three_are_not_told_one_off() {
        // Seen on 2026-11-18: the second and the third of the three in full sight, then the
        // list a hundred pixels down the screen and all three. By the rows, it had not
        // moved; the third was kept as a fourth such row, and the rows under it cut off.
        let store = Store::open(Path::new(":memory:")).unwrap();
        let mut listing = Listing::default();
        let top = [0.0; 3].into_iter();
        let scroll = top
            .chain(scrolled(0.0, 800.0, 25.0))
            .chain(scrolled(800.0, 375.0, 25.0));
        look(
            &mut listing,
            &store,
            &THRICE,
            0,
            scroll.chain([275.0, 275.0]),
        );
        assert_eq!(runs(&store), [fights(&store, &THRICE)]);
    }

    #[test]
    fn resync_triggers_inspection_on_first_unchanged_frame_after_pause_or_timeout() {
        let mut resync = super::FrameResync::default();
        assert!(
            !resync.should_inspect(false),
            "static frame skips inspect initially"
        );
        assert!(resync.should_inspect(true), "changed frame always inspects");

        // Pause or timeout drops events, marking cached screen state stale.
        resync.mark_stale();
        assert!(
            resync.should_inspect(false),
            "first unchanged frame after resume must inspect GPU"
        );
        // Remains armed until an inspection actually succeeds.
        assert!(
            resync.should_inspect(false),
            "stays armed until mark_synced is called"
        );
        resync.mark_synced();
        assert!(
            !resync.should_inspect(false),
            "subsequent unchanged frames return to fast skip"
        );

        // Resuming on a Changed frame also clears the resync flag once synced.
        resync.mark_stale();
        assert!(resync.should_inspect(true));
        resync.mark_synced();
        assert!(!resync.should_inspect(false));
    }

    #[test]
    fn idle_trim_fires_once_per_idle_period_and_rearms_after_active_frame() {
        let mut trim = super::IdleTrim::default();
        assert!(
            trim.should_trim_on_idle(),
            "first idle/paused tick triggers a trim"
        );
        assert!(
            !trim.should_trim_on_idle(),
            "consecutive paused ticks do not re-trigger trim"
        );
        assert!(
            !trim.should_trim_on_idle(),
            "60Hz paused frames remain suppressed"
        );

        trim.note_active();
        assert!(
            trim.should_trim_on_idle(),
            "idle trimming re-arms after processing an active frame"
        );
        assert!(
            !trim.should_trim_on_idle(),
            "stays suppressed again until the next active frame"
        );
    }

    #[test]
    fn fast_scroll_with_one_row_overlap_tracks_when_confirmed_by_picture() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let start = Instant::now();
        let after = |ms: u64| start + Duration::from_millis(ms);
        let mut listing = Listing::default();

        // Populate DB with the first 6 rows of `LIST` (including row 0) and mark row 2 as read.
        let seed = [0.0; 3].into_iter().chain(scrolled(0.0, 600.0, 25.0));
        look(&mut listing, &store, &LIST, 0, seed);
        let listed_before = store.listed(0).unwrap();
        let count_before = listed_before.len();
        let battle = store.keep(&record(2)).unwrap();
        store.link(listed_before[2].id, battle.id).unwrap();

        // Reopen at top (rows 0, 1, 2 in full sight) and settle.
        listing.miss(false);
        let top_rows = sight(&LIST, 0, 0.0);
        let top_pic = drawn(&LIST, 0.0);
        assert_eq!(top_rows.len(), 3, "rows 0, 1, 2 in full sight");
        listing
            .see(&store, &top_rows, &top_pic, Some(FIRST), FIRST, after(100))
            .unwrap();
        let settled = listing
            .see(&store, &top_rows, &top_pic, Some(FIRST), FIRST, after(116))
            .unwrap()
            .expect("top rows told");
        assert_eq!(settled.len(), 3);
        assert!(settled[2].1, "row 2 is read");

        // Fast mouse-wheel scroll by 2 full rows (349.4 px) in a single frame:
        // now rows 2, 3, 4 are in full sight -> ONLY row 2 overlaps with [0, 1, 2].
        let jumped_rows = sight(&LIST, 0, 349.4);
        let jumped_pic = drawn(&LIST, 0.0 + 349.4);
        assert_eq!(jumped_rows.len(), 3, "rows 2, 3, 4 in full sight");
        let told = listing
            .see(
                &store,
                &jumped_rows,
                &jumped_pic,
                Some(FIRST),
                FIRST,
                after(132),
            )
            .unwrap()
            .expect("1-row overlap confirmed by picture tracks immediately on frame 1");
        assert_eq!(told.len(), 3, "all three known rows carry badges at once");
        assert_eq!(
            told.iter().map(|&(_, read)| read).collect::<Vec<_>>(),
            vec![true, false, false],
            "row 2 keeps read badge while rows 3 and 4 show unread"
        );
        assert_eq!(
            store.listed(0).unwrap().len(),
            count_before,
            "zero extra DB rows inserted"
        );
    }

    #[test]
    fn multi_row_jump_onto_known_rows_marks_immediately_without_db_writes() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let start = Instant::now();
        let after = |ms: u64| start + Duration::from_millis(ms);
        let mut listing = Listing::default();

        // Populate DB with the first 12 rows of `LIST` (including row 0), and link a battle to row 7.
        let seed = [0.0; 3].into_iter().chain(scrolled(0.0, 1500.0, 40.0));
        look(&mut listing, &store, &LIST, 0, seed);
        let listed = store.listed(0).unwrap();
        let db_rows_before = listed.len();
        assert!(db_rows_before >= 10);
        let battle = store.keep(&record(5)).unwrap();
        store.link(listed[7].id, battle.id).unwrap();

        // Start settled at the top (rows 0, 1, 2).
        listing.miss(false);
        let top_rows = sight(&LIST, 0, 0.0);
        let top_pic = drawn(&LIST, 0.0);
        listing
            .see(&store, &top_rows, &top_pic, Some(FIRST), FIRST, after(100))
            .unwrap();
        listing
            .see(&store, &top_rows, &top_pic, Some(FIRST), FIRST, after(116))
            .unwrap();
        assert!(listing.settled());

        // Jump 7 rows down (zero overlap with [0, 1, 2]) straight onto known rows [7, 8, 9].
        let jump_down = 7.0 * 174.7;
        let jump_rows = sight(&LIST, 0, jump_down);
        let jump_pic = drawn(&LIST, jump_down);
        assert_eq!(jump_rows.len(), 3, "rows 7, 8, 9 in full sight");
        let told = listing
            .see(
                &store,
                &jump_rows,
                &jump_pic,
                Some(FIRST),
                FIRST,
                after(132),
            )
            .unwrap()
            .expect("known rows on jump frame return marks immediately");
        assert_eq!(
            told.iter().map(|&(_, read)| read).collect::<Vec<_>>(),
            vec![true, false, false],
            "row 7 read badge tracks on frame 1 of multi-row jump"
        );
        assert!(
            !listing.settled(),
            "jump frame remains unsettled so the next static frame runs confirmation"
        );
        assert_eq!(
            store.listed(0).unwrap().len(),
            db_rows_before,
            "read-only jump lookup inserts zero DB rows"
        );
    }

    #[test]
    fn multi_row_jump_onto_unseen_rows_returns_none_with_zero_db_inserts() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let start = Instant::now();
        let after = |ms: u64| start + Duration::from_millis(ms);
        let mut listing = Listing::default();

        // Settle on rows 0, 1, 2 only (rows 6.. are never in DB).
        let top_rows = sight(&LIST, 0, 0.0);
        let top_pic = drawn(&LIST, 0.0);
        listing
            .see(&store, &top_rows, &top_pic, Some(FIRST), FIRST, after(100))
            .unwrap();
        listing
            .see(&store, &top_rows, &top_pic, Some(FIRST), FIRST, after(116))
            .unwrap();
        let db_rows_before = store.listed(0).unwrap().len();
        assert_eq!(db_rows_before, 3);

        // Jump onto brand-new unseen rows [6, 7, 8] -> must return None and insert nothing.
        let jump_down = 6.0 * 174.7;
        let unseen_rows = sight(&LIST, 0, jump_down);
        let unseen_pic = drawn(&LIST, jump_down);
        let told = listing
            .see(
                &store,
                &unseen_rows,
                &unseen_pic,
                Some(FIRST),
                FIRST,
                after(132),
            )
            .unwrap();
        assert_eq!(told, None, "brand-new unseen rows require 2 frames");
        assert_eq!(
            store.listed(0).unwrap().len(),
            db_rows_before,
            "zero DB inserts on single-frame unseen jump"
        );
        assert_eq!(
            store.known(&named(4)).unwrap(),
            None,
            "zero player rows inserted for unseen opponent"
        );
    }

    #[test]
    fn dimmed_faint_misread_frame_returns_none_and_does_not_pollute_db() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let start = Instant::now();
        let after = |ms: u64| start + Duration::from_millis(ms);
        let mut listing = Listing::default();

        let rows = [shown(398.0, 5, 1), shown(572.0, 7, 9)];
        let pic = drawn(&LIST, 0.0);
        listing
            .see(&store, &rows, &pic, Some(1000), 1000, after(100))
            .unwrap();
        let settled = listing
            .see(&store, &rows, &pic, Some(1000), 1000, after(116))
            .unwrap();
        assert_eq!(settled, Some(vec![(398.0, false), (572.0, false)]));
        let db_rows_before = store.listed(0).unwrap().len();

        // Dimmed frame misreads rows completely (and dims the picture by 50%).
        let faint = [shown(398.0, 2, 3), shown(572.0, 3, 4)];
        let dimmed_pic: Vec<Band> = pic.iter().map(|b| b.map(|v| v / 2)).collect();
        let told = listing
            .see(&store, &faint, &dimmed_pic, Some(1000), 1000, after(132))
            .unwrap();
        assert_eq!(told, None, "faint misread frame must return None");
        assert_eq!(
            store.listed(0).unwrap().len(),
            db_rows_before,
            "faint misread frame must not insert into DB"
        );
        assert_eq!(
            store.known(&plate(2)).unwrap(),
            None,
            "faint misread frame must not create player records"
        );
    }

    #[test]
    fn diff_areas_scope_modals_and_leave_other_full_frame() {
        use super::{ReadScreen, diff_areas_for_screen};
        use crate::{
            formation::{Formation, Tab},
            opponent::Front,
            standby::Place,
        };

        assert!(
            diff_areas_for_screen(&ReadScreen::Other).is_empty(),
            "ReadScreen::Other uses full-frame diff to catch any screen fade-in"
        );
        let list_areas = diff_areas_for_screen(&ReadScreen::List {
            rows: Vec::new(),
            picture: Vec::new(),
            pressed: None,
        });
        assert_eq!(
            list_areas,
            &[
                (crate::list::TITLE, crate::history::Anchor::Middle),
                (crate::list::BAND, crate::history::Anchor::Middle),
            ],
            "list modal restricts diff to title and list band"
        );
        assert!(
            !diff_areas_for_screen(&ReadScreen::Record { battle: None }).is_empty(),
            "record modal scopes diff to modal interior"
        );
        assert_eq!(
            diff_areas_for_screen(&ReadScreen::Ranking { rows: Vec::new() }),
            &[
                (crate::ranking::TITLE, crate::history::Anchor::Middle),
                (crate::ranking::TABS_AREA, crate::history::Anchor::Middle),
                (crate::ranking::BAND, crate::history::Anchor::Middle),
            ],
            "ranking modal scopes diff to title, tabs, and ranking band"
        );
        assert!(
            !diff_areas_for_screen(&ReadScreen::Opponent {
                front: Front {
                    first: 1,
                    specials: [2, 3],
                },
                name: None,
            })
            .is_empty(),
            "opponent modal scopes diff to modal interior"
        );
        assert!(
            !diff_areas_for_screen(&ReadScreen::Formation(Formation {
                front: Front {
                    first: 1,
                    specials: [2, 3],
                },
                tab: Tab::Striker,
                placed: [None; 6],
                cards: Vec::new(),
            }))
            .is_empty(),
            "formation modal scopes diff to title, roster, and team regions"
        );
        assert!(
            !diff_areas_for_screen(&ReadScreen::Standby {
                team: [Place::Untold; 6],
                turned: false,
            })
            .is_empty(),
            "standby scopes diff away from animated 3D figures"
        );
    }

    #[cfg(windows)]
    #[test]
    fn static_list_modal_skips_inspect_and_sqlite_while_background_animates() {
        use image::{Rgb, RgbImage};

        use super::{ReadScreen, Standing, diff_areas_for_screen, inspect_gpu};
        use crate::history::Reader;

        let reader = Reader::new();
        let Ok(mut gpu) = reader.gpu() else {
            return;
        };
        let store = Store::open(Path::new(":memory:")).unwrap();
        let mut standing = Standing::default();
        let mut listing = Listing::default();
        let start = Instant::now();

        let list_path = Path::new("tests/fixtures/list.png");
        let base_frame = if list_path.exists() {
            image::open(list_path).unwrap().to_rgb8()
        } else {
            RgbImage::from_pixel(2370, 1333, Rgb([30, 40, 50]))
        };

        // Frame 1: initial list frame triggers diff and recognition.
        let mut last_read = ReadScreen::Other;
        let diff1 = gpu
            .ingest_rgb_in_areas(&base_frame, diff_areas_for_screen(&last_read))
            .unwrap();
        assert!(diff1, "first frame must trigger diff");

        if list_path.exists() {
            last_read = inspect_gpu(&reader, &mut standing, &mut gpu, listing.tops());
            assert!(
                matches!(last_read, ReadScreen::List { .. }),
                "fixture must classify as List"
            );
            // Settle listing on frame 1 + frame 2 (2-frame confirmation).
            if let ReadScreen::List { rows, picture, .. } = &last_read {
                let _ = listing
                    .see(&store, rows, picture, Some(1000), 1000, start)
                    .unwrap();
                let told = listing
                    .see(
                        &store,
                        rows,
                        picture,
                        Some(1000),
                        1000,
                        start + Duration::from_millis(16),
                    )
                    .unwrap();
                assert!(told.is_some(), "settled list returns marks");
                assert!(listing.settled(), "listing must be settled");
            }
        } else {
            last_read = ReadScreen::List {
                rows: vec![shown(398.0, 5, 1), shown(572.0, 7, 9)],
                picture: Vec::new(),
                pressed: None,
            };
            if let ReadScreen::List { rows, picture, .. } = &last_read {
                let _ = listing
                    .see(&store, rows, picture, Some(1000), 1000, start)
                    .unwrap();
                let _ = listing
                    .see(
                        &store,
                        rows,
                        picture,
                        Some(1000),
                        1000,
                        start + Duration::from_millis(16),
                    )
                    .unwrap();
                assert!(listing.settled());
            }
        }

        let mut last_list_marks = Some(vec![crate::guide::Mark::Say {
            words: crate::guide::Words::Unread,
            at: (1635.0, 420.0),
            tall: 40.0,
        }]);
        let mut inspect_calls = 0usize;
        let mut listing_see_calls = 0usize;

        // Frames 2..7: outer lobby background animates and header countdown ticks every frame,
        // while modal title + list band remain static -> diff_changed == false, inspect_gpu
        // and listing.see / SQLite queries are completely skipped.
        for tick in 0..6u8 {
            let mut bg_anim = base_frame.clone();
            let v = 40u8.wrapping_add(tick * 35);
            bg_anim.put_pixel(12, 12, Rgb([v, 255 - v, v]));
            bg_anim.put_pixel(2340, 1280, Rgb([255 - v, v, 128]));
            // Header area right of `list::TITLE` and above `list::BAND` (countdown timer zone).
            bg_anim.put_pixel(1550, 325, Rgb([v, v, 255]));

            let diff_changed = gpu
                .ingest_rgb_in_areas(&bg_anim, diff_areas_for_screen(&last_read))
                .unwrap();
            assert!(
                !diff_changed,
                "tick {tick}: outer background and countdown changes must not trigger diff"
            );
            if diff_changed {
                inspect_calls += 1;
                last_read = inspect_gpu(&reader, &mut standing, &mut gpu, listing.tops());
                last_list_marks = None;
            }
            if let ReadScreen::List { rows, picture, .. } = &last_read
                && (diff_changed || last_list_marks.is_none() || !listing.settled())
            {
                listing_see_calls += 1;
                let _ = listing.see(&store, rows, picture, Some(1000), 1000, start);
            }
        }
        assert_eq!(
            inspect_calls, 0,
            "inspect_gpu must be skipped on static modal"
        );
        assert_eq!(
            listing_see_calls, 0,
            "listing.see / SQLite must be skipped once settled on static modal"
        );

        // Now mutate a pixel inside the modal list band -> diff_changed == true immediately.
        let mut modal_changed = base_frame.clone();
        let px = *modal_changed.get_pixel(900, 600);
        modal_changed.put_pixel(900, 600, Rgb([px[0] ^ 0x40, px[1], px[2]]));
        let diff_inner = gpu
            .ingest_rgb_in_areas(&modal_changed, diff_areas_for_screen(&last_read))
            .unwrap();
        assert!(
            diff_inner,
            "change inside list modal band must trigger diff_changed == true immediately"
        );

        // Close modal (replace with blank lobby) -> diff_changed == true immediately.
        let closed = RgbImage::from_pixel(2370, 1333, Rgb([10, 10, 10]));
        let diff_closed = gpu
            .ingest_rgb_in_areas(&closed, diff_areas_for_screen(&last_read))
            .unwrap();
        assert!(
            diff_closed,
            "closing list modal must trigger diff_changed == true immediately"
        );
    }

    #[test]
    fn adaptive_pacer_enforces_30fps_active_cap_and_interval_hierarchy() {
        use super::{
            ACTIVE_INTERVAL, BACKGROUND_INTERVAL, OTHER_INTERVAL, PaceMode, STATIC_INTERVAL,
        };

        // Strictly <= 30fps active cap.
        assert!(
            ACTIVE_INTERVAL.as_millis() >= 34,
            "active interval must cap throughput <= 30fps"
        );
        assert!(ACTIVE_INTERVAL < STATIC_INTERVAL);
        assert!(STATIC_INTERVAL < OTHER_INTERVAL);
        assert!(OTHER_INTERVAL < BACKGROUND_INTERVAL);

        assert_eq!(PaceMode::Active.interval(), Some(ACTIVE_INTERVAL));
        assert_eq!(PaceMode::Static.interval(), Some(STATIC_INTERVAL));
        assert_eq!(PaceMode::Other.interval(), Some(OTHER_INTERVAL));
        assert_eq!(PaceMode::Background.interval(), Some(BACKGROUND_INTERVAL));
        assert_eq!(PaceMode::Paused.interval(), None);
    }

    #[test]
    fn adaptive_pacer_decays_to_static_after_hold_and_wakes_immediately_on_change() {
        use super::{
            AdaptivePacer, PaceInput, PaceMode, STATIC_HOLD, STATIC_MIN_UNCHANGED_FRAMES, Screen,
        };

        let start = Instant::now();
        let mut pacer = AdaptivePacer::new();
        let list_input = |changed: bool, settling: bool| PaceInput {
            paused: false,
            in_front: true,
            screen: Some(Screen::List),
            changed,
            settling,
        };

        // Frame 1: initial list frame (settling) stays Active.
        assert_eq!(
            pacer.update(list_input(true, true), start),
            PaceMode::Active
        );
        // Settling frames never drop to Static even past STATIC_HOLD.
        for i in 1..=30u64 {
            let now = start + Duration::from_millis(i * 40);
            assert_eq!(
                pacer.update(list_input(false, true), now),
                PaceMode::Active,
                "unsettled list must remain Active for 2-frame confirmation"
            );
        }

        // Once settled, unchanged frames hold Active until BOTH min frames and STATIC_HOLD pass.
        let settled_t0 = start + Duration::from_millis(1300);
        assert_eq!(
            pacer.update(list_input(false, false), settled_t0),
            PaceMode::Active
        );
        // Even if STATIC_HOLD elapses before STATIC_MIN_UNCHANGED_FRAMES frames arrive,
        // min frame count prevents premature drop until the threshold frame arrives.
        for frame in 1..STATIC_MIN_UNCHANGED_FRAMES - 1 {
            assert_eq!(
                pacer.update(
                    list_input(false, false),
                    settled_t0 + STATIC_HOLD + Duration::from_millis(u64::from(frame) * 50)
                ),
                PaceMode::Active
            );
        }
        // Threshold unchanged frame past STATIC_HOLD transitions to Static.
        assert_eq!(
            pacer.update(
                list_input(false, false),
                settled_t0 + STATIC_HOLD + Duration::from_millis(200)
            ),
            PaceMode::Static
        );

        // Any pixel change wakes IMMEDIATELY to Active on that very frame.
        let wake_t = settled_t0 + STATIC_HOLD + Duration::from_millis(350);
        assert_eq!(
            pacer.update(list_input(true, false), wake_t),
            PaceMode::Active
        );
        // Must sustain a fresh STATIC_HOLD after waking before dropping to Static again.
        for i in 1..=10u64 {
            assert_eq!(
                pacer.update(
                    list_input(false, false),
                    wake_t + Duration::from_millis(i * 50)
                ),
                PaceMode::Active
            );
        }
        assert_eq!(
            pacer.update(
                list_input(false, false),
                wake_t + STATIC_HOLD + Duration::from_millis(60)
            ),
            PaceMode::Static
        );

        // Switching to another target screen wakes IMMEDIATELY even if `changed == false`.
        let screen_switch_t = wake_t + STATIC_HOLD + Duration::from_millis(210);
        assert_eq!(
            pacer.update(
                PaceInput {
                    paused: false,
                    in_front: true,
                    screen: Some(Screen::Record { kept: false }),
                    changed: false,
                    settling: true,
                },
                screen_switch_t
            ),
            PaceMode::Active
        );
    }

    #[test]
    fn adaptive_pacer_throttles_other_screen_with_hysteresis_and_wakes_on_target_or_transition() {
        use super::{AdaptivePacer, OTHER_HOLD, PaceInput, PaceMode, Screen};

        let start = Instant::now();
        let mut pacer = AdaptivePacer::new();
        let other = |changed: bool| PaceInput {
            paused: false,
            in_front: true,
            screen: None,
            changed,
            settling: false,
        };

        // Start on a target screen (`List`), then leave for a brief transient `Other` gap
        // (e.g. dialog fade between List and Record): stays Active during OTHER_HOLD hysteresis.
        assert_eq!(
            pacer.update(
                PaceInput {
                    paused: false,
                    in_front: true,
                    screen: Some(Screen::List),
                    changed: true,
                    settling: false,
                },
                start
            ),
            PaceMode::Active
        );
        assert_eq!(
            pacer.update(other(true), start + Duration::from_millis(34)),
            PaceMode::Active
        );
        assert_eq!(
            pacer.update(other(true), start + Duration::from_millis(100)),
            PaceMode::Active
        );

        // After OTHER_HOLD with >= OTHER_MIN_FRAMES, drops to `Other` even when continuously
        // animating (e.g. Live2D lobby or 3D battle where `changed == true` every frame).
        let t_other = start + Duration::from_millis(34) + OTHER_HOLD + Duration::from_millis(10);
        assert_eq!(pacer.update(other(true), t_other), PaceMode::Other);
        assert_eq!(
            pacer.update(other(true), t_other + Duration::from_millis(180)),
            PaceMode::Other,
            "continuous lobby animation stays throttled on Other"
        );

        // Static `Other` screen stays throttled, then wakes briefly when pixels suddenly start
        // changing (e.g. modal fade-in beginning), returning to `Other` if no target appears.
        let t_static_other = t_other + Duration::from_millis(360);
        assert_eq!(pacer.update(other(false), t_static_other), PaceMode::Other);
        let t_fade = t_static_other + Duration::from_millis(180);
        assert_eq!(
            pacer.update(other(true), t_fade),
            PaceMode::Active,
            "change after static Other wakes immediately to catch modal fade-in"
        );
        assert_eq!(
            pacer.update(other(true), t_fade + Duration::from_millis(34)),
            PaceMode::Active
        );
        assert_eq!(
            pacer.update(other(true), t_fade + OTHER_HOLD + Duration::from_millis(10)),
            PaceMode::Other,
            "returns to Other throttle if fade-in was not a target screen"
        );

        // Detecting any target screen wakes IMMEDIATELY to Active on that frame.
        assert_eq!(
            pacer.update(
                PaceInput {
                    paused: false,
                    in_front: true,
                    screen: Some(Screen::Formation),
                    changed: true,
                    settling: false,
                },
                t_fade + OTHER_HOLD + Duration::from_millis(190)
            ),
            PaceMode::Active
        );
    }

    #[test]
    fn adaptive_pacer_handles_background_and_paused_transitions_with_immediate_resume() {
        use super::{AdaptivePacer, PaceInput, PaceMode, STATIC_HOLD, Screen};

        let start = Instant::now();
        let mut pacer = AdaptivePacer::new();

        // Active on Formation -> user switches focus to another window (`!in_front`).
        assert_eq!(
            pacer.update(
                PaceInput {
                    paused: false,
                    in_front: true,
                    screen: Some(Screen::Formation),
                    changed: true,
                    settling: false,
                },
                start
            ),
            PaceMode::Active
        );
        assert_eq!(
            pacer.update(
                PaceInput {
                    paused: false,
                    in_front: false,
                    screen: Some(Screen::Formation),
                    changed: true,
                    settling: false,
                },
                start + Duration::from_millis(34)
            ),
            PaceMode::Background
        );
        // Regaining focus wakes IMMEDIATELY to Active even if the frame is unchanged.
        let refocus_t = start + Duration::from_millis(254);
        assert_eq!(
            pacer.update(
                PaceInput {
                    paused: false,
                    in_front: true,
                    screen: Some(Screen::Formation),
                    changed: false,
                    settling: false,
                },
                refocus_t
            ),
            PaceMode::Active
        );

        // Pause overrides everything (even foreground target screen with changes).
        assert_eq!(
            pacer.update(
                PaceInput {
                    paused: true,
                    in_front: true,
                    screen: Some(Screen::List),
                    changed: true,
                    settling: true,
                },
                refocus_t + Duration::from_millis(34)
            ),
            PaceMode::Paused
        );
        assert_eq!(pacer.interval(), None);

        // Unpausing immediately resumes at Active (even if the resumed frame is unchanged).
        let resume_t = refocus_t + STATIC_HOLD + Duration::from_secs(5);
        assert_eq!(
            pacer.update(
                PaceInput {
                    paused: false,
                    in_front: true,
                    screen: Some(Screen::List),
                    changed: false,
                    settling: false,
                },
                resume_t
            ),
            PaceMode::Active
        );
    }

    #[test]
    fn consecutive_opens_clear_previous_press_within_opening_window() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let start = Instant::now();
        let after = |ms: u64| start + Duration::from_millis(ms);
        let mut listing = Listing::default();
        // Two rows against the same opponent (twins) plus a third distinct opponent.
        let rows = [shown(398.0, 5, 1), shown(572.0, 5, 2), shown(747.0, 7, 3)];
        listing
            .see(&store, &rows, &[], Some(1000), 1000, start)
            .unwrap();
        listing
            .see(&store, &rows, &[], Some(1000), 1000, after(100))
            .unwrap();
        let ids: Vec<i64> = store.listed(0).unwrap().iter().map(|r| r.id).collect();
        assert_eq!(ids.len(), 3);

        let fight_5 = Fight {
            attacked: false,
            won: true,
            opponent: store.known(&plate(5)).unwrap(),
        };
        let fight_7 = Fight {
            attacked: false,
            won: true,
            opponent: store.known(&plate(7)).unwrap(),
        };

        // Open 1: press ring captured on row 0 (398.0) -> record opens and links row 0.
        listing.point(Some((1750.0, 480.0)));
        listing.press(Some(398.0), after(200));
        listing.miss(true);
        assert_eq!(listing.opened(after(400), fight_5, 101), Some(ids[0]));
        listing.clear_pressed();

        // Return to list 1.5s later (well within 10s OPENING), move pointer to twin row 1
        // (572.0), miss the press ring, and open row 1: must link row 1 (not stale row 0!).
        listing
            .see(&store, &rows, &[], Some(1000), 1002, after(1700))
            .unwrap();
        listing.point(Some((1750.0, 650.0)));
        listing.miss(true);
        assert_eq!(
            listing.opened(after(1900), fight_5, 102),
            Some(ids[1]),
            "stale press on row 0 must not hijack consecutive open of twin row 1"
        );

        // Even if the user closed Record 2 BEFORE `clear_pressed` (e.g. closed < STILL),
        // returning to the list via `see` clears `pressed` so Open 3 (row 2, press ring
        // missed) still links row 2 instead of failing with row = None.
        listing.press(Some(398.0), after(2100));
        listing.miss(true);
        // Leave record before steady fires, returning through list re-entry.
        listing
            .see(&store, &rows, &[], Some(1000), 1003, after(2500))
            .unwrap();
        listing.point(Some((1750.0, 820.0)));
        listing.miss(true);
        assert_eq!(
            listing.opened(after(2700), fight_7, 103),
            Some(ids[2]),
            "re-entering list after brief record clears stale press"
        );

        // Leaving record via a brief `Other` fade (`miss(false)`) also clears `pressed`.
        listing
            .see(&store, &rows, &[], Some(1000), 1004, after(3000))
            .unwrap();
        listing.press(Some(398.0), after(3100));
        listing.miss(true);
        listing.miss(false);
        listing.point(Some((1750.0, 650.0)));
        assert_eq!(
            listing.opened(after(3500), fight_5, 104),
            Some(ids[1]),
            "leaving record to Other clears stale press"
        );
    }

    #[test]
    fn pressed_row_does_not_shift_when_cut_top_row_appears_or_disappears() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let start = Instant::now();
        let after = |ms: u64| start + Duration::from_millis(ms);
        let mut listing = Listing::default();

        // Seed rows 0..8 of `LIST` into DB so jumps onto rows 3..6 resolve on frame 1.
        let seed = [0.0; 3].into_iter().chain(scrolled(0.0, 900.0, 25.0));
        look(&mut listing, &store, &LIST, 0, seed);
        let listed = store.listed(0).unwrap();
        assert!(listed.len() >= 7);
        let fights_all = fights(&store, &LIST[..7]);

        // Return to top [0, 1, 2].
        listing.miss(false);
        let top_rows = sight(&LIST, 0, 0.0);
        let top_pic = drawn(&LIST, 0.0);
        listing
            .see(&store, &top_rows, &top_pic, Some(FIRST), FIRST, after(200))
            .unwrap();
        listing
            .see(&store, &top_rows, &top_pic, Some(FIRST), FIRST, after(220))
            .unwrap();

        // Jump to down=580.0: row 3 top = 396 + 3*174.7 - 580 = 340.1 (cut above!),
        // row 4 top = 514.8, row 5 top = 689.5, row 6 top = 864.2 (all 3 in full sight!).
        let jump_down = 580.0;
        let jump_rows = sight(&LIST, 0, jump_down);
        let jump_pic = drawn(&LIST, jump_down);
        assert_eq!(jump_rows.len(), 3, "rows 4, 5, 6 in full sight");
        let row4_top = jump_rows[0].top;

        // Frame 1 of jump: zero-overlap read-only path stores `tops` WITHOUT top-cut row (len=3).
        let _ = listing
            .see(
                &store,
                &jump_rows,
                &jump_pic,
                Some(FIRST),
                FIRST,
                after(240),
            )
            .unwrap();
        assert_eq!(
            listing.tops().len(),
            3,
            "jump frame 1 has no top-cut row yet"
        );

        // Frame 2: confirmed two-frame path adds the top-cut row (row 3 at ~340.1) so
        // `listing.tops()` grows from 3 to 4 entries. Press detected on row 4 (`row4_top`)
        // using Y coordinate still maps to row 4 (index 1 in new tops), NOT index 0 (row 3)!
        let _ = listing
            .see(
                &store,
                &jump_rows,
                &jump_pic,
                Some(FIRST),
                FIRST,
                after(260),
            )
            .unwrap();
        assert_eq!(
            listing.tops().len(),
            4,
            "confirmed frame adds top-cut row at index 0"
        );
        listing.press(Some(row4_top), after(260));
        listing.miss(true);
        assert_eq!(
            listing.opened(after(300), fights_all[4], 501),
            Some(listed[4].id),
            "Y-based pressed top links row 4 instead of shifting up to top-cut row 3"
        );

        // Reverse case: top-cut row disappears when jumping back to top (`down = 0.0`) where
        // `cut.0 == None` and `cut.1 == Some(...)`.
        listing
            .see(&store, &top_rows, &top_pic, Some(FIRST), FIRST, after(400))
            .unwrap();
        listing
            .see(&store, &top_rows, &top_pic, Some(FIRST), FIRST, after(420))
            .unwrap();
        let row1_top = top_rows[1].top;
        listing.press(Some(row1_top), after(420));
        listing.miss(true);
        assert_eq!(
            listing.opened(after(460), fights_all[1], 502),
            Some(listed[1].id),
            "Y-based pressed top links row 1 after top-cut row disappears"
        );
    }

    #[test]
    fn inspect_cpu_and_gpu_detect_pressed_top_independent_of_stale_listing_tops() {
        use super::{ReadScreen, Standing, inspect_cpu};
        use crate::history::Reader;

        let lit_path = Path::new("tests/fixtures/list-pressed.png");
        let dim_path = Path::new("tests/fixtures/list-pressed-dim.png");
        if !lit_path.exists() || !dim_path.exists() {
            return;
        }
        let reader = Reader::new();
        let lit = image::open(lit_path).unwrap().to_rgb8();
        let dim = image::open(dim_path).unwrap().to_rgb8();

        // On a lit list frame (`list-pressed.png`), the press ring is on the 2nd full row (~573.0).
        // Even with stale/empty/shifted `listing_tops`, CPU and GPU must report the exact row Y.
        let expected_rows = reader.list(&lit).expect("lit list");
        let expected_top = expected_rows[1].top;
        let stale_sets: &[&[f32]] = &[
            &[],
            &[223.3, 398.0, 573.0, 747.0],
            &[573.0, 747.0],
            &[398.0, 573.0, 747.0],
        ];
        let mut standing_cpu = Standing::default();
        for &stale in stale_sets {
            let cpu = inspect_cpu(&reader, &mut standing_cpu, &lit, stale);
            match cpu {
                ReadScreen::List { pressed, .. } => {
                    let top = pressed.expect("CPU must detect press ring on lit list");
                    assert!(
                        (top - expected_top).abs() <= 1.0,
                        "CPU pressed top {top} must match row 1 top {expected_top} (stale={stale:?})"
                    );
                }
                other => panic!("expected List, got {other:?}"),
            }
        }
        // On a dimmed list frame (`list-pressed-dim.png`, no full-sight rows), fallback to
        // `listing_tops` still detects the ring on row 0 (398.0).
        let dim_tops = [398.0, 572.0, 747.0];
        let cpu_dim = inspect_cpu(&reader, &mut standing_cpu, &dim, &dim_tops);
        match &cpu_dim {
            ReadScreen::List { rows, pressed, .. } => {
                assert!(rows.is_empty());
                assert_eq!(*pressed, Some(398.0));
            }
            other => panic!("expected List, got {other:?}"),
        }

        #[cfg(windows)]
        if let Ok(mut gpu) = reader.gpu() {
            use super::inspect_gpu;

            let mut standing_gpu = Standing::default();
            gpu.ingest_rgb(&lit).unwrap();
            for &stale in stale_sets {
                let gpu_screen = inspect_gpu(&reader, &mut standing_gpu, &mut gpu, stale);
                let cpu_screen = inspect_cpu(&reader, &mut standing_cpu, &lit, stale);
                assert_eq!(
                    gpu_screen, cpu_screen,
                    "inspect_gpu == inspect_cpu on lit list (stale={stale:?})"
                );
            }
            gpu.ingest_rgb(&dim).unwrap();
            let gpu_dim = inspect_gpu(&reader, &mut standing_gpu, &mut gpu, &dim_tops);
            assert_eq!(
                gpu_dim, cpu_dim,
                "inspect_gpu == inspect_cpu on dimmed list"
            );
        }
    }

    #[test]
    fn two_new_battles_from_detail_first_connect_and_mark_read_without_scrolling() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let mut listing = Listing::default();
        let start = Instant::now();
        let after = |ms: u64| start + Duration::from_millis(ms);

        // Seed existing chain via list: [LIST[0], LIST[1], LIST[2]] and link LIST[0].
        let seed_rows = sight(&LIST, 0, 0.0);
        let seed_pic = drawn(&LIST, 0.0);
        listing
            .see(
                &store,
                &seed_rows,
                &seed_pic,
                Some(FIRST),
                FIRST,
                after(100),
            )
            .unwrap();
        listing
            .see(
                &store,
                &seed_rows,
                &seed_pic,
                Some(FIRST),
                FIRST,
                after(200),
            )
            .unwrap();
        let initial = store.listed(0).unwrap();
        assert_eq!(initial.len(), 3);
        // Link a battle to LIST[0] (player 1, attacked=true, won=true).
        let mk_battle = |opp: u32, attacked: bool, won: bool, dmg: u32| {
            let team = |first: i64, base: u32| {
                [0, 1, 2, 3, 4, 5].map(|n| Fighter {
                    student: first + n,
                    damage: base + n as u32,
                })
            };
            let me = Party {
                plate: Some(named(60)),
                team: team(10000, dmg),
            };
            let them = Party {
                plate: (opp > 0).then(|| named(opp)),
                team: team(20000, dmg + 10),
            };
            let (attacker, defender) = if attacked { (me, them) } else { (them, me) };
            Battle {
                attacker,
                defender,
                attacker_won: attacked == won,
                user_attacked: attacked,
            }
        };
        let b0 = store.keep(&mk_battle(1, true, true, 100)).unwrap().id;
        store.link(initial[0].id, b0).unwrap();

        // 1 hour later, 2 new battles happen and are saved from post-battle detail screens
        // BEFORE the user opens the list.
        let later = HOUR;
        let now_clock = FIRST + later;
        let more = [
            (11, false, true, 300 - later),
            (12, true, true, 900 - later),
        ];
        let list = [&more[..], &LIST[..]].concat();
        let b_new0 = store.keep(&mk_battle(11, false, true, 200)).unwrap().id;
        let b_new1 = store.keep(&mk_battle(12, true, true, 300)).unwrap().id;
        // Align battle `seen_at` to right after each fight ended.
        store
            .set_battle_seen_at_for_test(b_new0, now_clock - 290)
            .unwrap();
        store
            .set_battle_seen_at_for_test(b_new1, now_clock - 890)
            .unwrap();

        // Open the list at the top (`[more[0], more[1], LIST[0]]`) WITHOUT scrolling down.
        listing.miss(false);
        let top_rows = sight(&list, later, 0.0);
        let top_pic = drawn(&list, 0.0);
        let _ = listing
            .see(
                &store,
                &top_rows,
                &top_pic,
                Some(now_clock),
                now_clock,
                after(1000),
            )
            .unwrap();
        let frame2 = listing
            .see(
                &store,
                &top_rows,
                &top_pic,
                Some(now_clock),
                now_clock,
                after(1100),
            )
            .unwrap()
            .expect("frame 2 marks");
        assert_eq!(
            frame2.iter().map(|&(_, read)| read).collect::<Vec<_>>(),
            vec![true, true, true],
            "both detail-first battles and the existing boundary row show read immediately"
        );
        assert!(listing.take_linked(), "auto-link signals UI battle refresh");
        assert_eq!(
            runs(&store),
            [fights(&store, &list[..5])],
            "all 5 rows form one continuous chain without scrolling"
        );
    }

    #[test]
    fn anonymous_boundary_connects_into_one_chain_via_scroll_continuity() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let mut listing = Listing::default();
        let start = Instant::now();
        let after = |ms: u64| start + Duration::from_millis(ms);

        // Existing chain starts with an anonymous top edge: [anon, P2, P3].
        let base: [Fought; 3] = [
            (0, false, true, 20 * 60),
            (2, false, true, 25 * 60),
            (3, true, true, 30 * 60),
        ];
        look(&mut listing, &store, &base, 0, [0.0; 3].into_iter());
        assert_eq!(runs(&store), [fights(&store, &base)]);

        // 2 new battles added above the anonymous edge: [P11, P12, anon, P2, P3].
        let more: [Fought; 2] = [(11, true, true, 2 * 60), (12, true, false, 5 * 60)];
        let full = [&more[..], &base[..]].concat();

        // Settle at top `[P11, P12, anon]`: anonymous edge stays `Likely` (`sure = false`),
        // so `full` is still 2 runs until scrolling confirms the anonymous row against `P2`.
        listing.miss(false);
        let top_rows = sight(&full, 0, 0.0);
        let top_pic = drawn(&full, 0.0);
        listing
            .see(&store, &top_rows, &top_pic, Some(FIRST), FIRST, after(100))
            .unwrap();
        listing
            .see(&store, &top_rows, &top_pic, Some(FIRST), FIRST, after(200))
            .unwrap();
        assert_eq!(
            runs(&store).len(),
            2,
            "anonymous boundary does not speculatively join before scroll confirmation"
        );

        // Fast 2-row scroll straight from `[P11, P12, anon]` to `[anon, P2, P3]` (only 1 row
        // overlaps, confirmed by picture): scroll continuity bridges `P12 -> anon`!
        let scrolled_down = 2.0 * 174.7;
        let next_rows = sight(&full, 0, scrolled_down);
        let next_pic = drawn(&full, scrolled_down);
        assert_eq!(next_rows.len(), 3);
        listing
            .see(
                &store,
                &next_rows,
                &next_pic,
                Some(FIRST),
                FIRST,
                after(300),
            )
            .unwrap();
        assert_eq!(
            runs(&store),
            [fights(&store, &full)],
            "fast 2-row scroll continuity joins anonymous boundary into one continuous chain"
        );
    }
}
