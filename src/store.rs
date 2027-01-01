//! The battles read, kept in SQLite: one row a battle, the teams in the players' terms
//! (`a1` to `a4` the attacker's strikers from the left, `d1` to `d4` the defender's,
//! `asp1`, `asp2`, `dsp1`, `dsp2` the specials, the lower id first).
//!
//! The game tells no battle's time closer than "20 hours ago", and the same two players
//! may fight again within a minute. The damage is what tells a battle from another: twelve
//! numbers that no other battle repeats. It is kept as the battle's fingerprint and as
//! nothing else, for it says little of who won (it leaves out healing and blows taken, and
//! grows on summons and on enemies healed).
//!
//! The rows of the game's list of records are kept too (`list_rows`, see `listing`): a row
//! tells roughly when its battle was, and a record opened from a row is that row's battle.
//! A row is kept with the row seen right above it; nothing else orders the rows.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::Path,
};

use rusqlite::{Connection, OptionalExtension, params_from_iter, types::Value};

use crate::{
    defense::DefenseBattle,
    history::{Battle, PLATE_SLACK, Party, Plate},
    list::Row,
    listing::{
        self, ChainRow, Fight, Listed, Match, Sight, Sighting, Sights, Told, UnlinkedBattle,
        VisibleRow,
    },
    opponent::Front,
    ranking::{ExposedUnit, RankingRow, profile_icons_similar},
    sheet::{ParseResult, SheetBiasPolicy},
    similar::{self, DefensePoolEntry, InferredAttack, StudentIndex},
    source::{self, Reported, Source},
    tier::Tier,
};

/// The number 0.1.17 kept in `tiers` for a student barred (the tiers' own are 0 to 4). No
/// version writes it any more: it stays here to take those rows over (`Store::prepared`).
const BARRED_AS_A_TIER: i64 = 5;

/// The students' columns, the attacker's team then the defender's.
const SLOTS: [&str; 12] = [
    "a1", "a2", "a3", "a4", "asp1", "asp2", "d1", "d2", "d3", "d4", "dsp1", "dsp2",
];

/// A battle kept: who attacked whom, who won, and the students of each team in their places.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    pub id: i64,
    /// The local time Rio first saw the record, "2026-11-17 03:10:00": not the battle's.
    pub seen_at: String,
    /// `None` for an anonymous player (see `history::Party`).
    pub attacker: Option<Player>,
    pub defender: Option<Player>,
    pub attacker_won: bool,
    pub attack: [i64; 6],
    pub defense: [i64; 6],
    /// When the battle was, where a row of the game's list told.
    pub fought: Option<Fought>,
}

/// When a battle was, as far as the game's list told it: the middle of the time its row
/// allowed, as local time ("2026-11-18 00:10:00"), and how many seconds that time spans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fought {
    pub about: String,
    pub within: i64,
}

/// A battle kept: its number, and whether it was kept just now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Saved {
    pub id: i64,
    pub new: bool,
}

/// A player, known by the name drawn (see `history::Plate`) and named by the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Player {
    pub id: i64,
    pub name: Option<String>,
    /// The name as the game draws it (a PNG, see `history::Plate::png`): what the window
    /// shows of a player the user gave no name.
    pub plate: Vec<u8>,
}

/// A named player observed in the tactical challenge ranking list, including their latest
/// cropped profile icon PNG (never populated for anonymous "?" rows).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RankingPlayer {
    pub id: i64,
    pub name: Option<String>,
    pub plate: Vec<u8>,
    pub icon: Option<Vec<u8>>,
}

/// One row of the latest recorded top-100 ranking roster, with rank change relative to the
/// immediately preceding ranking session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RankingEntry {
    pub session_id: i64,
    /// Local observation timestamp ("YYYY-MM-DD HH:MM:SS").
    pub observed_at: String,
    pub observed_at_epoch: i64,
    pub rank: u32,
    /// Player's rank in the preceding ranking session (`None` for anonymous rows or new entries).
    pub previous_rank: Option<u32>,
    /// Positive when climbed (e.g. 5 -> 2 yields `+3`), negative when dropped.
    pub rank_delta: Option<i32>,
    /// True when a prior session exists and this named player was absent from it.
    pub is_new: bool,
    /// Named player record with profile icon, or `None` for anonymous rows.
    pub player: Option<RankingPlayer>,
    pub d1: ExposedUnit,
    pub sp1: Option<ExposedUnit>,
    pub sp2: Option<ExposedUnit>,
}

/// Latest recorded ranking session snapshot and its ordered entries (rank ascending).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RankingSnapshot {
    pub session_id: Option<i64>,
    pub observed_at: Option<String>,
    pub observed_at_epoch: Option<i64>,
    pub entries: Vec<RankingEntry>,
}

/// One historical ranking observation for a specific named player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RankHistoryPoint {
    pub session_id: i64,
    pub observed_at: String,
    pub observed_at_epoch: i64,
    pub rank: u32,
    pub d1: ExposedUnit,
    pub sp1: Option<ExposedUnit>,
    pub sp2: Option<ExposedUnit>,
}

/// Reference statistics and video links imported from the external spreadsheet for an
/// attack against a defense.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SheetRecord {
    /// Battles marked `統計 = TRUE` (unbiased statistics).
    pub stats_battles: u32,
    pub stats_wins: u32,
    /// Battles marked `統計 = FALSE` (win-only submission bias).
    pub biased_battles: u32,
    pub biased_wins: u32,
    /// Distinct `http`/`https` video URLs from matching rows (winning rows first).
    pub video_urls: Vec<String>,
}

impl SheetRecord {
    pub fn total_wins(&self) -> u32 {
        self.stats_wins + self.biased_wins
    }

    pub fn total_battles(&self) -> u32 {
        self.stats_battles + self.biased_battles
    }
}

/// Summary of the most recent spreadsheet import, kept in SQLite beside `sheet_battles`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SheetSyncReport {
    pub synced_at_epoch: i64,
    pub synced_at: String,
    pub source_url: String,
    pub total: u32,
    pub imported: u32,
    pub duplicates: u32,
    pub skipped: u32,
    pub unresolved: Vec<String>,
}

/// An attack against one defense: the team, the battles kept that it won and all its
/// battles kept, whether the user registered it by hand as told to win (it may have no
/// battle then) with the record it was introduced with, and any reference statistics from
/// the imported spreadsheet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tried {
    pub attack: [i64; 6],
    pub wins: u32,
    pub battles: u32,
    pub registered: bool,
    pub reported: Option<Reported>,
    pub sheet: Option<SheetRecord>,
}

/// Weighted `(wins, battles)` in quarter-battle units: own battles (both user attacks and
/// challenger battles against the user's defense) = 4, manually introduced records = 2,
/// unbiased spreadsheet battles (`統計 = TRUE`) = 2, and biased spreadsheet battles
/// (`統計 = FALSE`) = 1 under `SheetBiasPolicy::Weighted` (or 0 otherwise).
pub(crate) fn weighted_quarters(tried: &Tried, bias: SheetBiasPolicy) -> (u64, u64) {
    let told = tried
        .reported
        .map_or((0, 0), |told| (told.wins, told.battles));
    let (sheet_wins, sheet_battles) = match &tried.sheet {
        Some(sheet) => {
            let (bw, bb) = match bias {
                SheetBiasPolicy::Weighted => (
                    u64::from(sheet.biased_wins),
                    u64::from(sheet.biased_battles),
                ),
                SheetBiasPolicy::ReferenceOnly | SheetBiasPolicy::Exclude => (0, 0),
            };
            (
                u64::from(sheet.stats_wins) * 2 + bw,
                u64::from(sheet.stats_battles) * 2 + bb,
            )
        }
        None => (0, 0),
    };
    (
        u64::from(tried.wins) * 4 + u64::from(told.0) * 2 + sheet_wins,
        u64::from(tried.battles) * 4 + u64::from(told.1) * 2 + sheet_battles,
    )
}

/// 95% confidence Wilson score lower bound (`z = 1.96`) on weighted `(wins, battles)` in
/// quarter-battle units (`n = battles_quarters / 4.0`). Returns `None` when there are no
/// rated battles (`battles_quarters == 0`).
///
/// Using a confidence lower bound prevents 1-battle lucky wins (`1戦1勝`) from outranking
/// battle-tested counters that include losses (`6戦5勝`, `5戦4勝`, `7戦5勝`, `3戦2勝`).
pub(crate) fn wilson_lower_bound(wins_quarters: u64, battles_quarters: u64) -> Option<f64> {
    if battles_quarters == 0 {
        return None;
    }
    const Z: f64 = 1.96;
    const Z2: f64 = Z * Z;
    let n = battles_quarters as f64 / 4.0;
    let p = (wins_quarters as f64 / battles_quarters as f64).clamp(0.0, 1.0);
    let denom = 1.0 + Z2 / n;
    let center = p + Z2 / (2.0 * n);
    let margin = Z * ((p * (1.0 - p) + Z2 / (4.0 * n)) / n).sqrt();
    Some(((center - margin) / denom).clamp(0.0, 1.0))
}

/// Orders two attacks under `bias`: higher 95% Wilson lower bound first, then more weighted
/// battles (or fewer losses when both have zero wins), then local records (own battles or manual
/// registrations) ahead of external spreadsheet-only records on exact ties, then manually
/// registered before biased-only unrated records.
pub(crate) fn compare_tried(
    one: &Tried,
    other: &Tried,
    bias: SheetBiasPolicy,
) -> std::cmp::Ordering {
    let ((wins, battles), (other_wins, other_battles)) =
        (weighted_quarters(one, bias), weighted_quarters(other, bias));
    let local = |t: &Tried| t.battles > 0 || t.registered;
    match (
        wilson_lower_bound(wins, battles),
        wilson_lower_bound(other_wins, other_battles),
    ) {
        (Some(score), Some(other_score)) => other_score.total_cmp(&score).then_with(|| {
            if wins == 0 && other_wins == 0 {
                battles.cmp(&other_battles)
            } else {
                other_battles
                    .cmp(&battles)
                    .then_with(|| local(other).cmp(&local(one)))
            }
        }),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => other.registered.cmp(&one.registered).then_with(|| {
            let bw = |t: &Tried| t.sheet.as_ref().map_or(0, |s| s.biased_wins);
            bw(other).cmp(&bw(one))
        }),
    }
}

/// The attacks, the one likeliest to win first, using the default bias policy.
pub fn ranked(attacks: Vec<Tried>) -> Vec<Tried> {
    ranked_with(attacks, SheetBiasPolicy::default())
}

/// The attacks, the one likeliest to win first under `bias`, ranked by the 95% Wilson score
/// lower bound on weighted `(wins, battles)` (`weighted_quarters`). Of the same score, the
/// one with more weighted battles comes first; then in the order given (the caller gives the
/// newest first). An attack with no rated battle stands after those that have one.
pub fn ranked_with(mut attacks: Vec<Tried>, bias: SheetBiasPolicy) -> Vec<Tried> {
    // Stable: those nothing tells apart stay as given.
    attacks.sort_by(|one, other| compare_tried(one, other, bias));
    attacks
}

/// A formation the user registered by hand: an attack told to win against a defense, with
/// what it was told with (`Source`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registered {
    pub id: i64,
    /// The local time it was registered, "2026-11-21 13:10:00".
    pub added_at: String,
    pub attack: [i64; 6],
    pub defense: [i64; 6],
    pub source: Source,
}

/// What became of a change to a registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Amended {
    Done,
    /// No registration has the number.
    Gone,
    /// Another registration, of this number, has the same teams already.
    Taken(i64),
}

/// Where a defense stands among those that may be behind a front, the likeliest first:
/// PvP has its trends, so what is used now says more than what was used most.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Ground {
    /// The opponent hides their name, and a player hiding theirs defended so behind the
    /// same front within `AGAIN`: taken to be the opponent, challenged again after a loss.
    Again,
    /// The opponent defended so within `OWN`.
    Theirs,
    /// Players other than the opponent did within `TREND`: the trend. The user is one of
    /// them, a player as any other.
    Trend,
    /// The user registered the defense by hand, with an attack told to win against it,
    /// when no recent battle in `TREND` places it in the active trend.
    Registered,
    /// Only battles before those times tell it.
    Before,
    /// Only external spreadsheet reference records tell it.
    Sheet,
}

/// When a battle was: seconds since 1970, and the time of day in local time ("14:05").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moment {
    pub at: i64,
    pub time: String,
}

/// A defense that may stand behind an opponent's front: the strikers D2 to D4, what the
/// records say for it, and the attacks that won against it. Players are counted, never their
/// battles: fighting one player again and again says no more of the others, and the user's
/// own defense, attacked most of all, is one player's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Likely {
    pub rest: [i64; 3],
    pub ground: Ground,
    /// When a player hiding their name last defended so, where that player is taken to be
    /// the opponent (see `Ground::Again`).
    pub again: Option<Moment>,
    /// The day the opponent last defended so ("2026-11-17"), if they ever did.
    pub their_last: Option<String>,
    /// The other players (neither the opponent nor the user) who defended so within
    /// `TREND`. Those the game hides the names of cannot be told apart: they count as one.
    pub others: u32,
    /// The other players who did so before that only.
    pub others_before: u32,
    /// Whether the user defended so within `TREND`: one player more of the trend, told
    /// apart from `others`.
    pub mine: bool,
    /// Whether the user did so before that only.
    pub mine_before: bool,
    /// Whether the user registered the defense by hand.
    pub registered: bool,
    /// Number of reference battle rows in the imported spreadsheet with this defense.
    pub sheet_count: u32,
    /// The attacks that won against it at least once, the best first: all of them, for
    /// the window to offer those the user can take (`view::offered`).
    pub attacks: Vec<Tried>,
    /// Attack formations inferred from similar defenses across own battles, registrations,
    /// and imported spreadsheet records (excluding attacks already in `attacks`).
    pub inferred: Vec<InferredAttack>,
}

/// How long ago, in seconds, a battle still tells what the opponent uses now (a month), and
/// what players use now (two weeks).
pub const OWN: i64 = 30 * DAY;
pub const TREND: i64 = 14 * DAY;
const DAY: i64 = 24 * 3600;
/// How long ago, in seconds, a battle against a player hiding their name is still taken to
/// be against the opponent hiding theirs now (half an hour): one who lost tends to challenge
/// the same player again at once.
pub const AGAIN: i64 = 30 * 60;

/// Who an opponent is, as far as the game tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Who<'a> {
    /// The game shows the name.
    Named(&'a Plate),
    /// The game hides it: in the name's place stands "匿名" (`Plate::hidden`). So it does
    /// for a player who took the word for a name, whom the dialog's name does not tell
    /// from one hiding theirs.
    Hidden,
    /// No name was read: a formation dialog met without the opponent's before it.
    Untold,
}

impl<'a> Who<'a> {
    /// The opponent of the name an opponent's dialog showed, if one was read.
    pub fn of(name: Option<&'a Plate>) -> Self {
        match name {
            None => Self::Untold,
            Some(name) if name.hidden() => Self::Hidden,
            Some(name) => Self::Named(name),
        }
    }
}

/// How many candidates are listed: of the defenses, and of the attacks against each.
pub const SHOWN: usize = 5;

/// What the records say against an opponent's front: the defenses that may stand behind
/// it, the likeliest first, `SHOWN` at most, and attack candidates inferred from similar
/// defenses when no exact-front defense exists. Which of them does, and which attack to take,
/// is the user's to say.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counsel {
    pub likely: Vec<Likely>,
    /// Attacks inferred from similar defenses based on the visible front (D1 + specials)
    /// when `likely` is empty.
    pub inferred: Vec<InferredAttack>,
}

impl Counsel {
    /// Whether the counsel told before still holds at the time `now`: not once the battle
    /// a hidden opponent was taken to have fought is longer ago than `AGAIN`. (The other
    /// grounds tell of days: they are told anew with the next opponent.)
    pub fn holds(&self, now: i64) -> bool {
        let mut fought = (self.likely.iter()).filter_map(|likely| likely.again.as_ref());
        fought.all(|fought| now - fought.at <= AGAIN)
    }
}

/// The columns of a registration beside its students: what it was told with (`Source`).
const TOLD: &str = "reported_battles, reported_wins, url";

/// `?1, ?2` and so on to `?count`.
fn marks(count: usize) -> String {
    let marks: Vec<String> = (1..=count).map(|at| format!("?{at}")).collect();
    marks.join(", ")
}

/// What a registration was told with, as its columns keep it (`TOLD`).
fn told_with(source: &Source) -> [Value; 3] {
    let reported = source.reported;
    [
        reported.map(|told| i64::from(told.battles)).into(),
        reported.map(|told| i64::from(told.wins)).into(),
        source.url.clone().into(),
    ]
}

/// A registration of a row: its number, when it was registered, the twelve students in
/// `SLOTS`' order, then `TOLD`.
fn registration(row: &rusqlite::Row<'_>) -> rusqlite::Result<Registered> {
    let mut teams = [[0; 6]; 2];
    for (slot, student) in teams.as_flattened_mut().iter_mut().enumerate() {
        *student = row.get(2 + slot)?;
    }
    let (battles, wins): (Option<u32>, Option<u32>) = (row.get(14)?, row.get(15)?);
    let told = battles.zip(wins);
    Ok(Registered {
        id: row.get(0)?,
        added_at: row.get(1)?,
        attack: teams[0],
        defense: teams[1],
        source: Source {
            reported: told.and_then(|(battles, wins)| Reported::new(battles, wins)),
            url: row.get(16)?,
        },
    })
}

/// An attack and a defense as the tables keep them: the twelve students in `SLOTS`' order,
/// each team's specials the smaller id first (which stands left tells nothing). Two
/// formations are the same where these are.
pub fn both(mut attack: [i64; 6], mut defense: [i64; 6]) -> [i64; 12] {
    attack[4..].sort_unstable();
    defense[4..].sort_unstable();
    let mut both = [0; 12];
    both[..6].copy_from_slice(&attack);
    both[6..].copy_from_slice(&defense);
    both
}

/// A battle behind a front, for telling the defenses likely there: who defended, with whom
/// behind the first striker, and when (seconds since 1970, and the day and the time of day
/// in local time).
struct Defended {
    defender: Option<i64>,
    rest: [i64; 3],
    at: i64,
    day: String,
    time: String,
}

/// The defenses of `defended` (in the order they were kept), the likeliest at the time
/// `now` first (see `Ground`): of an opponent whose name the game hides (`hidden`), the one
/// a player hiding theirs used last within `AGAIN`; those the `opponent` used within `OWN`,
/// the one used last first; then the trend, by how many players other than the opponent used
/// a defense within `TREND` (the user, `me`, is one of them), then the one used last; then
/// those only older battles tell, the one used last first.
fn likely(
    defended: &[Defended],
    registered: &[[i64; 3]],
    sheet_defenses: &[([i64; 3], u32, i64)],
    (opponent, hidden): (Option<i64>, bool),
    me: Option<i64>,
    now: i64,
) -> Vec<Likely> {
    /// What is found of one defense: the time of day the player taken for a hidden
    /// opponent last used it (see `Ground::Again`), when the opponent, any other player and
    /// the user last did, and the other players who did within `TREND` and ever (`None`:
    /// those the game hides the names of).
    struct Found {
        rest: [i64; 3],
        again: Option<Moment>,
        theirs: Option<(i64, String)>,
        other: Option<i64>,
        mine: Option<i64>,
        lately: Vec<Option<i64>>,
        ever: Vec<Option<i64>>,
        registered: bool,
        sheet_count: u32,
        sheet_last: Option<i64>,
    }
    /// Where a defense is found, made if it is new.
    fn of(found: &mut Vec<Found>, rest: [i64; 3]) -> &mut Found {
        let known = found.iter().position(|found| found.rest == rest);
        let known = known.unwrap_or_else(|| {
            found.push(Found {
                rest,
                again: None,
                theirs: None,
                other: None,
                mine: None,
                lately: Vec::new(),
                ever: Vec::new(),
                registered: false,
                sheet_count: 0,
                sheet_last: None,
            });
            found.len() - 1
        });
        &mut found[known]
    }
    // A battle a player hiding their name defended within `AGAIN`. Against an opponent
    // hiding theirs, the one fought last (of two at one time, the one kept later) is taken
    // to be against the opponent, and so are the others of them with its defense.
    let recent = |battle: &&Defended| battle.defender.is_none() && now - battle.at <= AGAIN;
    let again = (defended.iter().filter(recent)).max_by_key(|battle| battle.at);
    let again = again.filter(|_| hidden);
    let mut found: Vec<Found> = Vec::new();
    for rest in registered {
        of(&mut found, *rest).registered = true;
    }
    for &(rest, count, last_id) in sheet_defenses {
        let entry = of(&mut found, rest);
        entry.sheet_count = count;
        entry.sheet_last = Some(last_id);
    }
    for battle in defended {
        let found = of(&mut found, battle.rest);
        let later = |last: Option<i64>| last.is_none_or(|last| last < battle.at);
        match battle.defender {
            None if recent(&battle) && again.is_some_and(|last| last.rest == battle.rest) => {
                found.again = again.map(|last| Moment {
                    at: last.at,
                    time: last.time.clone(),
                });
            }
            Some(defender) if Some(defender) == opponent => {
                if later(found.theirs.as_ref().map(|(at, _)| *at)) {
                    found.theirs = Some((battle.at, battle.day.clone()));
                }
            }
            Some(defender) if Some(defender) == me => {
                found.mine = found.mine.max(Some(battle.at));
            }
            defender => {
                found.other = found.other.max(Some(battle.at));
                if !found.ever.contains(&defender) {
                    found.ever.push(defender);
                }
                if now - battle.at <= TREND && !found.lately.contains(&defender) {
                    found.lately.push(defender);
                }
            }
        }
    }
    let mut likely: Vec<(Likely, (u32, Option<i64>))> = found
        .into_iter()
        .map(|found| {
            let theirs = found.theirs.as_ref().map(|(at, _)| *at);
            let others = found.lately.len() as u32;
            // The user is one player of the trend, however many battles tell their defense.
            let mine = found.mine.is_some_and(|at| now - at <= TREND);
            let players = others + u32::from(mine);
            let last = found.other.max(found.mine);
            // Where it stands, and what orders it among those standing there.
            let (ground, order) = if found.again.is_some() {
                (Ground::Again, (0, None))
            } else if theirs.is_some_and(|at| now - at <= OWN) {
                (Ground::Theirs, (0, theirs))
            } else if players > 0 {
                (Ground::Trend, (players, last))
            } else if found.registered {
                (Ground::Registered, (0, last))
            } else if theirs.is_some() || last.is_some() {
                (Ground::Before, (0, theirs.max(last)))
            } else {
                (Ground::Sheet, (found.sheet_count, found.sheet_last))
            };
            let likely = Likely {
                rest: found.rest,
                ground,
                again: found.again,
                their_last: found.theirs.map(|(_, day)| day),
                others,
                others_before: found.ever.len() as u32 - others,
                mine,
                mine_before: found.mine.is_some() && !mine,
                registered: found.registered,
                sheet_count: found.sheet_count,
                attacks: Vec::new(),
                inferred: Vec::new(),
            };
            (likely, order)
        })
        .collect();
    likely.sort_by_key(|(likely, order)| (likely.ground, std::cmp::Reverse(*order)));
    likely.into_iter().map(|(likely, _)| likely).collect()
}

/// Decoded player plate cached in memory to avoid re-reading and PNG-decoding every
/// `players` row on each `Store::known` lookup.
struct CachedPlayer {
    id: i64,
    width: u32,
    height: u32,
    plate: Plate,
}

#[derive(Default)]
struct PlayerCache {
    loaded: bool,
    data_version: i64,
    loads: u64,
    entries: Vec<CachedPlayer>,
}

pub struct Store(Connection, RefCell<PlayerCache>);

impl Store {
    /// The database at `path`, made if it is not there.
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        Self::prepared(Connection::open(path)?)
    }

    /// The tables made where they are not there.
    fn prepared(connection: Connection) -> rusqlite::Result<Self> {
        // The reading keeps the battles while the window keeps whom the user barred: one
        // waits for the other rather than fail.
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        let slots: String = SLOTS
            .iter()
            .map(|slot| format!("{slot} INTEGER NOT NULL, "))
            .collect();
        connection.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS players (
                id INTEGER PRIMARY KEY,
                plate BLOB NOT NULL,
                name TEXT,
                icon BLOB
            );
            CREATE TABLE IF NOT EXISTS battles (
                id INTEGER PRIMARY KEY,
                seen_at TEXT NOT NULL DEFAULT (datetime('now', 'localtime')),
                attacker INTEGER REFERENCES players (id),
                defender INTEGER REFERENCES players (id),
                attacker_won INTEGER NOT NULL,
                {slots}
                fingerprint TEXT NOT NULL UNIQUE,
                user_attacked INTEGER
            );
            CREATE TABLE IF NOT EXISTS list_rows (
                id INTEGER PRIMARY KEY,
                above INTEGER UNIQUE REFERENCES list_rows (id),
                attacked INTEGER NOT NULL,
                won INTEGER NOT NULL,
                opponent INTEGER REFERENCES players (id),
                earliest INTEGER NOT NULL,
                latest INTEGER NOT NULL,
                battle INTEGER UNIQUE REFERENCES battles (id)
            );
            CREATE TABLE IF NOT EXISTS barred (student INTEGER PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS tiers (student INTEGER PRIMARY KEY, tier INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS registered (
                id INTEGER PRIMARY KEY,
                added_at TEXT NOT NULL DEFAULT (datetime('now', 'localtime')),
                {slots}
                reported_battles INTEGER,
                reported_wins INTEGER,
                url TEXT,
                UNIQUE ({every})
            );
            CREATE TABLE IF NOT EXISTS sheet_battles (
                id INTEGER PRIMARY KEY,
                imported_at TEXT NOT NULL DEFAULT (datetime('now', 'localtime')),
                source_url TEXT NOT NULL,
                attacker_won INTEGER NOT NULL,
                {slots}
                video_url TEXT,
                note TEXT,
                version TEXT,
                stats INTEGER NOT NULL,
                fingerprint TEXT NOT NULL UNIQUE
            );
            CREATE INDEX IF NOT EXISTS idx_sheet_battles_front
                ON sheet_battles (d1, dsp1, dsp2);
            CREATE INDEX IF NOT EXISTS idx_sheet_battles_defense
                ON sheet_battles (d1, d2, d3, d4, dsp1, dsp2);
            CREATE TABLE IF NOT EXISTS sheet_sync (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                synced_at_epoch INTEGER NOT NULL,
                synced_at TEXT NOT NULL DEFAULT (datetime('now', 'localtime')),
                source_url TEXT NOT NULL,
                total INTEGER NOT NULL,
                imported INTEGER NOT NULL,
                duplicates INTEGER NOT NULL,
                skipped INTEGER NOT NULL,
                unresolved TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS ranking_sessions (
                id INTEGER PRIMARY KEY,
                observed_at TEXT NOT NULL DEFAULT (datetime('now', 'localtime')),
                observed_at_epoch INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS ranking_entries (
                session_id INTEGER NOT NULL REFERENCES ranking_sessions (id) ON DELETE CASCADE,
                rank INTEGER NOT NULL CHECK (rank >= 1 AND rank <= 100),
                player INTEGER REFERENCES players (id),
                d1 INTEGER NOT NULL,
                d1_star INTEGER,
                d1_weapon INTEGER,
                sp1 INTEGER,
                sp1_star INTEGER,
                sp1_weapon INTEGER,
                sp2 INTEGER,
                sp2_star INTEGER,
                sp2_weapon INTEGER,
                observed_at_epoch INTEGER NOT NULL,
                PRIMARY KEY (session_id, rank)
            );
            CREATE INDEX IF NOT EXISTS idx_ranking_entries_player
                ON ranking_entries (player, observed_at_epoch DESC);
            CREATE INDEX IF NOT EXISTS idx_ranking_entries_front
                ON ranking_entries (d1, sp1, sp2, observed_at_epoch DESC);",
            every = SLOTS.join(", ")
        ))?;
        // A column a later version keeps: an older database gains it, empty for the rows it
        // holds. Which side of a battle the user's own is (kept since 0.1.11), and what a
        // registration was told with (0.1.16 and older kept its students alone).
        let gains = |table: &str, column: &str, kind: &str| -> rusqlite::Result<()> {
            let there: i64 = connection.query_row(
                "SELECT COUNT(*) FROM pragma_table_info(?1) WHERE name = ?2",
                [table, column],
                |row| row.get(0),
            )?;
            if there == 0 {
                let gain = format!("ALTER TABLE {table} ADD COLUMN {column} {kind}");
                connection.execute_batch(&gain)?;
            }
            Ok(())
        };
        gains("players", "icon", "BLOB")?;
        gains("battles", "user_attacked", "INTEGER")?;
        gains("registered", "reported_battles", "INTEGER")?;
        gains("registered", "reported_wins", "INTEGER")?;
        gains("registered", "url", "TEXT")?;
        // 0.1.17 alone kept those barred as rows of `tiers` under a number of their own, a
        // student in a tier or barred and never both. They are barred in `barred` again,
        // which says nothing of tiers; the tier 0.1.17 wiped as it barred a student cannot
        // be told any more, so she comes back of no tier.
        let old: i64 = connection.query_row(
            "SELECT COUNT(*) FROM tiers WHERE tier = ?1",
            [BARRED_AS_A_TIER],
            |row| row.get(0),
        )?;
        if old > 0 {
            connection.execute_batch(&format!(
                "BEGIN;
                 INSERT OR IGNORE INTO barred (student)
                 SELECT student FROM tiers WHERE tier = {BARRED_AS_A_TIER};
                 DELETE FROM tiers WHERE tier = {BARRED_AS_A_TIER};
                 COMMIT;"
            ))?;
        }
        // The versions 0.1.4 to 0.1.7 kept the rows at places in one line (`listed`), some
        // of them wrong. What a record told of a row is taken over, each row by itself
        // (the upper first); where the rows stand is seen anew. A record that has its row
        // here already keeps it: an old version run in between makes its table anew.
        let old: i64 = connection.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'listed'",
            [],
            |row| row.get(0),
        )?;
        if old > 0 {
            connection.execute_batch(
                "BEGIN;
                 INSERT OR IGNORE INTO list_rows (attacked, won, opponent, earliest, latest, battle)
                 SELECT attacked, won, opponent, earliest, latest, battle FROM listed
                 WHERE battle IS NOT NULL ORDER BY place DESC;
                 DROP TABLE listed;
                 COMMIT;",
            )?;
        }
        // The versions 0.1.8 and 0.1.9 could take the rows in sight for rows one off along
        // a run of rows that tell the same, and kept what followed from it: a row that is
        // not in the list, rows cut off from the rows under them. Which rows of a database
        // they wrote are such cannot be told, so what they kept is dropped once, but for
        // what a record told: the rows that have a record stay, each by itself.
        let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version < 1 {
            connection.execute_batch(
                "BEGIN;
                 UPDATE list_rows SET above = NULL;
                 DELETE FROM list_rows WHERE battle IS NULL;
                 PRAGMA user_version = 1;
                 COMMIT;",
            )?;
        }
        let store = Self(connection, RefCell::new(PlayerCache::default()));
        store.tighten_all_chains()?;
        Ok(store)
    }

    /// Keeps a battle; `false` for one kept before.
    pub fn save(&self, battle: &Battle) -> rusqlite::Result<bool> {
        Ok(self.keep(battle)?.new)
    }

    /// Keeps a battle, or finds it kept: its number either way.
    pub fn keep(&self, battle: &Battle) -> rusqlite::Result<Saved> {
        let fingerprint = fingerprint(battle);
        // Asked before the players are looked up, so a battle kept before makes no player.
        let kept = self.0.query_row(
            "SELECT id FROM battles WHERE fingerprint = ?1",
            [&fingerprint],
            |row| row.get(0),
        );
        if let Some(id) = kept.optional()? {
            return Ok(Saved { id, new: false });
        }
        let player = |party: &Party| self.opponent(party.plate.as_ref());
        let mut values: Vec<Value> = vec![
            player(&battle.attacker)?.into(),
            player(&battle.defender)?.into(),
            battle.attacker_won.into(),
        ];
        let fighters = battle.attacker.team.iter().chain(&battle.defender.team);
        values.extend(fighters.map(|fighter| Value::from(fighter.student)));
        values.push(fingerprint.into());
        values.push(battle.user_attacked.into());
        let marks = vec!["?"; values.len()].join(", ");
        let sql = format!(
            "INSERT INTO battles (attacker, defender, attacker_won, {}, fingerprint,
                                  user_attacked)
             VALUES ({marks})",
            SLOTS.join(", ")
        );
        self.0.execute(&sql, params_from_iter(values))?;
        Ok(Saved {
            id: self.0.last_insert_rowid(),
            new: true,
        })
    }

    /// The player of a name the game draws: one kept whose plate draws the same name, or a
    /// new one; none for no name (an anonymous player).
    pub fn opponent(&self, name: Option<&Plate>) -> rusqlite::Result<Option<i64>> {
        let Some(plate) = name else {
            return Ok(None);
        };
        if let Some(known) = self.known(plate)? {
            return Ok(Some(known));
        }
        self.0
            .execute("INSERT INTO players (plate) VALUES (?1)", [plate.png()])?;
        let id = self.0.last_insert_rowid();
        let mut cache = self.1.borrow_mut();
        if cache.loaded {
            let (width, height) = plate.0.dimensions();
            let entry = CachedPlayer {
                id,
                width,
                height,
                plate: plate.clone(),
            };
            match cache.entries.binary_search_by_key(&id, |e| e.id) {
                Ok(pos) => cache.entries[pos] = entry,
                Err(pos) => cache.entries.insert(pos, entry),
            }
        }
        Ok(Some(id))
    }

    /// The rows of the game's list kept whose time reaches `from` (seconds since 1970) or
    /// later, in the order they were kept: an older row is no row in sight.
    pub fn listed(&self, from: i64) -> rusqlite::Result<Vec<Listed>> {
        let mut rows = self.0.prepare(
            "SELECT id, above, attacked, won, opponent, earliest, latest, battle FROM list_rows
             WHERE latest >= ?1 ORDER BY id",
        )?;
        rows.query_map([from], |row| {
            Ok(Listed {
                id: row.get(0)?,
                above: row.get(1)?,
                fight: Fight {
                    attacked: row.get(2)?,
                    won: row.get(3)?,
                    opponent: row.get(4)?,
                },
                range: (row.get(5)?, row.get(6)?),
                battle: row.get(7)?,
            })
        })?
        .collect()
    }

    /// Keeps a row of the game's list, by itself (see `join`): its number.
    pub fn list(&self, row: &Sighting) -> rusqlite::Result<i64> {
        self.0.execute(
            "INSERT INTO list_rows (attacked, won, opponent, earliest, latest)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                row.fight.attacked,
                row.fight.won,
                row.fight.opponent,
                row.range.0,
                row.range.1
            ],
        )?;
        Ok(self.0.last_insert_rowid())
    }

    fn write_range(&self, row: i64, range: (i64, i64)) -> rusqlite::Result<()> {
        self.0.execute(
            "UPDATE list_rows SET earliest = ?2, latest = ?3 WHERE id = ?1",
            rusqlite::params![row, range.0, range.1],
        )?;
        Ok(())
    }

    /// Walks `above` pointers upward from `id` to the top-most row of its connected chain.
    fn list_chain_root(&self, id: i64) -> rusqlite::Result<Option<i64>> {
        let mut cur = id;
        let mut visited = HashSet::new();
        for _ in 0..10_000 {
            let parent: Option<Option<i64>> = self
                .0
                .query_row("SELECT above FROM list_rows WHERE id = ?1", [cur], |r| {
                    r.get(0)
                })
                .optional()?;
            let Some(parent) = parent else {
                return Ok((cur != id).then_some(cur));
            };
            visited.insert(cur);
            match parent {
                Some(p) if !visited.contains(&p) => cur = p,
                _ => return Ok(Some(cur)),
            }
        }
        Ok(Some(cur))
    }

    /// Propagates order monotonicity and linked `battles.seen_at` upper bounds along the
    /// connected `list_rows` chain rooted at `root`. Returns `true` if any battle-linked
    /// row's time range narrowed.
    fn tighten_chain_from_root(&self, root: i64) -> rusqlite::Result<bool> {
        let mut stmt = self.0.prepare(
            "WITH RECURSIVE chain (depth, id, earliest, latest, battle) AS (
                 SELECT 0, id, earliest, latest, battle
                 FROM list_rows
                 WHERE id = ?1
                 UNION ALL
                 SELECT chain.depth + 1, r.id, r.earliest, r.latest, r.battle
                 FROM list_rows r
                 JOIN chain ON r.above = chain.id
                 WHERE chain.depth < 10000
             )
             SELECT c.id, c.earliest, c.latest, c.battle IS NOT NULL,
                    CAST(strftime('%s', b.seen_at, 'utc') AS INTEGER)
             FROM chain c
             LEFT JOIN battles b ON b.id = c.battle
             ORDER BY c.depth ASC",
        )?;
        let mut rows: Vec<(i64, bool, ChainRow)> = Vec::new();
        let mut seen_ids = HashSet::new();
        let mapped = stmt.query_map([root], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, bool>(3)?,
                ChainRow {
                    range: (row.get(1)?, row.get(2)?),
                    seen_at: row.get(4)?,
                },
            ))
        })?;
        for item in mapped {
            let (id, has_battle, entry) = item?;
            if !seen_ids.insert(id) {
                break;
            }
            rows.push((id, has_battle, entry));
        }
        drop(stmt);
        if rows.is_empty() {
            return Ok(false);
        }
        let input: Vec<ChainRow> = rows.iter().map(|(_, _, entry)| *entry).collect();
        let tightened = listing::tighten_chain(&input);
        let mut linked_changed = false;
        for ((id, has_battle, old), new_range) in rows.into_iter().zip(tightened) {
            if new_range != old.range {
                self.write_range(id, new_range)?;
                linked_changed |= has_battle;
            }
        }
        Ok(linked_changed)
    }

    fn tighten_chain(&self, row: i64) -> rusqlite::Result<bool> {
        let Some(root) = self.list_chain_root(row)? else {
            return Ok(false);
        };
        self.tighten_chain_from_root(root)
    }

    fn tighten_chains(&self, rows: &[i64]) -> rusqlite::Result<bool> {
        let mut seen_roots = HashSet::new();
        let mut linked_changed = false;
        for &row in rows {
            if let Some(root) = self.list_chain_root(row)?
                && seen_roots.insert(root)
            {
                linked_changed |= self.tighten_chain_from_root(root)?;
            }
        }
        Ok(linked_changed)
    }

    fn tighten_all_chains(&self) -> rusqlite::Result<()> {
        let mut stmt = self
            .0
            .prepare("SELECT id FROM list_rows WHERE above IS NULL ORDER BY id")?;
        let roots: Vec<i64> = stmt
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        for root in roots {
            self.tighten_chain_from_root(root)?;
        }
        Ok(())
    }

    /// Narrows the time of a row kept, then propagates chain monotonicity and `seen_at` bounds.
    pub fn narrow(&self, row: i64, range: (i64, i64)) -> rusqlite::Result<()> {
        if range.0 > range.1 {
            return Ok(());
        }
        self.write_range(row, range)?;
        self.tighten_chain(row)?;
        Ok(())
    }

    fn join_raw(&self, upper: i64, lower: i64) -> rusqlite::Result<bool> {
        let above: Option<i64> = self.0.query_row(
            "SELECT above FROM list_rows WHERE id = ?1",
            [lower],
            |row| row.get(0),
        )?;
        if above == Some(upper) {
            return Ok(false);
        }
        self.0.execute(
            "UPDATE list_rows SET above = NULL WHERE above = ?1",
            [upper],
        )?;
        self.0.execute(
            "WITH RECURSIVE under (id) AS (
                 SELECT ?2 UNION SELECT r.id FROM list_rows r JOIN under ON r.above = under.id
             )
             UPDATE list_rows SET above = NULL WHERE id = ?1 AND id IN (SELECT id FROM under)",
            [upper, lower],
        )?;
        self.0.execute(
            "UPDATE list_rows SET above = ?1 WHERE id = ?2",
            [upper, lower],
        )?;
        Ok(true)
    }

    /// Keeps that the row `lower` stands right under the row `upper`: the list showed them
    /// so. What was kept against it gives way: another row under `upper`, and `upper`
    /// under a row that hangs under `lower` (never a ring).
    pub fn join(&self, upper: i64, lower: i64) -> rusqlite::Result<()> {
        if self.join_raw(upper, lower)? {
            self.tighten_chain(lower)?;
        }
        Ok(())
    }

    /// Safely bridges two open chain endpoints (`upper` with no child below it and `lower`
    /// with no parent above it) when scroll continuity proves they stand adjacent. Returns
    /// `true` when a new link was written.
    pub(crate) fn join_boundary(&self, upper: i64, lower: i64) -> rusqlite::Result<bool> {
        if upper == lower {
            return Ok(false);
        }
        let (Some(upper_row), Some(lower_row)) = (self.list_row(upper)?, self.list_row(lower)?)
        else {
            return Ok(false);
        };
        if lower_row.above.is_some() || self.list_row_below(upper)?.is_some() {
            return Ok(false);
        }
        if lower_row.range.0 > 0 && upper_row.range.1 + listing::SLACK < lower_row.range.0 {
            return Ok(false);
        }
        if self.list_run_summary(upper)?.0 == self.list_run_summary(lower)?.0 {
            return Ok(false);
        }
        self.join(upper, lower)?;
        Ok(true)
    }

    #[cfg(test)]
    pub(crate) fn set_battle_seen_at_for_test(&self, id: i64, epoch: i64) -> rusqlite::Result<()> {
        self.0.execute(
            "UPDATE battles SET seen_at = datetime(?2, 'unixepoch', 'localtime') WHERE id = ?1",
            [id, epoch],
        )?;
        Ok(())
    }

    /// Battles already recorded in `battles` that are not yet linked to any `list_rows` row
    /// and whose `seen_at` is at or after `from` (Unix epoch seconds).
    pub(crate) fn unlinked_battles(&self, from: i64) -> rusqlite::Result<Vec<UnlinkedBattle>> {
        struct RawUnlinked {
            id: i64,
            attacker: Option<i64>,
            defender: Option<i64>,
            attacker_won: bool,
            user_attacked: Option<bool>,
            seen_at: i64,
        }
        let mut stmt = self.0.prepare(
            "SELECT b.id, b.attacker, b.defender, b.attacker_won, b.user_attacked,
                    CAST(strftime('%s', b.seen_at, 'utc') AS INTEGER) AS seen_epoch
             FROM battles b
             WHERE NOT EXISTS (SELECT 1 FROM list_rows l WHERE l.battle = b.id)
               AND CAST(strftime('%s', b.seen_at, 'utc') AS INTEGER) >= ?1
             ORDER BY b.id",
        )?;
        let raw: Vec<RawUnlinked> = stmt
            .query_map([from], |row| {
                Ok(RawUnlinked {
                    id: row.get(0)?,
                    attacker: row.get(1)?,
                    defender: row.get(2)?,
                    attacker_won: row.get(3)?,
                    user_attacked: row.get(4)?,
                    seen_at: row.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut me_cache: Option<Option<i64>> = None;
        let mut battles = Vec::with_capacity(raw.len());
        for RawUnlinked {
            id,
            attacker,
            defender,
            attacker_won,
            user_attacked,
            seen_at,
        } in raw
        {
            let fight = match user_attacked {
                Some(true) => Some(Fight {
                    attacked: true,
                    won: attacker_won,
                    opponent: defender,
                }),
                Some(false) => Some(Fight {
                    attacked: false,
                    won: !attacker_won,
                    opponent: attacker,
                }),
                None => {
                    let me = match me_cache {
                        Some(me) => me,
                        None => {
                            let loaded = self.me()?;
                            me_cache = Some(loaded);
                            loaded
                        }
                    };
                    match me {
                        Some(me) if attacker == Some(me) && defender != Some(me) => Some(Fight {
                            attacked: true,
                            won: attacker_won,
                            opponent: defender,
                        }),
                        Some(me) if defender == Some(me) && attacker != Some(me) => Some(Fight {
                            attacked: false,
                            won: !attacker_won,
                            opponent: attacker,
                        }),
                        _ => None,
                    }
                }
            };
            if let Some(fight) = fight {
                battles.push(UnlinkedBattle { id, fight, seen_at });
            }
        }
        Ok(battles)
    }

    /// The row kept right above the row `of` (`above`), or right under it.
    fn beside(&self, of: i64, above: bool) -> rusqlite::Result<Option<Told>> {
        let which = if above {
            "id = (SELECT above FROM list_rows WHERE id = ?1)"
        } else {
            "above = ?1"
        };
        let sql =
            format!("SELECT id, attacked, won, opponent, battle FROM list_rows WHERE {which}");
        let row = self.0.query_row(&sql, [of], |row| {
            Ok(Told {
                id: row.get(0)?,
                sure: true,
                fight: Fight {
                    attacked: row.get(1)?,
                    won: row.get(2)?,
                    opponent: row.get(3)?,
                },
                battle: row.get(4)?,
            })
        });
        row.optional()
    }

    /// Loads one `list_rows` entry by id.
    fn list_row(&self, id: i64) -> rusqlite::Result<Option<Listed>> {
        self.0
            .query_row(
                "SELECT id, above, attacked, won, opponent, earliest, latest, battle
                 FROM list_rows WHERE id = ?1",
                [id],
                |row| {
                    Ok(Listed {
                        id: row.get(0)?,
                        above: row.get(1)?,
                        fight: Fight {
                            attacked: row.get(2)?,
                            won: row.get(3)?,
                            opponent: row.get(4)?,
                        },
                        range: (row.get(5)?, row.get(6)?),
                        battle: row.get(7)?,
                    })
                },
            )
            .optional()
    }

    /// Loads the `list_rows` entry standing directly below `id`, if any.
    fn list_row_below(&self, id: i64) -> rusqlite::Result<Option<Listed>> {
        self.0
            .query_row(
                "SELECT id, above, attacked, won, opponent, earliest, latest, battle
                 FROM list_rows WHERE above = ?1",
                [id],
                |row| {
                    Ok(Listed {
                        id: row.get(0)?,
                        above: row.get(1)?,
                        fight: Fight {
                            attacked: row.get(2)?,
                            won: row.get(3)?,
                            opponent: row.get(4)?,
                        },
                        range: (row.get(5)?, row.get(6)?),
                        battle: row.get(7)?,
                    })
                },
            )
            .optional()
    }

    /// Summarizes the connected `above` run containing `id`: `(root_id, battles, rows)`.
    fn list_run_summary(&self, id: i64) -> rusqlite::Result<(i64, usize, usize)> {
        let root = self.list_chain_root(id)?.unwrap_or(id);
        let (battles, rows): (i64, i64) = self.0.query_row(
            "WITH RECURSIVE run (id, battle) AS (
                 SELECT id, battle FROM list_rows WHERE id = ?1
                 UNION ALL
                 SELECT r.id, r.battle FROM list_rows r JOIN run ON r.above = run.id
             )
             SELECT COALESCE(SUM(CASE WHEN battle IS NOT NULL THEN 1 ELSE 0 END), 0), COUNT(*)
             FROM run",
            [root],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok((root, battles.max(0) as usize, rows.max(0) as usize))
    }

    /// Takes a battle kept for the record of a row: the row's time is the battle's from
    /// here on, and no other row's. A row that had it and tells the same fight takes the
    /// record this row had instead: of rows that tell the same, Rio may have taken one for
    /// another, and neither is left without its record.
    ///
    /// When `row` is an unlinked duplicate (`battle IS NULL`) in a separate run from an
    /// already-linked duplicate `other` of the same fight and overlapping time (at least
    /// one in a multi-row run, with compatible neighbors), the two duplicate rows are
    /// consolidated into the stronger run instead of stripping `battle` back and forth.
    pub fn link(&self, row: i64, battle: i64) -> rusqlite::Result<()> {
        let target = self
            .list_row(row)?
            .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        let other = self
            .0
            .query_row(
                "SELECT o.id, o.above, o.attacked, o.won, o.opponent, o.earliest, o.latest, o.battle
                 FROM list_rows o JOIN list_rows r ON r.id = ?1
                 WHERE o.battle = ?2 AND o.id <> ?1 AND o.attacked = r.attacked AND o.won = r.won
                       AND o.opponent IS r.opponent",
                [row, battle],
                |r| {
                    Ok(Listed {
                        id: r.get(0)?,
                        above: r.get(1)?,
                        fight: Fight {
                            attacked: r.get(2)?,
                            won: r.get(3)?,
                            opponent: r.get(4)?,
                        },
                        range: (r.get(5)?, r.get(6)?),
                        battle: r.get(7)?,
                    })
                },
            )
            .optional()?;
        if target.battle.is_none()
            && let Some(other) = other
            && listing::ranges_overlap_half(target.range, other.range)
        {
            let target_run = self.list_run_summary(target.id)?;
            let other_run = self.list_run_summary(other.id)?;
            if target_run.0 != other_run.0 && (target_run.2 >= 2 || other_run.2 >= 2) {
                let target_above = target
                    .above
                    .map(|id| self.list_row(id))
                    .transpose()?
                    .flatten();
                let other_above = other
                    .above
                    .map(|id| self.list_row(id))
                    .transpose()?
                    .flatten();
                let target_below = self.list_row_below(target.id)?;
                let other_below = self.list_row_below(other.id)?;
                let compatible = |a: Option<&Listed>, b: Option<&Listed>| match (a, b) {
                    (Some(a), Some(b)) => {
                        a.fight.attacked == b.fight.attacked
                            && a.fight.won == b.fight.won
                            && a.range.0 <= b.range.1 + 60
                            && b.range.0 <= a.range.1 + 60
                    }
                    _ => true,
                };
                if compatible(target_above.as_ref(), other_above.as_ref())
                    && compatible(target_below.as_ref(), other_below.as_ref())
                {
                    let (survivor, victim, survivor_below, victim_below) =
                        if (other_run.1, other_run.2, std::cmp::Reverse(other.id))
                            >= (target_run.1, target_run.2, std::cmp::Reverse(target.id))
                        {
                            (other, target, other_below, target_below)
                        } else {
                            (target, other, target_below, other_below)
                        };
                    let merged = listing::narrowed(survivor.range, victim.range);
                    let tx = self.0.unchecked_transaction()?;
                    if merged != survivor.range {
                        tx.execute(
                            "UPDATE list_rows SET earliest = ?2, latest = ?3 WHERE id = ?1",
                            rusqlite::params![survivor.id, merged.0, merged.1],
                        )?;
                    }
                    tx.execute(
                        "UPDATE list_rows SET above = NULL WHERE id = ?1",
                        [victim.id],
                    )?;
                    tx.execute(
                        "UPDATE list_rows SET above = NULL WHERE above = ?1",
                        [victim.id],
                    )?;
                    if survivor.id != other.id {
                        tx.execute(
                            "UPDATE list_rows SET battle = NULL WHERE id = ?1",
                            [victim.id],
                        )?;
                        tx.execute(
                            "UPDATE list_rows SET battle = ?2 WHERE id = ?1",
                            [survivor.id, battle],
                        )?;
                    }
                    tx.execute("DELETE FROM list_rows WHERE id = ?1", [victim.id])?;
                    if survivor.above.is_none()
                        && let Some(va) = victim.above
                    {
                        tx.execute(
                            "UPDATE list_rows SET above = ?2 WHERE id = ?1",
                            [survivor.id, va],
                        )?;
                    }
                    if survivor_below.is_none()
                        && let Some(vb) = victim_below
                    {
                        tx.execute(
                            "UPDATE list_rows SET above = ?2 WHERE id = ?1",
                            [vb.id, survivor.id],
                        )?;
                    }
                    tx.commit()?;
                    self.tighten_chain(survivor.id)?;
                    return Ok(());
                }
            }
        }
        let had = target.battle;
        let other = other.map(|o| o.id);
        self.0.execute(
            "UPDATE list_rows SET battle = NULL WHERE battle = ?2 AND id <> ?1",
            [row, battle],
        )?;
        self.0.execute(
            "UPDATE list_rows SET battle = ?2 WHERE id = ?1",
            [row, battle],
        )?;
        let mut touched = vec![row];
        if let (Some(other), Some(had)) = (other, had.filter(|had| *had != battle)) {
            self.0.execute(
                "UPDATE list_rows SET battle = ?2 WHERE id = ?1",
                [other, had],
            )?;
            touched.push(other);
        }
        self.tighten_chains(&touched)?;
        Ok(())
    }

    fn data_version(&self) -> rusqlite::Result<i64> {
        self.0
            .query_row("PRAGMA data_version", [], |row| row.get(0))
    }

    fn ensure_player_cache(&self) -> rusqlite::Result<()> {
        let version = self.data_version()?;
        {
            let cache = self.1.borrow();
            if cache.loaded && cache.data_version == version {
                return Ok(());
            }
        }
        let mut players = self
            .0
            .prepare("SELECT id, plate FROM players ORDER BY id")?;
        let mut rows = players.query([])?;
        let mut entries = Vec::new();
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let kept: Vec<u8> = row.get(1)?;
            if let Some(plate) = Plate::from_png(&kept) {
                let (width, height) = plate.0.dimensions();
                entries.push(CachedPlayer {
                    id,
                    width,
                    height,
                    plate,
                });
            }
        }
        let mut cache = self.1.borrow_mut();
        cache.entries = entries;
        cache.data_version = version;
        cache.loaded = true;
        cache.loads += 1;
        Ok(())
    }

    /// The player kept whose plate draws the same name.
    pub fn known(&self, plate: &Plate) -> rusqlite::Result<Option<i64>> {
        self.ensure_player_cache()?;
        let (target_w, target_h) = plate.0.dimensions();
        let cache = self.1.borrow();
        for entry in &cache.entries {
            if entry.height == target_h
                && entry.width.abs_diff(target_w) <= PLATE_SLACK
                && entry.plate.same(plate)
            {
                return Ok(Some(entry.id));
            }
        }
        Ok(None)
    }

    /// The user's own player: the one on the user's side of the battle kept last that
    /// tells its side. Of battles kept before the side was (0.1.10 and older), the player
    /// in the most of them: every record shows the user.
    pub fn me(&self) -> rusqlite::Result<Option<i64>> {
        let told = self.0.query_row(
            "SELECT CASE WHEN user_attacked THEN attacker ELSE defender END FROM battles
             WHERE user_attacked IS NOT NULL ORDER BY id DESC LIMIT 1",
            [],
            |row| row.get::<_, Option<i64>>(0),
        );
        if let Some(me) = told.optional()?.flatten() {
            return Ok(Some(me));
        }
        let most = self.0.query_row(
            "SELECT player FROM (
                 SELECT attacker AS player FROM battles UNION ALL SELECT defender FROM battles
             ) WHERE player IS NOT NULL GROUP BY player ORDER BY COUNT(*) DESC, player LIMIT 1",
            [],
            |row| row.get(0),
        );
        most.optional()
    }

    /// The attacks against a defense (D1 to D4, then the specials), using the default
    /// spreadsheet bias policy.
    pub fn attacks(&self, defense: [i64; 6]) -> rusqlite::Result<Vec<Tried>> {
        self.attacks_with(defense, SheetBiasPolicy::default())
    }

    /// The attacks against a defense (D1 to D4, then the specials): those of the battles
    /// kept, those the user registered, and those from the imported spreadsheet under `bias`,
    /// the one likeliest to win first (see `ranked_with`); of those `ranked_with` does not
    /// tell apart, the one fought or registered last first.
    pub fn attacks_with(
        &self,
        mut defense: [i64; 6],
        bias: SheetBiasPolicy,
    ) -> rusqlite::Result<Vec<Tried>> {
        defense[4..].sort_unstable();
        let against = "d1 = ?1 AND d2 = ?2 AND d3 = ?3 AND d4 = ?4 AND dsp1 = ?5 AND dsp2 = ?6";
        let team = |row: &rusqlite::Row<'_>| -> rusqlite::Result<[i64; 6]> {
            let mut attack = [0; 6];
            for (slot, student) in attack.iter_mut().enumerate() {
                *student = row.get(slot)?;
            }
            Ok(attack)
        };
        // Each attack with when it was last heard of (and the number of that battle or
        // registration, for two of one second).
        let mut fought = self.0.prepare(&format!(
            "SELECT a1, a2, a3, a4, asp1, asp2, SUM(attacker_won), COUNT(*), MAX(seen_at), MAX(id)
             FROM battles WHERE {against} GROUP BY a1, a2, a3, a4, asp1, asp2"
        ))?;
        let mut heard: Vec<(Tried, (String, i64))> = fought
            .query_map(defense, |row| {
                let tried = Tried {
                    attack: team(row)?,
                    wins: row.get(6)?,
                    battles: row.get(7)?,
                    registered: false,
                    reported: None,
                    sheet: None,
                };
                Ok((tried, (row.get(8)?, row.get(9)?)))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut told = self.0.prepare(&format!(
            "SELECT a1, a2, a3, a4, asp1, asp2, reported_battles, reported_wins, added_at, id
             FROM registered WHERE {against}"
        ))?;
        let told = told.query_map(defense, |row| {
            let (battles, wins): (Option<u32>, Option<u32>) = (row.get(6)?, row.get(7)?);
            let reported =
                (battles.zip(wins)).and_then(|(battles, wins)| Reported::new(battles, wins));
            Ok((team(row)?, reported, (row.get(8)?, row.get(9)?)))
        })?;
        for told in told {
            let (attack, reported, at): ([i64; 6], Option<Reported>, (String, i64)) = told?;
            let known = heard.iter_mut().find(|(tried, _)| tried.attack == attack);
            match known {
                Some((tried, last)) => {
                    (tried.registered, tried.reported) = (true, reported);
                    if at > *last {
                        *last = at;
                    }
                }
                None => {
                    let tried = Tried {
                        attack,
                        wins: 0,
                        battles: 0,
                        registered: true,
                        reported,
                        sheet: None,
                    };
                    heard.push((tried, at));
                }
            }
        }
        // External spreadsheet reference rows for this defense.
        let stats_filter = if bias == SheetBiasPolicy::Exclude {
            " AND stats = 1"
        } else {
            ""
        };
        let mut sheet_stmt = self.0.prepare(&format!(
            "SELECT a1, a2, a3, a4, asp1, asp2, attacker_won, stats, video_url, imported_at, id
             FROM sheet_battles WHERE {against}{stats_filter}
             ORDER BY attacker_won DESC, id DESC"
        ))?;
        let mut sheet_groups: Vec<([i64; 6], SheetRecord, (String, i64))> = Vec::new();
        let sheet_rows = sheet_stmt.query_map(defense, |row| {
            Ok((
                team(row)?,
                row.get::<_, bool>(6)?,
                row.get::<_, bool>(7)?,
                row.get::<_, Option<String>>(8)?,
                (row.get::<_, String>(9)?, row.get::<_, i64>(10)?),
            ))
        })?;
        for item in sheet_rows {
            let (attack, won, stats, video_url, at) = item?;
            let pos = sheet_groups
                .iter()
                .position(|(known, _, _)| *known == attack)
                .unwrap_or_else(|| {
                    sheet_groups.push((attack, SheetRecord::default(), at.clone()));
                    sheet_groups.len() - 1
                });
            let (_, record, last) = &mut sheet_groups[pos];
            if stats {
                record.stats_battles = record.stats_battles.saturating_add(1);
                if won {
                    record.stats_wins = record.stats_wins.saturating_add(1);
                }
            } else {
                record.biased_battles = record.biased_battles.saturating_add(1);
                if won {
                    record.biased_wins = record.biased_wins.saturating_add(1);
                }
            }
            if let Some(url) = video_url
                && source::of_web(&url)
                && record.video_urls.len() < 5
                && !record.video_urls.contains(&url)
            {
                record.video_urls.push(url);
            }
            if at > *last {
                *last = at;
            }
        }
        for (attack, record, at) in sheet_groups {
            let known = heard.iter_mut().find(|(tried, _)| tried.attack == attack);
            match known {
                Some((tried, _)) => {
                    tried.sheet = Some(record);
                }
                None => {
                    let tried = Tried {
                        attack,
                        wins: 0,
                        battles: 0,
                        registered: false,
                        reported: None,
                        sheet: Some(record),
                    };
                    heard.push((tried, at));
                }
            }
        }
        heard.sort_by(|(_, one), (_, other)| other.cmp(one));
        Ok(ranked_with(
            heard.into_iter().map(|(tried, _)| tried).collect(),
            bias,
        ))
    }

    /// What the records say against a front at the time `now` (seconds since 1970), using
    /// the default spreadsheet bias policy.
    pub fn counsel(&self, front: &Front, opponent: Who<'_>, now: i64) -> rusqlite::Result<Counsel> {
        self.counsel_with(front, opponent, now, SheetBiasPolicy::default())
    }

    /// What the records say against a front at the time `now` (seconds since 1970) under
    /// `bias`: the defenses that may stand behind it (see `likely`), each with the attacks
    /// that won against it.
    pub fn counsel_with(
        &self,
        front: &Front,
        opponent: Who<'_>,
        now: i64,
        bias: SheetBiasPolicy,
    ) -> rusqlite::Result<Counsel> {
        let opponent = match opponent {
            Who::Named(plate) => (self.known(plate)?, false),
            // One who took the word for a name is known by it as any other player: the
            // dialog writes both the same.
            Who::Hidden => (self.known(Plate::word())?, true),
            Who::Untold => (None, false),
        };
        let mut specials = front.specials;
        specials.sort_unstable();
        // Only defenses are looked at: an attack's field differs. A battle was when its row
        // of the game's list tells (the middle of the time the row allows); one opened from
        // no row kept, when Rio saw it (a record is of the last days).
        let mut defended = self.0.prepare(
            "SELECT defender, d2, d3, d4, at, date(at, 'unixepoch', 'localtime'),
                    strftime('%H:%M', at, 'unixepoch', 'localtime') FROM (
                 SELECT b.id, b.defender, b.d2, b.d3, b.d4,
                        COALESCE((l.earliest + l.latest) / 2,
                                 CAST(strftime('%s', b.seen_at, 'utc') AS INTEGER)) AS at
                 FROM battles b LEFT JOIN list_rows l ON l.battle = b.id
                 WHERE b.d1 = ?1 AND b.dsp1 = ?2 AND b.dsp2 = ?3
             ) ORDER BY id",
        )?;
        let defended: Vec<Defended> = defended
            .query_map([front.first, specials[0], specials[1]], |row| {
                Ok(Defended {
                    defender: row.get(0)?,
                    rest: [row.get(1)?, row.get(2)?, row.get(3)?],
                    at: row.get(4)?,
                    day: row.get(5)?,
                    time: row.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        // The defenses the user registered behind the same front, newest registration first.
        let mut registered = self.0.prepare(
            "SELECT d2, d3, d4 FROM registered
             WHERE d1 = ?1 AND dsp1 = ?2 AND dsp2 = ?3
             GROUP BY d2, d3, d4
             ORDER BY MAX(id) DESC",
        )?;
        let registered: Vec<[i64; 3]> = registered
            .query_map([front.first, specials[0], specials[1]], |row| {
                Ok([row.get(0)?, row.get(1)?, row.get(2)?])
            })?
            .collect::<rusqlite::Result<_>>()?;
        // The defenses recorded in the imported spreadsheet behind the same front.
        let stats_filter = if bias == SheetBiasPolicy::Exclude {
            " AND stats = 1"
        } else {
            ""
        };
        let mut sheet_defenses_stmt = self.0.prepare(&format!(
            "SELECT d2, d3, d4, COUNT(*), MAX(id) FROM sheet_battles
             WHERE d1 = ?1 AND dsp1 = ?2 AND dsp2 = ?3{stats_filter}
             GROUP BY d2, d3, d4"
        ))?;
        let sheet_defenses: Vec<([i64; 3], u32, i64)> = sheet_defenses_stmt
            .query_map([front.first, specials[0], specials[1]], |row| {
                Ok((
                    [row.get(0)?, row.get(1)?, row.get(2)?],
                    row.get(3)?,
                    row.get(4)?,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut likely = likely(
            &defended,
            &registered,
            &sheet_defenses,
            opponent,
            self.me()?,
            now,
        );
        likely.truncate(SHOWN);
        for defense in &mut likely {
            let [second, third, fourth] = defense.rest;
            let [left, right] = specials;
            let mut tried =
                self.attacks_with([front.first, second, third, fourth, left, right], bias)?;
            tried.retain(|tried| {
                tried.wins > 0
                    || tried.registered
                    || tried.sheet.as_ref().is_some_and(|s| s.total_wins() > 0)
            });
            defense.attacks = tried;
        }
        let pool = self.defense_pool(bias)?;
        let index = StudentIndex::snapshot();
        let inferred = if likely.is_empty() {
            similar::infer_for_front(*front, &pool, bias, &index)
        } else {
            for defense in &mut likely {
                let [second, third, fourth] = defense.rest;
                let [left, right] = specials;
                let whole = [front.first, second, third, fourth, left, right];
                let exclude: Vec<[i64; 6]> = defense.attacks.iter().map(|t| t.attack).collect();
                defense.inferred = similar::infer_for_defense(whole, &exclude, &pool, bias, &index);
            }
            Vec::new()
        };
        Ok(Counsel { likely, inferred })
    }

    /// Aggregates winning attacks per defense across own battles, manual registrations, and
    /// imported spreadsheet records (respecting `bias`) for similar-defense inference.
    pub fn defense_pool(&self, bias: SheetBiasPolicy) -> rusqlite::Result<Vec<DefensePoolEntry>> {
        let team_at = |row: &rusqlite::Row<'_>, offset: usize| -> rusqlite::Result<[i64; 6]> {
            let mut team = [0i64; 6];
            for (slot, student) in team.iter_mut().enumerate() {
                *student = row.get(offset + slot)?;
            }
            team[4..].sort_unstable();
            Ok(team)
        };
        let mut by_defense: HashMap<[i64; 6], HashMap<[i64; 6], Tried>> = HashMap::new();

        // 1. Own battle records.
        let mut battle_stmt = self.0.prepare(
            "SELECT d1, d2, d3, d4, dsp1, dsp2, a1, a2, a3, a4, asp1, asp2,
                    SUM(attacker_won), COUNT(*)
             FROM battles
             GROUP BY d1, d2, d3, d4, dsp1, dsp2, a1, a2, a3, a4, asp1, asp2",
        )?;
        let battle_rows = battle_stmt.query_map([], |row| {
            Ok((
                team_at(row, 0)?,
                team_at(row, 6)?,
                row.get::<_, u32>(12)?,
                row.get::<_, u32>(13)?,
            ))
        })?;
        for row in battle_rows {
            let (defense, attack, wins, battles) = row?;
            let entry = by_defense.entry(defense).or_default();
            let slot = entry.entry(attack).or_insert_with(|| Tried {
                attack,
                wins: 0,
                battles: 0,
                registered: false,
                reported: None,
                sheet: None,
            });
            slot.wins = slot.wins.saturating_add(wins);
            slot.battles = slot.battles.saturating_add(battles);
        }

        // 2. Manual registrations.
        let mut reg_stmt = self.0.prepare(
            "SELECT d1, d2, d3, d4, dsp1, dsp2, a1, a2, a3, a4, asp1, asp2,
                    reported_battles, reported_wins
             FROM registered",
        )?;
        let reg_rows = reg_stmt.query_map([], |row| {
            let (battles, wins): (Option<u32>, Option<u32>) = (row.get(12)?, row.get(13)?);
            let reported = battles.zip(wins).and_then(|(b, w)| Reported::new(b, w));
            Ok((team_at(row, 0)?, team_at(row, 6)?, reported))
        })?;
        for row in reg_rows {
            let (defense, attack, reported) = row?;
            let entry = by_defense.entry(defense).or_default();
            let slot = entry.entry(attack).or_insert_with(|| Tried {
                attack,
                wins: 0,
                battles: 0,
                registered: false,
                reported: None,
                sheet: None,
            });
            slot.registered = true;
            slot.reported = reported;
        }

        // 3. Imported external spreadsheet records (respecting `SheetBiasPolicy`).
        let stats_filter = if bias == SheetBiasPolicy::Exclude {
            " WHERE stats = 1"
        } else {
            ""
        };
        let mut sheet_stmt = self.0.prepare(&format!(
            "SELECT d1, d2, d3, d4, dsp1, dsp2, a1, a2, a3, a4, asp1, asp2,
                    attacker_won, stats, video_url
             FROM sheet_battles{stats_filter}
             ORDER BY attacker_won DESC, id DESC"
        ))?;
        let sheet_rows = sheet_stmt.query_map([], |row| {
            Ok((
                team_at(row, 0)?,
                team_at(row, 6)?,
                row.get::<_, bool>(12)?,
                row.get::<_, bool>(13)?,
                row.get::<_, Option<String>>(14)?,
            ))
        })?;
        for row in sheet_rows {
            let (defense, attack, won, stats, video_url) = row?;
            let entry = by_defense.entry(defense).or_default();
            let slot = entry.entry(attack).or_insert_with(|| Tried {
                attack,
                wins: 0,
                battles: 0,
                registered: false,
                reported: None,
                sheet: None,
            });
            let record = slot.sheet.get_or_insert_with(SheetRecord::default);
            if stats {
                record.stats_battles = record.stats_battles.saturating_add(1);
                if won {
                    record.stats_wins = record.stats_wins.saturating_add(1);
                }
            } else {
                record.biased_battles = record.biased_battles.saturating_add(1);
                if won {
                    record.biased_wins = record.biased_wins.saturating_add(1);
                }
            }
            if let Some(url) = video_url
                && source::of_web(&url)
                && record.video_urls.len() < 5
                && !record.video_urls.contains(&url)
            {
                record.video_urls.push(url);
            }
        }

        let mut pool: Vec<DefensePoolEntry> = by_defense
            .into_iter()
            .filter_map(|(defense, attacks)| {
                let winning: Vec<Tried> = attacks
                    .into_values()
                    .filter(|tried| {
                        tried.wins > 0
                            || tried.registered
                            || tried.sheet.as_ref().is_some_and(|s| s.total_wins() > 0)
                    })
                    .collect();
                (!winning.is_empty()).then_some(DefensePoolEntry {
                    defense,
                    attacks: winning,
                })
            })
            .collect();
        pool.sort_by_key(|entry| entry.defense);
        Ok(pool)
    }

    /// Infers attacks against a full 6-student `defense` from similar defenses across all
    /// stored sources (`battles`, `registered`, `sheet_battles`).
    pub fn infer_similar_defense(
        &self,
        defense: [i64; 6],
        exclude_attacks: &[[i64; 6]],
        bias: SheetBiasPolicy,
    ) -> rusqlite::Result<Vec<InferredAttack>> {
        let pool = self.defense_pool(bias)?;
        Ok(similar::infer_for_defense(
            defense,
            exclude_attacks,
            &pool,
            bias,
            &StudentIndex::snapshot(),
        ))
    }

    /// Infers attacks against a visible `Front` (D1 + specials) from similar defenses across
    /// all stored sources when no exact-front defense exists.
    pub fn infer_similar_front(
        &self,
        front: &Front,
        bias: SheetBiasPolicy,
    ) -> rusqlite::Result<Vec<InferredAttack>> {
        let pool = self.defense_pool(bias)?;
        Ok(similar::infer_for_front(
            *front,
            &pool,
            bias,
            &StudentIndex::snapshot(),
        ))
    }

    /// Imports parsed spreadsheet rows into `sheet_battles` (deduplicating against existing
    /// rows and pruning rows removed upstream or from another `source_url`) and records the
    /// sync summary in `sheet_sync`.
    pub fn import_sheet_battles(
        &self,
        source_url: &str,
        parsed: &ParseResult,
        now_epoch: i64,
    ) -> rusqlite::Result<SheetSyncReport> {
        let tx = self.0.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM sheet_battles WHERE source_url != ?1",
            [source_url],
        )?;
        tx.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS _sheet_seen (fp TEXT PRIMARY KEY);
             DELETE FROM _sheet_seen;",
        )?;
        let insert_sql = format!(
            "INSERT OR IGNORE INTO sheet_battles (
                 source_url, attacker_won, {}, video_url, note, version, stats, fingerprint
             ) VALUES ({})",
            SLOTS.join(", "),
            marks(19)
        );
        let mut insert_stmt = tx.prepare(&insert_sql)?;
        let mut seen_stmt = tx.prepare("INSERT OR IGNORE INTO _sheet_seen (fp) VALUES (?1)")?;
        let mut imported: u32 = 0;
        let mut db_duplicates: u32 = 0;
        for battle in &parsed.battles {
            seen_stmt.execute([&battle.fingerprint])?;
            let teams = both(battle.attack, battle.defense);
            let mut values: Vec<Value> = Vec::with_capacity(19);
            values.push(source_url.to_owned().into());
            values.push(battle.attacker_won.into());
            values.extend(teams.map(Value::from));
            values.push(battle.video_url.clone().into());
            values.push(battle.note.clone().into());
            values.push(battle.version.clone().into());
            values.push(battle.stats.into());
            values.push(battle.fingerprint.clone().into());
            let changed = insert_stmt.execute(params_from_iter(values))?;
            if changed > 0 {
                imported = imported.saturating_add(1);
            } else {
                db_duplicates = db_duplicates.saturating_add(1);
            }
        }
        drop(insert_stmt);
        drop(seen_stmt);
        tx.execute(
            "DELETE FROM sheet_battles
             WHERE source_url = ?1 AND fingerprint NOT IN (SELECT fp FROM _sheet_seen)",
            [source_url],
        )?;
        let total: u32 =
            tx.query_row("SELECT COUNT(*) FROM sheet_battles", [], |row| row.get(0))?;
        let duplicates = parsed.duplicates.saturating_add(db_duplicates);
        let unresolved_json =
            serde_json::to_string(&parsed.unresolved).unwrap_or_else(|_| "[]".to_owned());
        tx.execute(
            "INSERT INTO sheet_sync (
                 id, synced_at_epoch, synced_at, source_url, total, imported, duplicates, skipped,
                 unresolved
             ) VALUES (1, ?1, datetime('now', 'localtime'), ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (id) DO UPDATE SET
                 synced_at_epoch = excluded.synced_at_epoch,
                 synced_at = excluded.synced_at,
                 source_url = excluded.source_url,
                 total = excluded.total,
                 imported = excluded.imported,
                 duplicates = excluded.duplicates,
                 skipped = excluded.skipped,
                 unresolved = excluded.unresolved",
            rusqlite::params![
                now_epoch,
                source_url,
                total,
                imported,
                duplicates,
                parsed.skipped,
                unresolved_json
            ],
        )?;
        let synced_at: String =
            tx.query_row("SELECT synced_at FROM sheet_sync WHERE id = 1", [], |row| {
                row.get(0)
            })?;
        tx.commit()?;
        Ok(SheetSyncReport {
            synced_at_epoch: now_epoch,
            synced_at,
            source_url: source_url.to_owned(),
            total,
            imported,
            duplicates,
            skipped: parsed.skipped,
            unresolved: parsed.unresolved.clone(),
        })
    }

    /// Returns the last recorded spreadsheet sync report, if any.
    pub fn sheet_sync(&self) -> rusqlite::Result<Option<SheetSyncReport>> {
        self.0
            .query_row(
                "SELECT synced_at_epoch, synced_at, source_url, total, imported, duplicates,
                        skipped, unresolved
                 FROM sheet_sync WHERE id = 1",
                [],
                |row| {
                    let unresolved_json: String = row.get(7)?;
                    let unresolved =
                        serde_json::from_str::<Vec<String>>(&unresolved_json).unwrap_or_default();
                    Ok(SheetSyncReport {
                        synced_at_epoch: row.get(0)?,
                        synced_at: row.get(1)?,
                        source_url: row.get(2)?,
                        total: row.get(3)?,
                        imported: row.get(4)?,
                        duplicates: row.get(5)?,
                        skipped: row.get(6)?,
                        unresolved,
                    })
                },
            )
            .optional()
    }

    /// Removes all imported spreadsheet battles and the recorded sync report.
    pub fn clear_sheet_battles(&self) -> rusqlite::Result<()> {
        self.0.execute_batch(
            "BEGIN;
             DELETE FROM sheet_battles;
             DELETE FROM sheet_sync;
             COMMIT;",
        )
    }

    /// The students the user sorted into tiers, each with its tier, by id. A number no
    /// tier has (a later version's) is passed over.
    pub fn tiers(&self) -> rusqlite::Result<Vec<(i64, Tier)>> {
        let mut tiers = self
            .0
            .prepare("SELECT student, tier FROM tiers ORDER BY student")?;
        let kept = tiers
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<Vec<(i64, i64)>>>()?;
        let known = |(student, rank)| Tier::of_rank(rank).map(|tier| (student, tier));
        Ok(kept.into_iter().filter_map(known).collect())
    }

    /// Puts `student` into a tier, out of the one the student was in; `None` takes the
    /// student out of the tiers. Whether the student is barred is another thing, kept
    /// apart (`bar`): this changes nothing of it.
    pub fn rank(&self, student: i64, tier: Option<Tier>) -> rusqlite::Result<()> {
        let Some(tier) = tier else {
            let out = "DELETE FROM tiers WHERE student = ?1";
            return self.0.execute(out, [student]).map(drop);
        };
        let into = "INSERT INTO tiers (student, tier) VALUES (?1, ?2)
                    ON CONFLICT (student) DO UPDATE SET tier = excluded.tier";
        self.0.execute(into, [student, tier.rank()]).map(drop)
    }

    /// Registers an attack told to win against a defense (each A1 to A4 or D1 to D4, then
    /// the specials, in either order) with what it was told with: the registration's
    /// number, and whether it is new. Teams registered before stay as they were registered.
    pub fn register(
        &self,
        attack: [i64; 6],
        defense: [i64; 6],
        source: &Source,
    ) -> rusqlite::Result<(i64, bool)> {
        let teams = both(attack, defense);
        let mut values: Vec<Value> = teams.map(Value::from).into();
        values.extend(told_with(source));
        let new = self.0.execute(
            &format!(
                "INSERT OR IGNORE INTO registered ({}, {TOLD}) VALUES ({})",
                SLOTS.join(", "),
                marks(values.len())
            ),
            params_from_iter(values),
        )?;
        if new > 0 {
            return Ok((self.0.last_insert_rowid(), true));
        }
        let known = self.registered_as(teams)?;
        Ok((known.ok_or(rusqlite::Error::QueryReturnedNoRows)?, false))
    }

    /// The number of the registration of these teams (as `both` gives them).
    fn registered_as(&self, teams: [i64; 12]) -> rusqlite::Result<Option<i64>> {
        let is: Vec<String> = (SLOTS.iter().enumerate())
            .map(|(at, slot)| format!("{slot} = ?{}", at + 1))
            .collect();
        let known = format!("SELECT id FROM registered WHERE {}", is.join(" AND "));
        self.0
            .query_row(&known, params_from_iter(teams), |row| row.get(0))
            .optional()
    }

    /// The formations registered, the one registered last first.
    pub fn registered(&self) -> rusqlite::Result<Vec<Registered>> {
        let mut registered = self.0.prepare(&format!(
            "SELECT id, added_at, {}, {TOLD} FROM registered ORDER BY id DESC",
            SLOTS.join(", ")
        ))?;
        registered.query_map([], registration)?.collect()
    }

    /// The registration of a number.
    pub fn registration(&self, id: i64) -> rusqlite::Result<Option<Registered>> {
        let one = format!(
            "SELECT id, added_at, {}, {TOLD} FROM registered WHERE id = ?1",
            SLOTS.join(", ")
        );
        self.0.query_row(&one, [id], registration).optional()
    }

    /// Changes a registration's teams and what it was told with; its number and when it was
    /// registered stay.
    pub fn amend(
        &self,
        id: i64,
        attack: [i64; 6],
        defense: [i64; 6],
        source: &Source,
    ) -> rusqlite::Result<Amended> {
        let teams = both(attack, defense);
        if self.registration(id)?.is_none() {
            return Ok(Amended::Gone);
        }
        if let Some(other) = self.registered_as(teams)?
            && other != id
        {
            return Ok(Amended::Taken(other));
        }
        let set: Vec<String> = (SLOTS.iter().enumerate())
            .map(|(at, slot)| format!("{slot} = ?{}", at + 1))
            .collect();
        let mut values: Vec<Value> = teams.map(Value::from).into();
        values.extend(told_with(source));
        values.push(id.into());
        self.0.execute(
            &format!(
                "UPDATE registered SET {}, reported_battles = ?13, reported_wins = ?14, url = ?15
                 WHERE id = ?16",
                set.join(", ")
            ),
            params_from_iter(values),
        )?;
        Ok(Amended::Done)
    }

    /// Takes the registration of a number away: what it was, to put back (`restore`).
    pub fn forget(&self, id: i64) -> rusqlite::Result<Option<Registered>> {
        let Some(was) = self.registration(id)? else {
            return Ok(None);
        };
        self.0
            .execute("DELETE FROM registered WHERE id = ?1", [id])?;
        Ok(Some(was))
    }

    /// Puts a registration taken away back as it was, under its number; `false` where its
    /// teams were registered anew since.
    pub fn restore(&self, registered: &Registered) -> rusqlite::Result<bool> {
        let mut values: Vec<Value> = vec![registered.id.into(), registered.added_at.clone().into()];
        values.extend(both(registered.attack, registered.defense).map(Value::from));
        values.extend(told_with(&registered.source));
        let back = self.0.execute(
            &format!(
                "INSERT OR IGNORE INTO registered (id, added_at, {}, {TOLD}) VALUES ({})",
                SLOTS.join(", "),
                marks(values.len())
            ),
            params_from_iter(values),
        )?;
        Ok(back > 0)
    }

    /// Takes a registered attack against a defense away again: what it was, if it was.
    pub fn unregister(
        &self,
        attack: [i64; 6],
        defense: [i64; 6],
    ) -> rusqlite::Result<Option<Registered>> {
        match self.registered_as(both(attack, defense))? {
            Some(id) => self.forget(id),
            None => Ok(None),
        }
    }

    /// The students the user keeps out of their attacks (編成NG), by id, ascending.
    pub fn barred(&self) -> rusqlite::Result<Vec<i64>> {
        let mut barred = self
            .0
            .prepare("SELECT student FROM barred ORDER BY student")?;
        barred.query_map([], |row| row.get(0))?.collect()
    }

    /// Bars `student` from the user's attacks, or lets the student back in. The student's
    /// tier is another thing, kept apart (`rank`): this changes nothing of it.
    pub fn bar(&self, student: i64, barred: bool) -> rusqlite::Result<()> {
        let change = if barred {
            "INSERT OR IGNORE INTO barred (student) VALUES (?1)"
        } else {
            "DELETE FROM barred WHERE student = ?1"
        };
        self.0.execute(change, [student]).map(drop)
    }

    /// The battles kept, the latest first.
    pub fn battles(&self) -> rusqlite::Result<Vec<Kept>> {
        let slots: String = SLOTS.iter().map(|slot| format!(", b.{slot}")).collect();
        let mut battles = self.0.prepare(&format!(
            "SELECT b.id, b.seen_at, b.attacker, a.name, a.plate, b.defender, d.name, d.plate,
                    b.attacker_won{slots},
                    datetime((l.earliest + l.latest) / 2, 'unixepoch', 'localtime'),
                    l.latest - l.earliest
             FROM battles b
             LEFT JOIN players a ON a.id = b.attacker
             LEFT JOIN players d ON d.id = b.defender
             LEFT JOIN list_rows l ON l.battle = b.id
             ORDER BY b.id DESC"
        ))?;
        let player = |row: &rusqlite::Row, at: usize| -> rusqlite::Result<Option<Player>> {
            let id: Option<i64> = row.get(at)?;
            id.map(|id| {
                Ok(Player {
                    id,
                    name: row.get(at + 1)?,
                    plate: row.get(at + 2)?,
                })
            })
            .transpose()
        };
        let team = |row: &rusqlite::Row, from: usize| -> rusqlite::Result<[i64; 6]> {
            let mut team = [0; 6];
            for (slot, student) in team.iter_mut().enumerate() {
                *student = row.get(from + slot)?;
            }
            Ok(team)
        };
        battles
            .query_map([], |row| {
                Ok(Kept {
                    id: row.get(0)?,
                    seen_at: row.get(1)?,
                    attacker: player(row, 2)?,
                    defender: player(row, 5)?,
                    attacker_won: row.get(8)?,
                    attack: team(row, 9)?,
                    defense: team(row, 15)?,
                    fought: match (row.get(21)?, row.get(22)?) {
                        (Some(about), Some(within)) => Some(Fought { about, within }),
                        _ => None,
                    },
                })
            })?
            .collect()
    }

    /// The battles where the user was on the defending side, latest first, ready for
    /// defense research aggregation.
    ///
    /// Uses `user_attacked = 0` (recorded since 0.1.11); for older rows where
    /// `user_attacked` is `NULL`, falls back to `list_rows.attacked = 0` or `defender = me`.
    pub fn defense_battles(&self) -> rusqlite::Result<Vec<DefenseBattle>> {
        let me = self.me()?;
        let slots: String = SLOTS.iter().map(|slot| format!(", b.{slot}")).collect();
        let mut query = self.0.prepare(&format!(
            "SELECT b.id, b.seen_at, b.attacker, a.name, a.plate, b.attacker_won{slots},
                    COALESCE((l.earliest + l.latest) / 2,
                             CAST(strftime('%s', b.seen_at, 'utc') AS INTEGER),
                             0) AS at,
                    COALESCE(date(COALESCE((l.earliest + l.latest) / 2,
                                           CAST(strftime('%s', b.seen_at, 'utc') AS INTEGER)),
                                  'unixepoch', 'localtime'),
                             substr(b.seen_at, 1, 10)) AS local_day,
                    datetime((l.earliest + l.latest) / 2, 'unixepoch', 'localtime'),
                    l.latest - l.earliest
             FROM battles b
             LEFT JOIN players a ON a.id = b.attacker
             LEFT JOIN list_rows l ON l.battle = b.id
             WHERE b.user_attacked = 0
                OR (b.user_attacked IS NULL AND l.attacked = 0)
                OR (
                    b.user_attacked IS NULL
                    AND l.attacked IS NULL
                    AND (
                        b.defender IN (
                            SELECT CASE WHEN user_attacked THEN attacker ELSE defender END
                            FROM battles
                            WHERE user_attacked IS NOT NULL
                              AND CASE WHEN user_attacked THEN attacker ELSE defender END IS NOT NULL
                        )
                        OR (
                            NOT EXISTS (SELECT 1 FROM battles WHERE user_attacked IS NOT NULL)
                            AND b.defender = ?1
                        )
                    )
                )
             ORDER BY b.id DESC"
        ))?;
        let player = |row: &rusqlite::Row, at: usize| -> rusqlite::Result<Option<Player>> {
            let id: Option<i64> = row.get(at)?;
            id.map(|id| {
                Ok(Player {
                    id,
                    name: row.get(at + 1)?,
                    plate: row.get(at + 2)?,
                })
            })
            .transpose()
        };
        let team = |row: &rusqlite::Row, from: usize| -> rusqlite::Result<[i64; 6]> {
            let mut team = [0; 6];
            for (slot, student) in team.iter_mut().enumerate() {
                *student = row.get(from + slot)?;
            }
            Ok(team)
        };
        query
            .query_map([me], |row| {
                Ok(DefenseBattle {
                    id: row.get(0)?,
                    seen_at: row.get(1)?,
                    attacker: player(row, 2)?,
                    attacker_won: row.get(5)?,
                    attack: team(row, 6)?,
                    defense: team(row, 12)?,
                    at: row.get(18)?,
                    local_day: row.get(19)?,
                    fought: match (row.get(20)?, row.get(21)?) {
                        (Some(about), Some(within)) => Some(Fought { about, within }),
                        _ => None,
                    },
                })
            })?
            .collect()
    }

    /// Tells the rows a frame read of the game's list, a row for a row (`carried`: the
    /// numbers of those told a frame ago, see `listing::align`; `twice`: whether the frame
    /// before read the row the same): `since` is when the list came up (seconds since 1970,
    /// `None` if Rio did not see it come), `clock` the time now. A row not kept yet is kept
    /// once it read twice, in a list whose rows' times count: in one that was up before Rio
    /// looked, only the latest time a row allows is known. A name not met makes a player
    /// only where its row is kept, and a row never kept stays untold.
    pub fn see(
        &self,
        rows: &[Option<Row>],
        carried: &[Option<i64>],
        twice: &[bool],
        since: Option<i64>,
        clock: i64,
    ) -> rusqlite::Result<Sights> {
        Ok(self.see_with_links(rows, carried, twice, since, clock)?.0)
    }

    pub(crate) fn see_with_links(
        &self,
        rows: &[Option<Row>],
        carried: &[Option<i64>],
        twice: &[bool],
        since: Option<i64>,
        clock: i64,
    ) -> rusqlite::Result<(Sights, bool)> {
        let new: Vec<bool> = twice
            .iter()
            .map(|twice| *twice && since.is_some())
            .collect();
        let mut seen = Vec::with_capacity(rows.len());
        let mut pending: Vec<Option<&Plate>> = Vec::with_capacity(rows.len());
        // Synthetic negative IDs represent unregistered opponents during `listing::align`
        // without eagerly inserting rows into `players`: real SQLite IDs are always positive,
        // and only rows saved as `Match::New` materialize a `players` row.
        let mut next_temp_id: i64 = -1;
        for row in rows {
            match row {
                None => {
                    seen.push(None);
                    pending.push(None);
                }
                Some(row) => {
                    let (opponent, plate) = match &row.opponent {
                        None => (None, None),
                        Some(plate) => match self.known(plate)? {
                            Some(id) => (Some(id), None),
                            None => {
                                let id = next_temp_id;
                                next_temp_id -= 1;
                                (Some(id), Some(plate))
                            }
                        },
                    };
                    seen.push(Some(Sighting {
                        fight: Fight {
                            attacked: row.attacked,
                            won: row.won,
                            opponent,
                        },
                        range: row.ago.range(since.unwrap_or(0), clock),
                    }));
                    pending.push(plate);
                }
            }
        }
        self.tell_rows(&seen, carried, &new, &pending)
    }

    /// Tells the rows in sight of the game's list, from the top (`None` for a row that
    /// did not read): for each the row kept that it is, its time narrowed by what it tells
    /// now. A row not kept yet is kept if `new` says so for it; where any row may be kept
    /// (the list came up under Rio's eyes, so its rows' times count), the rows surely told
    /// are kept side by side as they stand, and unlinked `battles` that uniquely match are
    /// linked automatically.
    pub fn tell(
        &self,
        seen: &[Option<Sighting>],
        carried: &[Option<i64>],
        new: &[bool],
    ) -> rusqlite::Result<Sights> {
        let none = vec![None; seen.len()];
        Ok(self.tell_rows(seen, carried, new, &none)?.0)
    }

    fn tell_rows(
        &self,
        seen: &[Option<Sighting>],
        carried: &[Option<i64>],
        new: &[bool],
        pending: &[Option<&Plate>],
    ) -> rusqlite::Result<(Sights, bool)> {
        let timed = new.contains(&true);
        // A row kept that ends two days before the oldest time in sight is no row in sight,
        // nor beside one.
        let oldest = seen.iter().flatten().map(|row| row.range.0).min();
        let from = oldest.unwrap_or(0).saturating_sub(2 * 86400);
        let kept = self.listed(from)?;
        let unlinked = self.unlinked_battles(from)?;
        let matches = listing::align_with_battles(&kept, seen, carried, &unlinked);
        let told = |known: &Listed, sure| Sight {
            row: Some(Told {
                id: known.id,
                sure,
                fight: known.fight,
                battle: known.battle,
            }),
            read: Some(known.battle.is_some()),
        };
        let mut rows = Vec::with_capacity(seen.len());
        let mut inserted_new = Vec::with_capacity(seen.len());
        let mut effective_ranges: Vec<Option<(i64, i64)>> = Vec::with_capacity(seen.len());
        let mut touched = Vec::new();
        let mut battles_changed = false;
        for (((row, found), new), plate) in seen.iter().zip(matches).zip(new).zip(pending) {
            let mut is_new = false;
            let (sight, eff_range) = match (row, found) {
                (Some(row), Match::Kept(known)) => {
                    let known = &kept[known];
                    let range = listing::narrowed(known.range, row.range);
                    if range != known.range {
                        self.write_range(known.id, range)?;
                        touched.push(known.id);
                        battles_changed |= known.battle.is_some();
                    }
                    (told(known, true), Some(range))
                }
                (Some(row), Match::Likely(known)) => {
                    let known = &kept[known];
                    (
                        told(known, false),
                        Some(listing::narrowed(known.range, row.range)),
                    )
                }
                (None, Match::Likely(known)) => {
                    let known = &kept[known];
                    (told(known, false), Some(known.range))
                }
                (Some(row), Match::New) if *new => {
                    is_new = true;
                    let mut row = *row;
                    if let Some(plate) = plate {
                        row.fight.opponent = self.opponent(Some(plate))?;
                    }
                    (
                        Sight {
                            row: Some(Told {
                                id: self.list(&row)?,
                                sure: true,
                                fight: row.fight,
                                battle: None,
                            }),
                            read: Some(false),
                        },
                        Some(row.range),
                    )
                }
                (row, Match::Unsure(read)) => (Sight { row: None, read }, row.map(|s| s.range)),
                (row, _) => (Sight::default(), row.map(|s| s.range)),
            };
            rows.push(sight);
            inserted_new.push(is_new);
            effective_ranges.push(eff_range);
        }
        let sure = |sight: &Sight| sight.row.filter(|row| row.sure && timed);
        for (idx, pair) in rows.windows(2).enumerate() {
            if let (Some(upper), Some(lower)) = (sure(&pair[0]), sure(&pair[1])) {
                let (upper_new, lower_new) = (inserted_new[idx], inserted_new[idx + 1]);
                // Never let a brand-new `Match::New` row sever an existing confirmed
                // battle-linked edge of an already-kept row.
                let severs_read_child = !upper_new
                    && lower_new
                    && self
                        .list_row_below(upper.id)?
                        .is_some_and(|child| child.id != lower.id && child.battle.is_some());
                let severs_read_parent = upper_new
                    && !lower_new
                    && self
                        .list_row(lower.id)?
                        .and_then(|r| r.above)
                        .filter(|&p| p != upper.id)
                        .map(|p| self.list_row(p))
                        .transpose()?
                        .flatten()
                        .is_some_and(|parent| parent.battle.is_some());
                if !severs_read_child && !severs_read_parent && self.join_raw(upper.id, lower.id)? {
                    touched.push(lower.id);
                }
            }
        }
        if !touched.is_empty() {
            battles_changed |= self.tighten_chains(&touched)?;
        }
        let has_unlinked_sure = rows
            .iter()
            .any(|s| s.row.is_some_and(|r| r.sure && r.battle.is_none()));
        if timed && !unlinked.is_empty() && has_unlinked_sure {
            let updated_kept = self.listed(from)?;
            let updated_ranges: HashMap<i64, (i64, i64)> =
                updated_kept.iter().map(|row| (row.id, row.range)).collect();
            let visible: Vec<VisibleRow> = rows
                .iter()
                .enumerate()
                .map(|(idx, sight)| VisibleRow {
                    id: sight.row.map(|r| r.id),
                    sure: sight.row.is_some_and(|r| r.sure),
                    fight: sight
                        .row
                        .map(|r| r.fight)
                        .or_else(|| seen[idx].map(|s| s.fight)),
                    range: sight
                        .row
                        .and_then(|r| updated_ranges.get(&r.id).copied())
                        .or(effective_ranges[idx]),
                    battle: sight.row.and_then(|r| r.battle),
                })
                .collect();
            for (idx, battle_id) in
                listing::match_unlinked_battles(&visible, &updated_kept, &unlinked)
            {
                if let Some(row) = rows[idx].row.as_mut() {
                    self.link(row.id, battle_id)?;
                    row.battle = Some(battle_id);
                    rows[idx].read = Some(true);
                    battles_changed = true;
                }
            }
        }
        let beside = |sight: Option<&Sight>, above| match sight.and_then(sure) {
            Some(row) => self.beside(row.id, above),
            None => Ok(None),
        };
        Ok((
            Sights {
                above: beside(rows.first(), true)?,
                below: beside(rows.last(), false)?,
                rows,
            },
            battles_changed,
        ))
    }

    /// Names a player; `false` when there is no such player.
    pub fn name(&self, player: i64, name: &str) -> rusqlite::Result<bool> {
        let named = self.0.execute(
            "UPDATE players SET name = ?2 WHERE id = ?1",
            rusqlite::params![player, name],
        )?;
        Ok(named == 1)
    }

    /// Returns the stored profile icon PNG for `player_id`, if any.
    pub fn player_icon(&self, player_id: i64) -> rusqlite::Result<Option<Vec<u8>>> {
        let icon: Option<Option<Vec<u8>>> = self
            .0
            .query_row(
                "SELECT icon FROM players WHERE id = ?1",
                [player_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(icon.flatten())
    }

    /// Starts a new ranking observation session at `observed_at_epoch` and returns its id.
    pub fn start_ranking_session(&self, observed_at_epoch: i64) -> rusqlite::Result<i64> {
        self.0.execute(
            "INSERT INTO ranking_sessions (observed_at_epoch) VALUES (?1)",
            [observed_at_epoch],
        )?;
        Ok(self.0.last_insert_rowid())
    }

    /// Records or updates one confirmed ranking row within `session_id`.
    /// For named players (`row.plate.is_some()`), saves/updates `players.icon` when a profile
    /// icon is provided and differs from the stored one. Anonymous rows (`row.plate.is_none()`)
    /// store `player = NULL` and never write to `players.icon`.
    pub fn record_ranking_row(
        &self,
        session_id: i64,
        row: &RankingRow,
        observed_at_epoch: i64,
    ) -> rusqlite::Result<()> {
        let player_id = match &row.plate {
            Some(plate) => {
                let id = self.opponent(Some(plate))?;
                if let (Some(pid), Some(icon_png)) = (id, row.profile_icon.as_deref()) {
                    let existing = self.player_icon(pid)?;
                    let should_update = existing
                        .as_deref()
                        .is_none_or(|prev| !profile_icons_similar(prev, icon_png));
                    if should_update {
                        self.0.execute(
                            "UPDATE players SET icon = ?1 WHERE id = ?2",
                            rusqlite::params![icon_png, pid],
                        )?;
                    }
                }
                id
            }
            None => None,
        };

        let (sp1_id, sp1_star, sp1_weapon) = match row.sp1 {
            Some(u) => (
                Some(u.student),
                u.star.map(i64::from),
                u.weapon.map(i64::from),
            ),
            None => (None, None, None),
        };
        let (sp2_id, sp2_star, sp2_weapon) = match row.sp2 {
            Some(u) => (
                Some(u.student),
                u.star.map(i64::from),
                u.weapon.map(i64::from),
            ),
            None => (None, None, None),
        };

        self.0.execute(
            "INSERT INTO ranking_entries (
                session_id, rank, player,
                d1, d1_star, d1_weapon,
                sp1, sp1_star, sp1_weapon,
                sp2, sp2_star, sp2_weapon,
                observed_at_epoch
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(session_id, rank) DO UPDATE SET
                player = excluded.player,
                d1 = excluded.d1,
                d1_star = CASE WHEN ranking_entries.d1 = excluded.d1
                    THEN COALESCE(excluded.d1_star, ranking_entries.d1_star)
                    ELSE excluded.d1_star END,
                d1_weapon = CASE WHEN ranking_entries.d1 = excluded.d1
                    THEN COALESCE(excluded.d1_weapon, ranking_entries.d1_weapon)
                    ELSE excluded.d1_weapon END,
                sp1 = COALESCE(excluded.sp1, ranking_entries.sp1),
                sp1_star = CASE WHEN ranking_entries.sp1 IS excluded.sp1
                    THEN COALESCE(excluded.sp1_star, ranking_entries.sp1_star)
                    ELSE excluded.sp1_star END,
                sp1_weapon = CASE WHEN ranking_entries.sp1 IS excluded.sp1
                    THEN COALESCE(excluded.sp1_weapon, ranking_entries.sp1_weapon)
                    ELSE excluded.sp1_weapon END,
                sp2 = COALESCE(excluded.sp2, ranking_entries.sp2),
                sp2_star = CASE WHEN ranking_entries.sp2 IS excluded.sp2
                    THEN COALESCE(excluded.sp2_star, ranking_entries.sp2_star)
                    ELSE excluded.sp2_star END,
                sp2_weapon = CASE WHEN ranking_entries.sp2 IS excluded.sp2
                    THEN COALESCE(excluded.sp2_weapon, ranking_entries.sp2_weapon)
                    ELSE excluded.sp2_weapon END,
                observed_at_epoch = MAX(ranking_entries.observed_at_epoch, excluded.observed_at_epoch)",
            rusqlite::params![
                session_id,
                i64::from(row.rank),
                player_id,
                row.d1.student,
                row.d1.star.map(i64::from),
                row.d1.weapon.map(i64::from),
                sp1_id,
                sp1_star,
                sp1_weapon,
                sp2_id,
                sp2_star,
                sp2_weapon,
                observed_at_epoch,
            ],
        )?;
        Ok(())
    }

    /// Returns the latest non-empty ranking session's top-100 roster ordered by rank ascending,
    /// annotated with rank changes (`previous_rank`, `rank_delta`, `is_new`) relative to the
    /// immediately preceding non-empty session.
    pub fn latest_ranking(&self) -> rusqlite::Result<RankingSnapshot> {
        let mut sessions = self.0.prepare(
            "SELECT s.id, s.observed_at, s.observed_at_epoch
             FROM ranking_sessions s
             WHERE EXISTS (SELECT 1 FROM ranking_entries e WHERE e.session_id = s.id)
             ORDER BY s.id DESC
             LIMIT 2",
        )?;
        let recent: Vec<(i64, String, i64)> = sessions
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let Some((latest_id, observed_at, observed_at_epoch)) = recent.first().cloned() else {
            return Ok(RankingSnapshot::default());
        };
        let prev_session_id = recent.get(1).map(|(id, _, _)| *id);

        let mut prev_ranks = std::collections::HashMap::<i64, u32>::new();
        if let Some(prev_id) = prev_session_id {
            let mut stmt = self.0.prepare(
                "SELECT player, rank FROM ranking_entries
                 WHERE session_id = ?1 AND player IS NOT NULL",
            )?;
            let mapped = stmt.query_map([prev_id], |row| {
                let pid: i64 = row.get(0)?;
                let rank: u32 = row.get(1)?;
                Ok((pid, rank))
            })?;
            for pair in mapped {
                let (pid, rank) = pair?;
                prev_ranks.insert(pid, rank);
            }
        }

        let mut query = self.0.prepare(
            "SELECT e.rank, e.observed_at_epoch,
                    p.id, p.name, p.plate, p.icon,
                    e.d1, e.d1_star, e.d1_weapon,
                    e.sp1, e.sp1_star, e.sp1_weapon,
                    e.sp2, e.sp2_star, e.sp2_weapon
             FROM ranking_entries e
             LEFT JOIN players p ON p.id = e.player
             WHERE e.session_id = ?1
             ORDER BY e.rank ASC",
        )?;
        let entries = query
            .query_map([latest_id], |row| {
                let rank: u32 = row.get(0)?;
                let entry_epoch: i64 = row.get(1)?;
                let player_id: Option<i64> = row.get(2)?;
                let player = match player_id {
                    Some(id) => Some(RankingPlayer {
                        id,
                        name: row.get(3)?,
                        plate: row.get(4)?,
                        icon: row.get(5)?,
                    }),
                    None => None,
                };
                let (previous_rank, rank_delta, is_new) = match (prev_session_id, player_id) {
                    (Some(_), Some(pid)) => match prev_ranks.get(&pid).copied() {
                        Some(prev) => (Some(prev), Some(prev as i32 - rank as i32), false),
                        None => (None, None, true),
                    },
                    _ => (None, None, false),
                };
                let to_u8 = |v: Option<i64>| v.and_then(|n| u8::try_from(n).ok());
                let d1 = ExposedUnit {
                    student: row.get(6)?,
                    star: to_u8(row.get(7)?),
                    weapon: to_u8(row.get(8)?),
                };
                let sp1 = row.get::<_, Option<i64>>(9)?.map(|student| ExposedUnit {
                    student,
                    star: to_u8(row.get(10).unwrap_or(None)),
                    weapon: to_u8(row.get(11).unwrap_or(None)),
                });
                let sp2 = row.get::<_, Option<i64>>(12)?.map(|student| ExposedUnit {
                    student,
                    star: to_u8(row.get(13).unwrap_or(None)),
                    weapon: to_u8(row.get(14).unwrap_or(None)),
                });
                Ok(RankingEntry {
                    session_id: latest_id,
                    observed_at: observed_at.clone(),
                    observed_at_epoch: entry_epoch,
                    rank,
                    previous_rank,
                    rank_delta,
                    is_new,
                    player,
                    d1,
                    sp1,
                    sp2,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        Ok(RankingSnapshot {
            session_id: Some(latest_id),
            observed_at: Some(observed_at),
            observed_at_epoch: Some(observed_at_epoch),
            entries,
        })
    }

    /// Returns recent ranking observations for a named player, newest first (up to `limit`).
    pub fn player_rank_history(
        &self,
        player_id: i64,
        limit: usize,
    ) -> rusqlite::Result<Vec<RankHistoryPoint>> {
        let mut query = self.0.prepare(
            "SELECT e.session_id, s.observed_at, e.observed_at_epoch, e.rank,
                    e.d1, e.d1_star, e.d1_weapon,
                    e.sp1, e.sp1_star, e.sp1_weapon,
                    e.sp2, e.sp2_star, e.sp2_weapon
             FROM ranking_entries e
             JOIN ranking_sessions s ON s.id = e.session_id
             WHERE e.player = ?1
             ORDER BY e.session_id DESC
             LIMIT ?2",
        )?;
        let to_u8 = |v: Option<i64>| v.and_then(|n| u8::try_from(n).ok());
        query
            .query_map(rusqlite::params![player_id, limit as i64], |row| {
                let d1 = ExposedUnit {
                    student: row.get(4)?,
                    star: to_u8(row.get(5)?),
                    weapon: to_u8(row.get(6)?),
                };
                let sp1 = row.get::<_, Option<i64>>(7)?.map(|student| ExposedUnit {
                    student,
                    star: to_u8(row.get(8).unwrap_or(None)),
                    weapon: to_u8(row.get(9).unwrap_or(None)),
                });
                let sp2 = row.get::<_, Option<i64>>(10)?.map(|student| ExposedUnit {
                    student,
                    star: to_u8(row.get(11).unwrap_or(None)),
                    weapon: to_u8(row.get(12).unwrap_or(None)),
                });
                Ok(RankHistoryPoint {
                    session_id: row.get(0)?,
                    observed_at: row.get(1)?,
                    observed_at_epoch: row.get(2)?,
                    rank: row.get(3)?,
                    d1,
                    sp1,
                    sp2,
                })
            })?
            .collect()
    }
}

/// What tells a battle from another: the damage of the twelve students in the order of
/// their columns, "60812-156315-...".
fn fingerprint(battle: &Battle) -> String {
    let fighters = battle.attacker.team.iter().chain(&battle.defender.team);
    let damage: Vec<String> = fighters.map(|fighter| fighter.damage.to_string()).collect();
    damage.join("-")
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use image::{GrayImage, Luma};

    use super::{
        Amended, Ground, Likely, Moment, Player, Registered, Store, Tried, Who, ranked, ranked_with,
    };
    use crate::{
        history::{Battle, Fighter, Party, Plate},
        list::{Ago, Row, Unit},
        listing::{Fight, Sight, Sighting, Sights},
        opponent::Front,
        source::{Reported, Source},
        tier::Tier,
    };

    /// A name of `strokes` upright strokes: two names differ in their strokes.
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

    fn party(strokes: u32, first: i64, damage: u32) -> Party {
        let fighter = |n: i64| Fighter {
            student: first + n,
            damage: damage + n as u32,
        };
        Party {
            plate: Some(plate(strokes)),
            team: [0, 1, 2, 3, 4, 5].map(fighter),
        }
    }

    fn named(player: &Option<Player>) -> &Player {
        player.as_ref().expect("a player with a name drawn")
    }

    fn battle(damage: u32) -> Battle {
        Battle {
            attacker: party(2, 10000, damage),
            defender: party(5, 20000, damage),
            attacker_won: true,
            user_attacked: true,
        }
    }

    fn store() -> Store {
        Store::open(Path::new(":memory:")).unwrap()
    }

    #[test]
    fn a_student_is_in_one_tier_at_a_time() {
        let store = store();
        assert!(store.tiers().unwrap().is_empty(), "nobody at first");
        store.rank(20008, Some(Tier::B)).unwrap();
        store.rank(10062, Some(Tier::S)).unwrap();
        assert_eq!(
            store.tiers().unwrap(),
            [(10062, Tier::S), (20008, Tier::B)],
            "by id"
        );
        // Moved to another tier, she is in that one alone.
        store.rank(20008, Some(Tier::D)).unwrap();
        assert_eq!(store.tiers().unwrap(), [(10062, Tier::S), (20008, Tier::D)]);
        // Taken out; one never in a tier changes nothing.
        store.rank(10062, None).unwrap();
        store.rank(13010, None).unwrap();
        assert_eq!(store.tiers().unwrap(), [(20008, Tier::D)]);
        // A number no tier has (a later version's) is passed over.
        let odd = "INSERT INTO tiers (student, tier) VALUES (1, 9)";
        store.0.execute(odd, []).unwrap();
        assert_eq!(store.tiers().unwrap(), [(20008, Tier::D)]);
    }

    #[test]
    fn a_student_is_barred_once_and_let_back_in() {
        let store = store();
        assert!(store.barred().unwrap().is_empty(), "nobody at first");
        for student in [20008, 10062, 20008] {
            store.bar(student, true).unwrap();
        }
        assert_eq!(
            store.barred().unwrap(),
            [10062, 20008],
            "each once, in order"
        );
        store.bar(20008, false).unwrap();
        store.bar(13010, false).unwrap();
        assert_eq!(
            store.barred().unwrap(),
            [10062],
            "one never barred changes nothing"
        );
    }

    #[test]
    fn a_students_tier_and_her_being_barred_are_kept_apart() {
        let store = store();
        store.rank(10062, Some(Tier::S)).unwrap();
        // Barred, she keeps her tier; put into another tier, she stays barred.
        store.bar(10062, true).unwrap();
        assert_eq!(store.barred().unwrap(), [10062]);
        assert_eq!(store.tiers().unwrap(), [(10062, Tier::S)], "her tier stays");
        store.rank(10062, Some(Tier::B)).unwrap();
        assert_eq!(store.barred().unwrap(), [10062], "still barred");
        assert_eq!(store.tiers().unwrap(), [(10062, Tier::B)]);
        // Each is taken away alone: out of the tiers she stays barred, and another let
        // back in keeps her tier.
        store.rank(20008, Some(Tier::D)).unwrap();
        store.bar(20008, true).unwrap();
        store.rank(10062, None).unwrap();
        store.bar(20008, false).unwrap();
        assert_eq!(store.barred().unwrap(), [10062]);
        assert_eq!(store.tiers().unwrap(), [(20008, Tier::D)]);
        // The records opened again keep a student of a tier and barred as both (0.1.16 and
        // older versions kept her so too).
        store.rank(10062, Some(Tier::A)).unwrap();
        let store = Store::prepared(store.0).unwrap();
        assert_eq!(store.barred().unwrap(), [10062]);
        assert_eq!(store.tiers().unwrap(), [(10062, Tier::A), (20008, Tier::D)]);
    }

    #[test]
    fn those_0_1_17_kept_as_a_row_of_the_tiers_are_barred_as_before() {
        let store = store();
        store.rank(13010, Some(Tier::C)).unwrap();
        store.bar(16010, true).unwrap();
        // As 0.1.17 kept those barred: in `tiers`, under a number of their own. One of them
        // an older version run in between barred too.
        let old = "INSERT INTO tiers (student, tier) VALUES (20008, 5), (10062, 5), (16010, 5)";
        store.0.execute(old, []).unwrap();
        let left = |store: &Store| -> i64 {
            let left = "SELECT COUNT(*) FROM tiers WHERE tier = 5";
            store.0.query_row(left, [], |row| row.get(0)).unwrap()
        };
        // Opened, and opened again: they are barred, each once, the tiers of the others
        // stay, and no such row is left.
        let mut store = Store::prepared(store.0).unwrap();
        for _ in 0..2 {
            assert_eq!(store.barred().unwrap(), [10062, 16010, 20008]);
            assert_eq!(store.tiers().unwrap(), [(13010, Tier::C)]);
            assert_eq!(left(&store), 0);
            store = Store::prepared(store.0).unwrap();
        }
    }

    #[test]
    fn a_battle_seen_again_is_kept_once() {
        let store = store();
        assert!(store.save(&battle(100)).unwrap(), "new");
        assert!(!store.save(&battle(100)).unwrap(), "seen before");
        assert!(
            store.save(&battle(200)).unwrap(),
            "another battle of the same teams"
        );
        assert_eq!(store.battles().unwrap().len(), 2);
    }

    #[test]
    fn a_battle_is_told_by_its_damage_alone() {
        let store = store();
        store.save(&battle(100)).unwrap();
        // The attacker took another name since: the record shows the same damage.
        let renamed = Battle {
            attacker: party(3, 10000, 100),
            ..battle(100)
        };
        assert!(!store.save(&renamed).unwrap(), "the same battle");
        assert_eq!(store.battles().unwrap().len(), 1);
        assert!(
            !store.name(3, "だれか").unwrap(),
            "no player is made for a battle kept before"
        );
    }

    #[test]
    fn an_anonymous_player_is_nobody() {
        let store = store();
        let hidden = |damage| Battle {
            defender: Party {
                plate: None,
                ..party(5, 20000, damage)
            },
            ..battle(damage)
        };
        store.save(&hidden(100)).unwrap();
        store.save(&hidden(200)).unwrap();
        let kept = store.battles().unwrap();
        assert_eq!(kept.len(), 2);
        assert!(kept.iter().all(|battle| battle.defender.is_none()));
        assert!(kept.iter().all(|battle| battle.attacker.is_some()));
        assert!(
            !store.name(2, "だれか").unwrap(),
            "no player is made for the anonymous"
        );
    }

    #[test]
    fn a_player_is_known_by_the_name_drawn() {
        let store = store();
        store.save(&battle(100)).unwrap();
        let defender = named(&store.battles().unwrap()[0].defender).id;
        assert_eq!(store.known(&plate(5)).unwrap(), Some(defender));
        assert_eq!(store.known(&plate(7)).unwrap(), None, "a name not met");
        assert!(!store.name(3, "だれか").unwrap(), "asking makes no player");
    }

    #[test]
    fn the_attacks_against_a_defense_are_ranked_by_their_wins() {
        let store = store();
        // One attack wins once and loses once; another wins its only battle.
        store.save(&battle(100)).unwrap();
        let lost = Battle {
            attacker_won: false,
            ..battle(200)
        };
        store.save(&lost).unwrap();
        let mut sure = battle(300);
        sure.attacker.team[0].student = 19000;
        store.save(&sure).unwrap();
        // Against another defense.
        let mut apart = battle(400);
        apart.defender.team[1].student = 29001;
        store.save(&apart).unwrap();

        let tried = store
            .attacks([20000, 20001, 20002, 20003, 20005, 20004])
            .unwrap();
        let ranked: Vec<_> = tried
            .iter()
            .map(|tried| (tried.attack[0], tried.wins, tried.battles))
            .collect();
        assert_eq!(ranked, [(19000, 1, 1), (10000, 1, 2)]);
        assert_eq!(tried[1].attack, [10000, 10001, 10002, 10003, 10004, 10005]);
    }

    /// The front of the defenses these tests keep.
    const FRONT: Front = Front {
        first: 20000,
        specials: [20004, 20005],
    };

    /// A battle the user (the name of two strokes) won attacking the player of a name of
    /// `defender` strokes, whose second striker is `second`.
    fn against(damage: u32, defender: u32, second: i64) -> Battle {
        let mut battle = battle(damage);
        battle.defender.plate = Some(plate(defender));
        battle.defender.team[1].student = second;
        battle
    }

    /// A battle the user (the name of two strokes) defended in, with `second` as the second
    /// striker, attacked by the player of a name of six strokes.
    fn attacked(damage: u32, second: i64) -> Battle {
        let mut own = against(damage, 2, second);
        own.attacker.plate = Some(plate(6));
        own.user_attacked = false;
        own
    }

    #[test]
    fn the_user_is_the_player_on_the_records_own_side() {
        let store = store();
        assert_eq!(store.me().unwrap(), None, "no record yet");
        store.save(&against(100, 5, 20001)).unwrap();
        let me = store.known(&plate(2)).unwrap();
        assert_eq!(
            store.me().unwrap(),
            me,
            "the attacker of a record the user attacked in"
        );
        // Attacked by the same player: the user is the defender there.
        let mut attacked = against(200, 2, 20001);
        attacked.attacker.plate = Some(plate(5));
        attacked.user_attacked = false;
        store.save(&attacked).unwrap();
        assert_eq!(store.me().unwrap(), me);
        // Records kept before the side was: the player in the most of them.
        store.save(&against(300, 3, 20001)).unwrap();
        store
            .0
            .execute_batch("UPDATE battles SET user_attacked = NULL")
            .unwrap();
        assert_eq!(store.me().unwrap(), me);
    }

    /// The time the battles of these tests are told from, and a day in seconds.
    const NOW: i64 = 1_800_000_000;
    const DAY: i64 = 24 * 3600;

    /// Keeps `battle` as one Rio saw `days` days before `NOW`.
    fn days_ago(store: &Store, days: i64, battle: &Battle) -> i64 {
        seen_ago(store, days * DAY, battle)
    }

    /// Keeps `battle` as one Rio saw `seconds` seconds before `NOW`.
    fn seen_ago(store: &Store, seconds: i64, battle: &Battle) -> i64 {
        let id = store.keep(battle).unwrap().id;
        let seen =
            "UPDATE battles SET seen_at = datetime(?2, 'unixepoch', 'localtime') WHERE id = ?1";
        store.0.execute(seen, (id, NOW - seconds)).unwrap();
        id
    }

    /// Keeps a battle the user fought `minutes` minutes before `NOW` attacking a player the
    /// game hides the name of, whose second striker is `second`.
    fn hidden_ago(store: &Store, minutes: i64, damage: u32, second: i64) -> i64 {
        let mut hidden = against(damage, 5, second);
        hidden.defender.plate = None;
        seen_ago(store, minutes * 60, &hidden)
    }

    /// What a counsel tells of each defense: its second striker, where it stands, and the
    /// other players of the trend and of before.
    fn told(store: &Store, opponent: Who<'_>) -> Vec<(i64, Ground, u32, u32)> {
        let counsel = store.counsel(&FRONT, opponent, NOW).unwrap();
        let told = |likely: &Likely| {
            let others = (likely.others, likely.others_before);
            (likely.rest[0], likely.ground, others.0, others.1)
        };
        counsel.likely.iter().map(told).collect()
    }

    #[test]
    fn the_defenses_likely_are_the_opponents_of_the_month_then_the_trend_of_two_weeks() {
        let store = store();
        // The user's own defense behind the same front, attacked five times yesterday: more
        // records than of any other defense.
        for damage in [10, 20, 30, 40, 50] {
            days_ago(&store, 1, &attacked(damage, 28001));
        }
        // The opponent's own of three days ago and of forty; a defense two other players
        // used within two weeks; one three others used, twenty days ago.
        days_ago(&store, 3, &against(100, 5, 29001));
        days_ago(&store, 40, &against(150, 5, 29002));
        days_ago(&store, 2, &against(200, 3, 20001));
        days_ago(&store, 5, &against(300, 4, 20001));
        for (damage, player) in [(400, 3), (500, 4), (600, 7)] {
            days_ago(&store, 20, &against(damage, player, 29005));
        }
        assert_eq!(
            told(&store, Who::Named(&plate(5))),
            [
                (29001, Ground::Theirs, 0, 0),
                (20001, Ground::Trend, 2, 0),
                (28001, Ground::Trend, 0, 0),
                (29005, Ground::Before, 0, 3),
                (29002, Ground::Before, 0, 0),
            ],
            "what is used now comes before what more players used once; the user's own is \
             one player's, however often it was attacked"
        );
        let counsel = store.counsel(&FRONT, Who::Named(&plate(5)), NOW).unwrap();
        let day = |ago: i64| -> Option<String> {
            let day = "SELECT date(?1, 'unixepoch', 'localtime')";
            store
                .0
                .query_row(day, [NOW - ago * DAY], |row| row.get(0))
                .unwrap()
        };
        assert_eq!(counsel.likely[0].their_last, day(3));
        assert_eq!(counsel.likely[4].their_last, day(40));
        assert_eq!(counsel.likely[1].their_last, None);
        assert_eq!(counsel.likely[0].rest, [29001, 20002, 20003]);
        let mine: Vec<bool> = counsel.likely.iter().map(|likely| likely.mine).collect();
        assert_eq!(mine, [false, false, true, false, false]);
        // To a player not met, and to one without a name, the opponent is one of the other
        // players: their defense of three days ago is of the trend, by one player, after
        // the user's of yesterday.
        for opponent in [Who::Named(&plate(1)), Who::Untold] {
            let told = told(&store, opponent);
            let first: Vec<i64> = told.iter().map(|told| told.0).collect();
            assert_eq!(first, [20001, 28001, 29001, 29005, 29002]);
            assert_eq!(told[2], (29001, Ground::Trend, 1, 0));
            assert_eq!(told[4], (29002, Ground::Before, 0, 1));
        }
        // Another front: nothing.
        let unseen = Front { first: 1, ..FRONT };
        assert!(
            store
                .counsel(&unseen, Who::Untold, NOW)
                .unwrap()
                .likely
                .is_empty()
        );
    }

    #[test]
    fn the_trend_counts_players_not_their_battles_and_the_anonymous_as_one() {
        let store = store();
        // One player's defense, met four times yesterday; one of two players, ten days ago;
        // one of players the game hides the names of, met three times two days ago.
        for damage in [1, 2, 3, 4] {
            days_ago(&store, 1, &against(damage * 100, 3, 31));
        }
        days_ago(&store, 10, &against(500, 4, 32));
        days_ago(&store, 10, &against(600, 5, 32));
        for damage in [7, 8, 9] {
            let mut hidden = against(damage * 100, 5, 33);
            hidden.defender.plate = None;
            days_ago(&store, 2, &hidden);
        }
        let told: Vec<(i64, u32)> = told(&store, Who::Untold)
            .iter()
            .map(|told| (told.0, told.2))
            .collect();
        assert_eq!(
            told,
            [(32, 2), (31, 1), (33, 1)],
            "more players first, then the one used last: battles count for nothing"
        );
    }

    /// What a counsel tells of each defense as to the user: its second striker, where it
    /// stands, the other players of the trend, and whether the user is of it or of before.
    fn told_of_me(store: &Store) -> Vec<(i64, Ground, u32, bool, bool)> {
        let counsel = store.counsel(&FRONT, Who::Untold, NOW).unwrap();
        let told = |of: &Likely| (of.rest[0], of.ground, of.others, of.mine, of.mine_before);
        counsel.likely.iter().map(told).collect()
    }

    #[test]
    fn the_user_is_one_player_of_the_trend_whatever_the_battles() {
        let store = store();
        // The user's own defense (41), attacked five times three days ago. Other players':
        // one of two players (42), one used five days ago (43), one used yesterday (44).
        for damage in [1, 2, 3, 4, 5] {
            days_ago(&store, 3, &attacked(damage * 10, 41));
        }
        days_ago(&store, 10, &against(100, 3, 42));
        days_ago(&store, 10, &against(200, 4, 42));
        days_ago(&store, 5, &against(300, 3, 43));
        days_ago(&store, 1, &against(400, 4, 44));
        // One another player used six days ago and the user eight: two players.
        days_ago(&store, 6, &against(500, 5, 45));
        days_ago(&store, 8, &attacked(600, 45));
        assert_eq!(
            told_of_me(&store),
            [
                (45, Ground::Trend, 1, true, false),
                (42, Ground::Trend, 2, false, false),
                (44, Ground::Trend, 1, false, false),
                (41, Ground::Trend, 0, true, false),
                (43, Ground::Trend, 1, false, false),
            ],
            "the user is one player more, not one for each battle; the number told of the \
             other players stays theirs"
        );
    }

    #[test]
    fn the_users_defense_of_before_the_trend_is_of_before_as_any_players() {
        let store = store();
        // Twenty days ago the user defended so (51); other players twenty-five (52) and
        // sixteen (53) days ago.
        days_ago(&store, 20, &attacked(100, 51));
        days_ago(&store, 25, &against(200, 3, 52));
        days_ago(&store, 16, &against(300, 4, 53));
        assert_eq!(
            told_of_me(&store),
            [
                (53, Ground::Before, 0, false, false),
                (51, Ground::Before, 0, false, true),
                (52, Ground::Before, 0, false, false),
            ],
            "the one used last first, the user's among the others'"
        );
        // Used again two weeks ago to the second, it is of the trend, and not of before.
        days_ago(&store, 14, &attacked(400, 51));
        assert_eq!(told_of_me(&store)[0], (51, Ground::Trend, 0, true, false));
    }

    #[test]
    fn of_the_registered_the_user_is_one_of_the_players_too() {
        let store = store();
        let defense = |second: i64| [20000, second, 20002, 20003, 20004, 20005];
        for second in [61, 62] {
            let attack = [1, 2, 3, 4, 5, 6];
            store.register(attack, defense(second), &bare()).unwrap();
        }
        // One another player used yesterday; one another player and the user used, both
        // longer ago: two players come before one.
        days_ago(&store, 1, &against(100, 3, 61));
        days_ago(&store, 5, &against(200, 4, 62));
        days_ago(&store, 6, &attacked(300, 62));
        let told: Vec<_> = (told_of_me(&store).iter())
            .map(|told| (told.0, told.1, told.3))
            .collect();
        assert_eq!(
            told,
            [(62, Ground::Trend, true), (61, Ground::Trend, false)]
        );
    }

    #[test]
    fn a_hidden_opponent_is_taken_for_the_hidden_player_fought_within_half_an_hour() {
        let store = store();
        // A named player's defense of yesterday, and one of a player hiding their name the
        // user fought ten minutes ago.
        days_ago(&store, 1, &against(100, 3, 31));
        hidden_ago(&store, 10, 200, 33);
        assert_eq!(
            told(&store, Who::Hidden),
            [(33, Ground::Again, 0, 0), (31, Ground::Trend, 1, 0)],
            "the opponent's own, before the trend: no other player's"
        );
        let counsel = store.counsel(&FRONT, Who::Hidden, NOW).unwrap();
        let time: String = store
            .0
            .query_row(
                "SELECT strftime('%H:%M', ?1, 'unixepoch', 'localtime')",
                [NOW - 600],
                |row| row.get(0),
            )
            .unwrap();
        let again: Vec<_> = (counsel.likely.iter())
            .map(|likely| likely.again.clone())
            .collect();
        let fought = Moment {
            at: NOW - 600,
            time,
        };
        assert_eq!(again, [Some(fought), None], "when it was fought");
        // Told so, it holds until the half hour is over; then it is to be told anew.
        assert!(counsel.holds(NOW) && counsel.holds(NOW + 20 * 60));
        assert!(!counsel.holds(NOW + 20 * 60 + 1));
        // An opponent the game names, and one no name was read of, is not that player: the
        // defense is one of the trend, by a player nobody can tell.
        for opponent in [Who::Named(&plate(1)), Who::Untold] {
            assert_eq!(
                told(&store, opponent),
                [(33, Ground::Trend, 1, 0), (31, Ground::Trend, 1, 0)]
            );
            let counsel = store.counsel(&FRONT, opponent, NOW).unwrap();
            assert!(counsel.likely.iter().all(|likely| likely.again.is_none()));
            assert!(counsel.holds(NOW + 40 * DAY), "nothing of it ages so");
        }
    }

    #[test]
    fn a_hidden_player_fought_longer_ago_or_behind_another_front_is_another_player() {
        let store = store();
        // Thirty-one minutes ago behind the front, and five ago behind another.
        hidden_ago(&store, 31, 100, 33);
        let mut apart = against(200, 5, 34);
        apart.defender.plate = None;
        apart.defender.team[0].student = 21000;
        seen_ago(&store, 300, &apart);
        assert_eq!(told(&store, Who::Hidden), [(33, Ground::Trend, 1, 0)]);
        // Half an hour to the second still tells.
        hidden_ago(&store, 30, 300, 35);
        assert_eq!(
            told(&store, Who::Hidden),
            [(35, Ground::Again, 0, 0), (33, Ground::Trend, 1, 0)]
        );
    }

    #[test]
    fn only_the_defense_a_hidden_player_used_last_is_taken_for_the_opponents() {
        let store = store();
        hidden_ago(&store, 20, 100, 33);
        hidden_ago(&store, 5, 200, 34);
        assert_eq!(
            told(&store, Who::Hidden),
            [(34, Ground::Again, 0, 0), (33, Ground::Trend, 1, 0)],
            "the earlier one stays another player's"
        );
        // Two at one time: the one kept later.
        hidden_ago(&store, 2, 300, 35);
        hidden_ago(&store, 2, 400, 36);
        let first = told(&store, Who::Hidden)[0];
        assert_eq!(first, (36, Ground::Again, 0, 0));
    }

    #[test]
    fn the_battles_taken_for_a_hidden_opponents_are_not_another_players() {
        let store = store();
        // The same defense twice within the half hour: the opponent's own both times.
        hidden_ago(&store, 25, 100, 33);
        hidden_ago(&store, 10, 200, 33);
        assert_eq!(told(&store, Who::Hidden), [(33, Ground::Again, 0, 0)]);
        // A hidden player's of two days ago, and a named player's: other players, as ever.
        hidden_ago(&store, 2 * 24 * 60, 300, 33);
        assert_eq!(told(&store, Who::Hidden), [(33, Ground::Again, 1, 0)]);
        days_ago(&store, 1, &against(400, 3, 33));
        assert_eq!(told(&store, Who::Hidden), [(33, Ground::Again, 2, 0)]);
    }

    #[test]
    fn a_player_who_took_the_word_for_a_name_is_still_known_by_it() {
        let store = store();
        // A record shows such a player with a picture of their own: a player as any other.
        let mut named = against(100, 5, 33);
        named.defender.plate = Some(Plate::word().clone());
        days_ago(&store, 3, &named);
        // Their dialog writes the word as a hidden player's does.
        assert_eq!(told(&store, Who::Hidden), [(33, Ground::Theirs, 0, 0)]);
    }

    #[test]
    fn five_defenses_at_most_are_told() {
        let store = store();
        // Seven defenses, of one player each.
        for (days, second) in [
            (7, 31),
            (6, 32),
            (5, 33),
            (4, 34),
            (3, 35),
            (2, 36),
            (1, 37),
        ] {
            days_ago(&store, days, &against(second as u32 * 100, 3, second));
        }
        let first: Vec<i64> = told(&store, Who::Untold)
            .iter()
            .map(|told| told.0)
            .collect();
        assert_eq!(first, [37, 36, 35, 34, 33], "the ones used last");
    }

    #[test]
    fn a_battle_was_when_its_row_of_the_list_tells_not_when_rio_saw_it() {
        let store = store();
        let id = days_ago(&store, 0, &against(100, 3, 31));
        assert_eq!(told(&store, Who::Untold), [(31, Ground::Trend, 1, 0)]);
        // Its row of the game's list tells twenty days ago: no trend of now.
        let then = NOW - 20 * DAY;
        let row = "INSERT INTO list_rows (attacked, won, earliest, latest, battle)
                   VALUES (1, 1, ?1, ?2, ?3)";
        store
            .0
            .execute(row, (then - 3600, then + 3600, id))
            .unwrap();
        assert_eq!(told(&store, Who::Untold), [(31, Ground::Before, 0, 1)]);
    }

    /// What a formation is registered with when nothing was told with it.
    fn bare() -> Source {
        Source::default()
    }

    /// A record it was introduced with, and the page.
    fn told_with(battles: u32, wins: u32, url: &str) -> Source {
        Source {
            reported: Reported::new(battles, wins),
            url: Some(url.to_owned()),
        }
    }

    #[test]
    fn an_attack_told_to_win_is_registered_once_with_its_defense() {
        let store = store();
        let (attack, defense) = (
            [1, 2, 3, 4, 6, 5],
            [20000, 20001, 20002, 20003, 20005, 20004],
        );
        let (id, new) = store.register(attack, defense, &bare()).unwrap();
        assert!(new && id > 0, "new, under a number");
        // Which special stands left tells nothing: the same teams again.
        let again = (
            [1, 2, 3, 4, 5, 6],
            [20000, 20001, 20002, 20003, 20004, 20005],
        );
        assert_eq!(
            store.register(again.0, again.1, &bare()).unwrap(),
            (id, false),
            "the registration it is, not a new one"
        );
        // No battle tells of this defense: it is likely because it was registered, and the
        // attack against it has no battle either.
        let counsel = store.counsel(&FRONT, Who::Untold, NOW).unwrap();
        assert_eq!(counsel.likely.len(), 1);
        let likely = &counsel.likely[0];
        assert_eq!(
            (likely.rest, likely.ground, likely.registered),
            ([20001, 20002, 20003], Ground::Registered, true)
        );
        let told = Tried {
            attack: again.0,
            wins: 0,
            battles: 0,
            registered: true,
            reported: None,
            sheet: None,
        };
        assert_eq!(likely.attacks, [told]);
        // Another front does not see it.
        let other = Front {
            first: 20001,
            ..FRONT
        };
        assert!(
            store
                .counsel(&other, Who::Untold, NOW)
                .unwrap()
                .likely
                .is_empty()
        );
        // Taken away, by either order of the specials: what it was comes back.
        let gone = store.unregister(attack, defense).unwrap();
        assert_eq!(gone.map(|gone| (gone.id, gone.attack)), Some((id, again.0)));
        assert!(
            store
                .counsel(&FRONT, Who::Untold, NOW)
                .unwrap()
                .likely
                .is_empty()
        );
        assert_eq!(store.unregister(attack, defense).unwrap(), None, "gone");
    }

    #[test]
    fn a_registration_keeps_the_record_and_the_page_it_was_told_with() {
        let store = store();
        let defense = [20000, 20001, 20002, 20003, 20005, 20004];
        let post = "https://x.com/someone/status/1";
        let (first, _) = store
            .register([1, 2, 3, 4, 6, 5], defense, &told_with(20, 18, post))
            .unwrap();
        let (second, _) = store
            .register([7, 8, 9, 10, 11, 12], defense, &bare())
            .unwrap();
        let kept = store.registered().unwrap();
        assert_eq!(
            kept.iter().map(|one| one.id).collect::<Vec<_>>(),
            [second, first],
            "the one registered last first"
        );
        assert_eq!(kept[1].attack, [1, 2, 3, 4, 5, 6], "the specials by id");
        assert_eq!(kept[1].defense, [20000, 20001, 20002, 20003, 20004, 20005]);
        assert_eq!(kept[1].source, told_with(20, 18, post));
        assert_eq!(kept[0].source, bare(), "nothing was told with it");
        assert_eq!(kept[1].added_at.len(), 19, "2026-11-21 13:10:00");
        assert_eq!(store.registration(first).unwrap().as_ref(), Some(&kept[1]));
        assert_eq!(store.registration(99).unwrap(), None);
        // Registered again with something else told: it stays as it was registered.
        let again = store.register([1, 2, 3, 4, 5, 6], defense, &bare());
        assert_eq!(again.unwrap(), (first, false));
        assert_eq!(
            store.registration(first).unwrap().unwrap().source,
            told_with(20, 18, post)
        );
        // The record goes with the attack to what is counselled: the one with a record
        // before those that have none, and of those the one registered last first.
        store
            .register([13, 8, 9, 10, 11, 12], defense, &bare())
            .unwrap();
        let counsel = store.counsel(&FRONT, Who::Untold, NOW).unwrap();
        let told: Vec<_> = (counsel.likely[0].attacks.iter())
            .map(|tried| (tried.attack[0], tried.registered, tried.reported))
            .collect();
        assert_eq!(
            told,
            [
                (1, true, Reported::new(20, 18)),
                (13, true, None),
                (7, true, None)
            ]
        );
    }

    #[test]
    fn a_registration_is_changed_by_its_number() {
        let store = store();
        let defense = [20000, 20001, 20002, 20003, 20004, 20005];
        let (one, _) = store
            .register([1, 2, 3, 4, 5, 6], defense, &bare())
            .unwrap();
        let (other, _) = store
            .register([7, 8, 9, 10, 11, 12], defense, &bare())
            .unwrap();
        // Another attack, a record and a page: under the same number, registered when it was.
        let was = store.registration(one).unwrap().unwrap();
        let source = told_with(10, 7, "https://example.com/a");
        let changed = store.amend(one, [1, 2, 3, 30, 6, 5], defense, &source);
        assert_eq!(changed.unwrap(), Amended::Done);
        let now = store.registration(one).unwrap().unwrap();
        assert_eq!(now.attack, [1, 2, 3, 30, 5, 6], "the specials by id");
        assert_eq!((now.source, now.added_at), (source, was.added_at));
        assert_eq!(store.registered().unwrap().len(), 2);
        // What it was told with alone, the teams as they are.
        let changed = store.amend(one, now.attack, defense, &bare());
        assert_eq!(changed.unwrap(), Amended::Done);
        assert_eq!(store.registration(one).unwrap().unwrap().source, bare());
        // Into the teams of another registration: nothing changes.
        let taken = store.amend(one, [7, 8, 9, 10, 12, 11], defense, &bare());
        assert_eq!(
            taken.unwrap(),
            Amended::Taken(other),
            "the specials in either order"
        );
        assert_eq!(store.registration(one).unwrap().unwrap().attack, now.attack);
        // A number no registration has.
        let gone = store.amend(99, [1, 2, 3, 4, 5, 6], defense, &bare());
        assert_eq!(gone.unwrap(), Amended::Gone);
        assert_eq!(store.registered().unwrap().len(), 2);
    }

    #[test]
    fn a_registration_taken_away_is_put_back_as_it_was() {
        let store = store();
        let defense = [20000, 20001, 20002, 20003, 20004, 20005];
        let source = told_with(20, 18, "https://example.com/a");
        let (id, _) = store
            .register([1, 2, 3, 4, 5, 6], defense, &source)
            .unwrap();
        let (kept, _) = store
            .register([7, 8, 9, 10, 11, 12], defense, &bare())
            .unwrap();
        let was = store.registration(id).unwrap().unwrap();
        assert_eq!(
            store.forget(id).unwrap().as_ref(),
            Some(&was),
            "what it was"
        );
        let left: Vec<i64> = (store.registered().unwrap().iter())
            .map(|one| one.id)
            .collect();
        assert_eq!(left, [kept], "the other stays");
        assert_eq!(store.forget(id).unwrap(), None, "gone already");
        // Put back: the same number, time and what it was told with.
        assert!(store.restore(&was).unwrap());
        assert_eq!(store.registration(id).unwrap(), Some(was.clone()));
        // Its teams registered anew meanwhile: the new registration stays, nothing is doubled.
        store.forget(id).unwrap();
        let (anew, _) = store.register(was.attack, was.defense, &bare()).unwrap();
        assert!(!store.restore(&was).unwrap());
        let now: Vec<Registered> = store.registered().unwrap();
        assert_eq!(now.len(), 2);
        assert_eq!(store.registration(anew).unwrap().unwrap().source, bare());
    }

    #[test]
    fn a_database_kept_before_the_record_and_the_page_gains_them() {
        // The registrations of a database as the version 0.1.16 made it.
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        let slots: String = super::SLOTS
            .iter()
            .map(|slot| format!("{slot} INTEGER NOT NULL, "))
            .collect();
        connection
            .execute_batch(&format!(
                "CREATE TABLE registered (
                     id INTEGER PRIMARY KEY,
                     added_at TEXT NOT NULL DEFAULT (datetime('now', 'localtime')),
                     {slots}
                     UNIQUE ({every})
                 );
                 INSERT INTO registered ({every})
                 VALUES (1, 2, 3, 4, 5, 6, 20000, 20001, 20002, 20003, 20004, 20005);",
                every = super::SLOTS.join(", ")
            ))
            .unwrap();
        let store = Store::prepared(connection).unwrap();
        let kept = store.registered().unwrap();
        assert_eq!(kept.len(), 1, "what was registered stays");
        assert_eq!(kept[0].attack, [1, 2, 3, 4, 5, 6]);
        assert_eq!(kept[0].source, bare(), "with nothing told");
        // The record and the page are kept from now on.
        let source = told_with(5, 4, "https://example.com/a");
        let changed = store.amend(kept[0].id, kept[0].attack, kept[0].defense, &source);
        assert_eq!(changed.unwrap(), Amended::Done);
        // Opened again, the columns are there.
        let store = Store::prepared(store.0).unwrap();
        assert_eq!(store.registered().unwrap()[0].source, source);
    }

    /// An attack by its first student, with the user's own wins and battles and those told
    /// of it.
    fn tried(first: i64, own: (u32, u32), told: Option<(u32, u32)>, registered: bool) -> Tried {
        Tried {
            attack: [first, 2, 3, 4, 5, 6],
            wins: own.0,
            battles: own.1,
            registered,
            reported: told.and_then(|(wins, battles)| Reported::new(battles, wins)),
            sheet: None,
        }
    }

    fn firsts(attacks: Vec<Tried>) -> Vec<i64> {
        attacks.iter().map(|tried| tried.attack[0]).collect()
    }

    #[test]
    fn the_attacks_are_ranked_by_the_share_they_are_taken_to_win() {
        // The user's own battles: two of three. Told alone: eighteen of twenty. Both: the
        // user's one win of one and none of ten told, (1 + 0) / (1 + 5); three of four and
        // nine of ten told, (3 + 4.5) / (4 + 5). And one registered with its students alone.
        let attacks = vec![
            tried(1, (2, 3), None, false),
            tried(2, (0, 0), None, true),
            tried(3, (0, 0), Some((18, 20)), true),
            tried(4, (1, 1), Some((0, 10)), true),
            tried(5, (3, 4), Some((9, 10)), true),
        ];
        assert_eq!(
            firsts(ranked(attacks)),
            [3, 5, 1, 4, 2],
            "0.9, 0.83, 0.67, 0.17, then the one whose share nobody knows"
        );
    }

    #[test]
    fn what_is_told_of_an_attack_counts_half_of_what_the_user_fought() {
        // Told to win eighteen of twenty (weighted 9/10), the user lost with it: after three
        // losses (9/13, Wilson LB ~0.424) it still stands over own 7/10 (LB ~0.397); after
        // four losses (9/14, LB ~0.388) it drops under 7/10. Counted whole, 18/24 (LB ~0.551)
        // would keep it first.
        let own = tried(1, (7, 10), None, false);
        let thrice = tried(2, (0, 3), Some((18, 20)), true);
        assert_eq!(firsts(ranked(vec![own.clone(), thrice])), [2, 1]);
        let four_times = tried(2, (0, 4), Some((18, 20)), true);
        assert_eq!(firsts(ranked(vec![four_times, own])), [1, 2]);
    }

    #[test]
    fn of_the_same_share_the_attack_with_more_battles_then_the_one_given_first() {
        // Every one won all: the user's one battle, four battles told (two, counted half),
        // the user's two. More battles first; the same, as given (the newest first).
        let all_won = vec![
            tried(1, (1, 1), None, false),
            tried(2, (0, 0), Some((4, 4)), true),
            tried(3, (2, 2), None, false),
        ];
        assert_eq!(firsts(ranked(all_won)), [2, 3, 1]);
        // Half won: the user's own two battles weigh more than two told.
        let half = vec![
            tried(1, (0, 0), Some((1, 2)), true),
            tried(2, (1, 2), None, false),
        ];
        assert_eq!(firsts(ranked(half)), [2, 1]);
        // Those nobody knows the share of stay as given, after one that lost its battle.
        let unknown = vec![
            tried(1, (0, 0), None, true),
            tried(2, (0, 0), None, true),
            tried(3, (0, 1), None, true),
        ];
        assert_eq!(firsts(ranked(unknown)), [3, 1, 2]);
    }

    #[test]
    fn what_was_registered_is_ranked_with_what_the_battles_tell() {
        let store = store();
        // The trend: two other players' defense (the second striker 31), won against.
        days_ago(&store, 1, &against(100, 3, 31));
        days_ago(&store, 1, &against(200, 4, 31));
        // The opponent's own (32), and another trend (34) of one other player.
        days_ago(&store, 2, &against(300, 5, 32));
        days_ago(&store, 1, &against(350, 3, 34));
        // Against the first trend: an attack that won once, and one that lost its battle.
        let with = |damage: u32, first: i64, won: bool| {
            let mut battle = against(damage, 3, 31);
            battle.attacker.team[0].student = first;
            battle.attacker_won = won;
            days_ago(&store, 1, &battle);
        };
        with(400, 15000, true);
        with(500, 16000, false);
        // Registered: a defense no battle tells (33); against the first trend's defense an
        // attack with no battle and nothing told, the attack that won twice, the one that
        // lost (told to win nine of ten), and one told to win eighteen of twenty.
        let defense = |second: i64| [20000, second, 20002, 20003, 20004, 20005];
        let attack = |first: i64| [first, 10001, 10002, 10003, 10004, 10005];
        let told = |battles, wins| Source {
            reported: Reported::new(battles, wins),
            url: None,
        };
        let register = |attack, defense, source: Source| {
            store.register(attack, defense, &source).unwrap();
        };
        register([1, 2, 3, 4, 5, 6], defense(33), bare());
        register([7, 8, 9, 10, 11, 12], defense(31), bare());
        register(attack(10000), defense(31), bare());
        register(attack(16000), defense(31), told(10, 9));
        register(attack(8), defense(31), told(20, 18));

        let counsel = store.counsel(&FRONT, Who::Named(&plate(5)), NOW).unwrap();
        let grounds: Vec<_> = (counsel.likely.iter())
            .map(|likely| (likely.rest[0], likely.ground, likely.registered))
            .collect();
        assert_eq!(
            grounds,
            [
                (32, Ground::Theirs, false),
                (31, Ground::Trend, true),
                (34, Ground::Trend, false),
                (33, Ground::Registered, true),
            ],
            "the opponent's own first, then active trend (including registered ones with recent battles), then battle-less registrations"
        );
        // By the 95% Wilson lower bound on weighted records: 18/20 told (0.596), then
        // 0/1 own + 9/10 told (4.5/6, 0.358), then 2/2 own (0.342), then 1/1 own (0.207);
        // last the unrated registration. None is dropped.
        let attacks: Vec<_> = (counsel.likely[1].attacks.iter())
            .map(|tried| (tried.attack[0], tried.wins, tried.battles, tried.registered))
            .collect();
        assert_eq!(
            attacks,
            [
                (8, 0, 0, true),
                (16000, 0, 1, true),
                (10000, 2, 2, true),
                (15000, 1, 1, false),
                (7, 0, 0, true),
            ]
        );
        let reported: Vec<_> = (counsel.likely[1].attacks.iter())
            .map(|tried| tried.reported)
            .collect();
        assert_eq!(
            reported,
            [
                Reported::new(20, 18),
                Reported::new(10, 9),
                None,
                None,
                None,
            ]
        );
    }

    #[test]
    fn a_likely_defense_comes_with_the_attacks_that_won_against_it() {
        let store = store();
        // One attack wins once and loses once; one with a student not held wins its only
        // battle; one never won.
        store.save(&battle(100)).unwrap();
        let lost = Battle {
            attacker_won: false,
            ..battle(200)
        };
        store.save(&lost).unwrap();
        let mut rich = battle(300);
        rich.attacker.team[0].student = 19000;
        store.save(&rich).unwrap();
        let mut never = battle(400);
        never.attacker.team[1].student = 18000;
        never.attacker_won = false;
        store.save(&never).unwrap();

        let attacks = || -> Vec<(i64, u32, u32)> {
            let counsel = store.counsel(&FRONT, Who::Untold, NOW).unwrap();
            let tried = counsel.likely[0].attacks.iter();
            tried
                .map(|tried| (tried.attack[0], tried.wins, tried.battles))
                .collect()
        };
        // Whether the user holds the students is not the records' to say: the window sets
        // aside what the user cannot take (`view::offered`).
        assert_eq!(attacks(), [(19000, 1, 1), (10000, 1, 2)]);
        // Six more attacks that won: all are told, for the window to pick from.
        for student in 17000..17006 {
            let mut more = battle(student as u32);
            more.attacker.team[2].student = student;
            store.save(&more).unwrap();
        }
        assert_eq!(attacks().len(), 8);
    }

    #[test]
    fn a_database_kept_before_the_users_side_was_told_gains_it() {
        // The battles of a database as the version 0.1.10 made it.
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        let slots: String = super::SLOTS
            .iter()
            .map(|slot| format!("{slot} INTEGER NOT NULL, "))
            .collect();
        connection
            .execute_batch(&format!(
                "CREATE TABLE battles (
                     id INTEGER PRIMARY KEY,
                     seen_at TEXT NOT NULL DEFAULT (datetime('now', 'localtime')),
                     attacker INTEGER, defender INTEGER, attacker_won INTEGER NOT NULL,
                     {slots} fingerprint TEXT NOT NULL UNIQUE
                 );"
            ))
            .unwrap();
        let store = Store::prepared(connection).unwrap();
        assert!(store.keep(&battle(100)).unwrap().new);
        assert_eq!(store.me().unwrap(), store.known(&plate(2)).unwrap());
        // Opened again, the column is there.
        assert_eq!(
            Store::prepared(store.0).unwrap().battles().unwrap().len(),
            1
        );
    }

    #[test]
    fn a_battle_comes_back_as_it_was_read() {
        let store = store();
        let read = battle(100);
        store.save(&read).unwrap();
        let kept = &store.battles().unwrap()[0];
        assert!(kept.attacker_won);
        assert_eq!(
            kept.attack,
            read.attacker.team.map(|fighter| fighter.student)
        );
        assert_eq!(
            kept.defense,
            read.defender.team.map(|fighter| fighter.student)
        );
        assert_ne!(
            named(&kept.attacker).id,
            named(&kept.defender).id,
            "two players"
        );
        assert!(!kept.seen_at.is_empty());
    }

    #[test]
    fn the_latest_battle_comes_first() {
        let store = store();
        store.save(&battle(100)).unwrap();
        let lost = Battle {
            attacker_won: false,
            ..battle(200)
        };
        store.save(&lost).unwrap();
        let kept = store.battles().unwrap();
        assert!(!kept[0].attacker_won, "the battle kept last");
        assert!(kept[1].attacker_won);
    }

    #[test]
    fn a_player_met_again_is_the_same_player() {
        let store = store();
        store.save(&battle(100)).unwrap();
        // The same defender attacks back.
        let back = Battle {
            attacker: party(5, 20000, 300),
            defender: party(2, 10000, 300),
            attacker_won: false,
            user_attacked: false,
        };
        store.save(&back).unwrap();
        let kept = store.battles().unwrap();
        assert_eq!(named(&kept[0].attacker).id, named(&kept[1].defender).id);
        assert_eq!(named(&kept[0].defender).id, named(&kept[1].attacker).id);
    }

    #[test]
    fn a_player_is_named() {
        let store = store();
        store.save(&battle(100)).unwrap();
        let defender = named(&store.battles().unwrap()[0].defender).id;
        assert!(store.name(defender, "ライバル").unwrap());
        assert!(
            !store.name(defender + 100, "だれか").unwrap(),
            "no such player"
        );
        let kept = &store.battles().unwrap()[0];
        assert_eq!(named(&kept.defender).name.as_deref(), Some("ライバル"));
        assert_eq!(named(&kept.attacker).name, None);
    }

    /// A row of the game's list: a defense won against the player `opponent`, within the
    /// hour that ends at `at`.
    fn row(opponent: Option<i64>, at: i64) -> Sighting {
        Sighting {
            fight: Fight {
                attacked: false,
                won: true,
                opponent,
            },
            range: (at - 3600, at),
        }
    }

    #[test]
    fn a_battle_kept_has_one_number() {
        let store = store();
        let first = store.keep(&battle(100)).unwrap();
        assert!(first.new, "kept just now");
        let again = store.keep(&battle(100)).unwrap();
        assert_eq!((again.id, again.new), (first.id, false), "kept before");
        let other = store.keep(&battle(200)).unwrap();
        assert!(other.new && other.id != first.id, "another battle");
        assert_eq!(store.battles().unwrap().len(), 2);
    }

    #[test]
    fn a_name_of_the_list_is_the_player_of_the_records() {
        let store = store();
        store.save(&battle(100)).unwrap();
        let defender = named(&store.battles().unwrap()[0].defender).id;
        assert_eq!(store.opponent(Some(&plate(5))).unwrap(), Some(defender));
        let met = store.opponent(Some(&plate(7))).unwrap().expect("a player");
        assert_ne!(met, defender, "a name not met is a new player");
        assert_eq!(store.opponent(Some(&plate(7))).unwrap(), Some(met));
        assert_eq!(store.opponent(None).unwrap(), None, "nobody");
    }

    #[test]
    fn the_rows_listed_come_back_as_they_were_kept() {
        let store = store();
        let player = store.opponent(Some(&plate(3))).unwrap();
        let older = store.list(&row(player, 5000)).unwrap();
        let newer = store.list(&row(None, 9000)).unwrap();
        let listed = store.listed(0).unwrap();
        let ids: Vec<i64> = listed.iter().map(|row| row.id).collect();
        assert_eq!(ids, [older, newer]);
        assert_eq!(listed[1].fight, row(None, 9000).fight);
        assert_eq!(listed[1].range, (5400, 9000));
        assert_eq!(listed[0].fight.opponent, player);
        assert!(
            listed
                .iter()
                .all(|row| row.battle.is_none() && row.above.is_none())
        );
        // The time told again, narrower.
        store.narrow(older, (4000, 4500)).unwrap();
        assert_eq!(store.listed(0).unwrap()[0].range, (4000, 4500));
        let late: Vec<i64> = store
            .listed(6000)
            .unwrap()
            .iter()
            .map(|row| row.id)
            .collect();
        assert_eq!(late, [newer], "a row that ended before is left out");
    }

    /// The row kept right above each of `rows`.
    fn above(store: &Store, rows: &[i64]) -> Vec<Option<i64>> {
        let listed = store.listed(0).unwrap();
        let above = |id: &i64| listed.iter().find(|row| row.id == *id).unwrap().above;
        rows.iter().map(above).collect()
    }

    #[test]
    fn rows_the_list_shows_side_by_side_are_kept_so() {
        let store = store();
        let list = |at| store.list(&row(None, at)).unwrap();
        let (a, b, c) = (list(9000), list(8000), list(7000));
        store.join(a, b).unwrap();
        store.join(b, c).unwrap();
        assert_eq!(above(&store, &[a, b, c]), [None, Some(a), Some(b)]);
        // The list shows another row under the first: what was kept gives way.
        let d = list(8500);
        store.join(a, d).unwrap();
        assert_eq!(above(&store, &[a, d, b, c]), [None, Some(a), None, Some(b)]);
        // The list shows the row kept under another above it: never a ring.
        store.join(c, b).unwrap();
        assert_eq!(above(&store, &[b, c]), [Some(c), None]);
    }

    #[test]
    fn a_record_read_from_a_row_has_the_rows_time() {
        let store = store();
        let read = store.keep(&battle(100)).unwrap();
        store.save(&battle(200)).unwrap();
        let first = store.list(&row(None, 9000)).unwrap();
        let second = store.list(&row(None, 9000)).unwrap();
        store.link(first, read.id).unwrap();
        let kept = store.battles().unwrap();
        let fought = kept[1].fought.as_ref().expect("the battle read from a row");
        assert_eq!(fought.within, 3600, "the hour the row allowed");
        assert_eq!(fought.about.len(), "2026-11-18 00:10:00".len());
        assert_eq!(kept[0].fought, None, "a battle no row told of");
        assert_eq!(store.listed(0).unwrap()[0].battle, Some(read.id));
        // The record turns out to be the other row's: one row, one record.
        store.link(second, read.id).unwrap();
        let listed = store.listed(0).unwrap();
        assert_eq!((listed[0].battle, listed[1].battle), (None, Some(read.id)));
        assert!(store.battles().unwrap()[1].fought.is_some());
    }

    /// The numbers of the rows told.
    fn ids(sights: &Sights) -> Vec<Option<i64>> {
        let id = |sight: &Sight| sight.row.map(|row| row.id);
        sights.rows.iter().map(id).collect()
    }

    #[test]
    fn a_record_another_row_has_changes_hands_with_the_rows_own() {
        let store = store();
        let (one, other) = (
            store.keep(&battle(100)).unwrap(),
            store.keep(&battle(200)).unwrap(),
        );
        // Two rows that tell the same, each with the other's record: Rio could not tell
        // which of them was pressed.
        let first = store.list(&row(None, 9000)).unwrap();
        let second = store.list(&row(None, 9000)).unwrap();
        store.link(first, other.id).unwrap();
        store.link(second, one.id).unwrap();
        // The first is pressed, and shows the record the second has: they change hands.
        store.link(first, one.id).unwrap();
        let listed = store.listed(0).unwrap();
        assert_eq!(
            (listed[0].battle, listed[1].battle),
            (Some(one.id), Some(other.id)),
            "no row loses its record"
        );
        // A row that tells another fight had the record: it loses it, and takes none.
        let third = store
            .list(&row(store.opponent(Some(&plate(3))).unwrap(), 5000))
            .unwrap();
        store.link(third, other.id).unwrap();
        store.link(first, other.id).unwrap();
        let listed = store.listed(0).unwrap();
        let battles: Vec<Option<i64>> = listed.iter().map(|row| row.battle).collect();
        assert_eq!(battles, [Some(other.id), None, None]);
    }

    #[test]
    fn rows_kept_before_the_runs_could_be_trusted_are_kept_by_their_records_only() {
        // A database as the version 0.1.9 left it: rows side by side, one of them with a
        // record, one that tells the same kept under it that is not in the list.
        let old = Store::open(Path::new(":memory:")).unwrap();
        let read = old.keep(&battle(100)).unwrap();
        let rows: Vec<i64> = (0..3)
            .map(|_| old.list(&row(None, 9000)).unwrap())
            .collect();
        old.join(rows[0], rows[1]).unwrap();
        old.join(rows[1], rows[2]).unwrap();
        old.link(rows[1], read.id).unwrap();
        old.0.execute_batch("PRAGMA user_version = 0").unwrap();
        let store = Store::prepared(old.0).unwrap();
        let listed = store.listed(0).unwrap();
        let kept: Vec<_> = listed
            .iter()
            .map(|row| (row.id, row.above, row.battle))
            .collect();
        assert_eq!(kept, [(rows[1], None, Some(read.id))]);
        // Done once: rows kept from here on stay as they are kept.
        let under = store.list(&row(None, 5000)).unwrap();
        store.join(rows[1], under).unwrap();
        let store = Store::prepared(store.0).unwrap();
        assert_eq!(above(&store, &[under]), [Some(rows[1])]);
    }

    #[test]
    fn the_rows_in_sight_are_kept_and_told_again() {
        let store = store();
        let told = store
            .tell(&[Some(row(None, 9000)), None], &[None, None], &[true; 2])
            .unwrap();
        let first = ids(&told)[0].expect("the row read is kept");
        assert_eq!(ids(&told)[1], None, "a row that did not read is not");
        assert_eq!(told.rows[0].read, Some(false));
        assert_eq!(told.rows[1].read, None);
        // Seen again an hour on, its time narrower, and the row under it read now.
        let later = [
            Some(Sighting {
                range: (8000, 8500),
                ..row(None, 9000)
            }),
            Some(row(None, 2000)),
        ];
        let again = store.tell(&later, &[None, None], &[true; 2]).unwrap();
        let second = ids(&again)[1].expect("kept now");
        assert_eq!(ids(&again)[0], Some(first), "the same row");
        let listed = store.listed(0).unwrap();
        assert_eq!(listed.len(), 2, "no row twice");
        assert_eq!(listed[0].range, (8000, 8500));
        assert_eq!(above(&store, &[first, second]), [None, Some(first)]);
        // A record read from the first row shows with it.
        let read = store.keep(&battle(100)).unwrap();
        store.link(first, read.id).unwrap();
        let told = store.tell(&later, &[None, None], &[true; 2]).unwrap();
        let battles: Vec<Option<i64>> = told.rows.iter().map(|row| row.row?.battle).collect();
        assert_eq!(battles, [Some(read.id), None]);
        let read: Vec<Option<bool>> = told.rows.iter().map(|row| row.read).collect();
        assert_eq!(read, [Some(true), Some(false)]);
    }

    #[test]
    fn the_rows_cut_by_the_lists_edges_are_those_kept_beside_the_ones_in_sight() {
        let store = store();
        let rows: Vec<Option<Sighting>> = [90_000, 80_000, 70_000, 60_000]
            .into_iter()
            .map(|at| Some(row(None, at)))
            .collect();
        let top = store.tell(&rows[..3], &[None; 3], &[true; 3]).unwrap();
        assert_eq!((top.above, top.below), (None, None), "none seen there yet");
        // The list moves a row down: the first row is cut now.
        let carried = [ids(&top)[1], ids(&top)[2], None];
        let down = store.tell(&rows[1..], &carried, &[true; 3]).unwrap();
        assert_eq!(down.above.map(|row| row.id), ids(&top)[0]);
        assert_eq!(down.below, None);
        // And back up: the last is.
        let up = store.tell(&rows[..3], &[None; 3], &[true; 3]).unwrap();
        assert_eq!(ids(&up), ids(&top));
        assert_eq!(up.below.map(|row| row.id), ids(&down)[2]);
    }

    #[test]
    fn a_row_only_likely_is_kept_beside_no_row() {
        let store = store();
        // Two rows kept side by side, then two battles more: the list shows those and the
        // row that was on top.
        let old = [Some(row(None, 5000)), Some(row(None, 1000))];
        let before = store.tell(&old, &[None, None], &[true; 2]).unwrap();
        let rows = [
            Some(row(None, 20_000)),
            Some(row(None, 15_000)),
            Some(row(None, 5000)),
        ];
        let told = store.tell(&rows, &[None; 3], &[true; 3]).unwrap();
        let likely = told.rows[2].row.expect("told");
        assert_eq!((Some(likely.id), likely.sure), (ids(&before)[0], false));
        assert_eq!(above(&store, &[likely.id]), [None], "nothing is kept of it");
        assert_eq!(told.below, None, "nor told by it");
    }

    #[test]
    fn a_row_read_in_one_frame_only_is_told_if_kept_and_not_kept_if_new() {
        let store = store();
        let rows: Vec<Option<Sighting>> = [90_000, 80_000, 70_000]
            .into_iter()
            .map(|at| Some(row(None, at)))
            .collect();
        let kept = store.tell(&rows[..2], &[None; 2], &[true; 2]).unwrap();
        // The list moves a row down: the third row came into sight in this frame.
        let moved = store.tell(&rows[1..], &[None; 2], &[true, false]).unwrap();
        assert_eq!(
            ids(&moved),
            [ids(&kept)[1], None],
            "not kept on one reading"
        );
        assert_eq!(store.listed(0).unwrap().len(), 2);
        // And back up: the first row, read in this frame only, is the row kept.
        let back = store.tell(&rows[..2], &[None; 2], &[false, true]).unwrap();
        assert_eq!(ids(&back), ids(&kept));
        // A name not met makes no player on one reading.
        let met = |name| Row {
            attacked: false,
            won: true,
            opponent: Some(plate(name)),
            ago: Ago {
                count: 2,
                unit: Unit::Hour,
            },
        };
        let once = store.see(&[Some(met(4))], &[None], &[false], Some(100_000), 100_000);
        assert_eq!(ids(&once.unwrap()), [None]);
        assert_eq!(store.known(&plate(4)).unwrap(), None);
        let twice = store.see(&[Some(met(4))], &[None], &[true], Some(100_000), 100_000);
        assert!(ids(&twice.unwrap())[0].is_some());
        assert!(store.known(&plate(4)).unwrap().is_some());
    }

    #[test]
    fn a_list_that_was_up_before_rio_looked_keeps_no_new_row() {
        let store = store();
        let kept = store
            .tell(&[Some(row(None, 9000))], &[None], &[true])
            .unwrap();
        // Its rows' times do not count: only the rows kept are told.
        let seen = [Some(row(None, 9500)), Some(row(None, 9000))];
        let told = store.tell(&seen, &[None, None], &[false; 2]).unwrap();
        assert_eq!(
            ids(&told),
            [None, ids(&kept)[0]],
            "a row never kept stays untold"
        );
        assert_eq!(store.listed(0).unwrap().len(), 1);
    }

    #[test]
    fn the_rows_a_frame_reads_are_told_a_row_for_a_row() {
        let store = store();
        // A defense won so many hours ago, against a name of so many strokes or nobody.
        let row = |name: Option<u32>, count| {
            Some(Row {
                attacked: false,
                won: true,
                opponent: name.map(plate),
                ago: Ago {
                    count,
                    unit: Unit::Hour,
                },
            })
        };
        // A list that came up just now: a player with a name, a row that did not read, and
        // an anonymous player.
        let told = store
            .see(
                &[row(Some(5), 2), None, row(None, 5)],
                &[None; 3],
                &[true; 3],
                Some(100_000),
                100_000,
            )
            .unwrap();
        let first = told.rows[0].row.expect("the first row is kept");
        assert!(
            told.rows[1].row.is_none() && told.rows[2].row.is_some(),
            "a row for a row"
        );
        assert_eq!(
            first.fight.opponent,
            store.known(&plate(5)).unwrap(),
            "the name is a player's now"
        );
        assert!(first.fight.opponent.is_some());
        assert_eq!(
            told.rows[2].row.expect("kept").fight.opponent,
            None,
            "nobody"
        );
        assert_eq!(
            store.listed(0).unwrap()[0].range,
            (100_000 - 3 * 3600, 100_000 - 2 * 3600),
            "two hours ago and not yet three"
        );
        // An hour on, a list that was up before Rio looked: the row kept is told, a name
        // not met is nobody's and its row no row.
        let told = store
            .see(
                &[row(Some(7), 1), row(Some(5), 3)],
                &[None, None],
                &[true; 2],
                None,
                103_600,
            )
            .unwrap();
        assert_eq!(store.known(&plate(7)).unwrap(), None, "no player is made");
        assert_eq!(ids(&told), [None, Some(first.id)]);
        assert_eq!(store.listed(0).unwrap().len(), 2);
    }

    #[test]
    fn store_see_does_not_insert_player_until_row_is_saved_as_new() {
        let store = store();
        let player_count = || -> i64 {
            store
                .0
                .query_row("SELECT COUNT(*) FROM players", [], |row| row.get(0))
                .unwrap()
        };
        let row = |name: u32, minutes: u32| {
            Some(Row {
                attacked: false,
                won: true,
                opponent: Some(plate(name)),
                ago: Ago {
                    count: minutes,
                    unit: Unit::Minute,
                },
            })
        };
        // Seed one confirmed list row (player plate(2)).
        let seeded = store
            .see(&[row(2, 1)], &[None], &[true], Some(100_000), 100_000)
            .unwrap();
        let seeded_id = seeded.rows[0].row.expect("seeded row").id;
        assert_eq!(player_count(), 1);

        // Press-ring misread: carried points to `seeded_id` (plate(2)), while the row reads
        // as an unregistered plate(3) with twice=true and since=Some. `align` rejects the
        // misread as Unsure, so neither `list_rows` nor `players` may grow.
        let rejected = store
            .see(
                &[row(3, 1)],
                &[Some(seeded_id)],
                &[true],
                Some(100_000),
                100_000,
            )
            .unwrap();
        assert_eq!(rejected.rows[0].row, None);
        assert_eq!(store.listed(0).unwrap().len(), 1);
        assert_eq!(store.known(&plate(3)).unwrap(), None);
        assert_eq!(player_count(), 1, "rejected frame must not insert player");

        // Unconfirmed frames (twice=false or since=None) must not insert players either.
        let _ = store
            .see(&[row(4, 2)], &[None], &[false], Some(100_000), 100_000)
            .unwrap();
        let _ = store
            .see(&[row(4, 2)], &[None], &[true], None, 100_000)
            .unwrap();
        assert_eq!(store.known(&plate(4)).unwrap(), None);
        assert_eq!(player_count(), 1);

        // Two Match::New rows sharing the same unregistered opponent in one frame create
        // exactly one player row and reuse its positive ID on both `list_rows` rows.
        let added = store
            .see(
                &[row(5, 3), row(5, 4)],
                &[None, None],
                &[true, true],
                Some(100_000),
                100_000,
            )
            .unwrap();
        let id_a = added.rows[0].row.expect("first new row").fight.opponent;
        let id_b = added.rows[1].row.expect("second new row").fight.opponent;
        assert!(id_a.is_some_and(|id| id > 0));
        assert_eq!(id_a, id_b);
        assert_eq!(id_a, store.known(&plate(5)).unwrap());
        assert_eq!(player_count(), 2);
        assert_eq!(store.listed(0).unwrap().len(), 3);
    }

    #[test]
    fn store_see_with_one_flickered_row_preserves_read_rows_and_links_without_inserting() {
        let store = store();
        let player_count = || -> i64 {
            store
                .0
                .query_row("SELECT COUNT(*) FROM players", [], |row| row.get(0))
                .unwrap()
        };
        let mk_row = |strokes: u32, hours: u32| {
            Some(Row {
                attacked: false,
                won: true,
                opponent: Some(plate(strokes)),
                ago: Ago {
                    count: hours,
                    unit: Unit::Hour,
                },
            })
        };
        // Seed a 3-row read chain: [plate(1), plate(2), plate(3)].
        let seeded = store
            .see(
                &[mk_row(1, 1), mk_row(2, 1), mk_row(3, 1)],
                &[None; 3],
                &[true; 3],
                Some(100_000),
                100_000,
            )
            .unwrap();
        let r0 = seeded.rows[0].row.expect("r0").id;
        let r1 = seeded.rows[1].row.expect("r1").id;
        let r2 = seeded.rows[2].row.expect("r2").id;
        let b0 = store.keep(&battle(100)).unwrap().id;
        let b1 = store.keep(&battle(200)).unwrap().id;
        let b2 = store.keep(&battle(300)).unwrap().id;
        store.link(r0, b0).unwrap();
        store.link(r1, b1).unwrap();
        store.link(r2, b2).unwrap();
        let players_before = player_count();
        assert_eq!(store.listed(0).unwrap().len(), 3);

        // Top, middle, and bottom single-row plate flickers (unregistered plate(6)) with
        // twice=[true; 3] and since=Some must NEVER duplicate the 2 intact rows, never
        // insert a bogus player, and never sever the existing read chain.
        for flickered in [
            [mk_row(6, 1), mk_row(2, 1), mk_row(3, 1)],
            [mk_row(1, 1), mk_row(6, 1), mk_row(3, 1)],
            [mk_row(1, 1), mk_row(2, 1), mk_row(6, 1)],
        ] {
            let sights = store
                .see(&flickered, &[None; 3], &[true; 3], Some(100_000), 100_000)
                .unwrap();
            let read_count = sights.rows.iter().filter(|s| s.read == Some(true)).count();
            assert_eq!(read_count, 2, "both intact rows retain read status");
            assert_eq!(
                store.listed(0).unwrap().len(),
                3,
                "no duplicate list_rows inserted on 1-row flicker"
            );
            assert_eq!(
                player_count(),
                players_before,
                "no bogus player inserted on 1-row flicker"
            );
            assert_eq!(
                above(&store, &[r0, r1, r2]),
                [None, Some(r0), Some(r1)],
                "existing chain links remain intact"
            );
        }

        // Carried intact rows with bottom row flickering also never sever r1 -> r2.
        let carried_flicker = store
            .see(
                &[mk_row(1, 1), mk_row(2, 1), mk_row(6, 1)],
                &[Some(r0), Some(r1), None],
                &[true; 3],
                Some(100_000),
                100_000,
            )
            .unwrap();
        assert_eq!(carried_flicker.rows[0].read, Some(true));
        assert_eq!(carried_flicker.rows[1].read, Some(true));
        assert_eq!(carried_flicker.rows[2].row, None);
        assert_eq!(store.listed(0).unwrap().len(), 3);
        assert_eq!(player_count(), players_before);
        assert_eq!(above(&store, &[r0, r1, r2]), [None, Some(r0), Some(r1)]);
    }

    #[test]
    fn store_link_consolidates_duplicate_list_rows_without_stripping_battle() {
        let store = store();
        let p1 = store.opponent(Some(&plate(1))).unwrap();
        let p2 = store.opponent(Some(&plate(2))).unwrap();
        let p3 = store.opponent(Some(&plate(3))).unwrap();
        let p_flicker = store.opponent(Some(&plate(6))).unwrap();

        // Original read run: a0 -> a1 -> a2 (all 3 have battles).
        let a0 = store.list(&row(p1, 9000)).unwrap();
        let a1 = store.list(&row(p2, 9000)).unwrap();
        let a2 = store.list(&row(p3, 9000)).unwrap();
        store.join(a0, a1).unwrap();
        store.join(a1, a2).unwrap();
        let b0 = store.keep(&battle(100)).unwrap().id;
        let b1 = store.keep(&battle(200)).unwrap().id;
        let b2 = store.keep(&battle(300)).unwrap().id;
        store.link(a0, b0).unwrap();
        store.link(a1, b1).unwrap();
        store.link(a2, b2).unwrap();

        // Pre-existing duplicate unread run: d0(flicker) -> d1(p2) -> d2(p3).
        let d0 = store.list(&row(p_flicker, 9000)).unwrap();
        let d1 = store.list(&row(p2, 9000)).unwrap();
        let d2 = store.list(&row(p3, 9000)).unwrap();
        store.join(d0, d1).unwrap();
        store.join(d1, d2).unwrap();

        // Linking battle b2 onto unread duplicate d2 must consolidate d2 into a2
        // instead of stripping b2 from a2.
        store.link(d2, b2).unwrap();
        let listed = store.listed(0).unwrap();
        assert!(
            listed.iter().any(|r| r.id == a2 && r.battle == Some(b2)),
            "original read row a2 keeps its battle"
        );
        assert!(
            !listed.iter().any(|r| r.id == d2),
            "unread duplicate row d2 is consolidated and removed"
        );

        // Now test stitching when the richer run holds the unread duplicate:
        // Run R1 (2 battles): r_top -> r_mid(b_x)
        // Run R2 (3 battles): r_dup(None) -> r_old1(b_y) -> r_old2(b_z) -> r_old3(b_w)
        let r_top = store.list(&row(p1, 4000)).unwrap();
        let r_mid = store.list(&row(p2, 4000)).unwrap();
        store.join(r_top, r_mid).unwrap();
        let bx = store.keep(&battle(400)).unwrap().id;
        let by = store.keep(&battle(500)).unwrap().id;
        let bz = store.keep(&battle(600)).unwrap().id;
        let bw = store.keep(&battle(700)).unwrap().id;
        store.link(r_mid, bx).unwrap();

        let r_dup = store.list(&row(p2, 4000)).unwrap();
        let r_old1 = store.list(&row(p3, 3000)).unwrap();
        let r_old2 = store.list(&row(p1, 2000)).unwrap();
        let r_old3 = store.list(&row(p3, 1000)).unwrap();
        store.join(r_dup, r_old1).unwrap();
        store.join(r_old1, r_old2).unwrap();
        store.join(r_old2, r_old3).unwrap();
        store.link(r_old1, by).unwrap();
        store.link(r_old2, bz).unwrap();
        store.link(r_old3, bw).unwrap();

        store.link(r_dup, bx).unwrap();
        let listed = store.listed(0).unwrap();
        let kept_dup = listed
            .iter()
            .find(|r| r.id == r_dup)
            .expect("richer run keeps r_dup");
        assert_eq!(kept_dup.battle, Some(bx));
        assert_eq!(
            kept_dup.above,
            Some(r_top),
            "r_dup inherits above link from consolidated duplicate r_mid"
        );
        assert!(!listed.iter().any(|r| r.id == r_mid));
    }

    #[test]
    fn store_tell_heals_polluted_duplicate_db_state_on_rescroll() {
        let store = store();
        let p1 = store.opponent(Some(&plate(1))).unwrap();
        let p2 = store.opponent(Some(&plate(2))).unwrap();
        let p3 = store.opponent(Some(&plate(3))).unwrap();
        let p4 = store.opponent(Some(&plate(4))).unwrap();
        let p_bad = store.opponent(Some(&plate(6))).unwrap();

        // Reproduce polluted DB:
        // Run A: r0(p1,r) -> r1(p2,r) -> r2(p3,r) -> dup_r3(p4,u)
        // Run B: bad_r2(p_bad,u) -> r3(p4,r) -> r4(p1,r)
        // Run C: dup_r1(p2,u) -> dup_r2(p3,u)
        let r0 = store.list(&row(p1, 9000)).unwrap();
        let r1 = store.list(&row(p2, 9000)).unwrap();
        let r2 = store.list(&row(p3, 9000)).unwrap();
        let dup_r3 = store.list(&row(p4, 9000)).unwrap();
        store.join(r0, r1).unwrap();
        store.join(r1, r2).unwrap();
        store.join(r2, dup_r3).unwrap();

        let bad_r2 = store.list(&row(p_bad, 9000)).unwrap();
        let r3 = store.list(&row(p4, 9000)).unwrap();
        let r4 = store.list(&row(p1, 9000)).unwrap();
        store.join(bad_r2, r3).unwrap();
        store.join(r3, r4).unwrap();

        let dup_r1 = store.list(&row(p2, 9000)).unwrap();
        let dup_r2 = store.list(&row(p3, 9000)).unwrap();
        store.join(dup_r1, dup_r2).unwrap();

        for (rid, dmg) in [(r0, 100), (r1, 200), (r2, 300), (r3, 400), (r4, 500)] {
            let bid = store.keep(&battle(dmg)).unwrap().id;
            store.link(rid, bid).unwrap();
        }
        let initial_rows = store.listed(0).unwrap().len();

        // Re-scroll over [r2, r3, r4]: must pick all 3 read rows [r2, r3, r4] and heal r2 -> r3.
        let s1 = store
            .tell(
                &[
                    Some(row(p3, 9000)),
                    Some(row(p4, 9000)),
                    Some(row(p1, 9000)),
                ],
                &[None; 3],
                &[true; 3],
            )
            .unwrap();
        assert_eq!(ids(&s1), [Some(r2), Some(r3), Some(r4)]);
        assert!(s1.rows.iter().all(|s| s.read == Some(true)));
        assert_eq!(above(&store, &[r3]), [Some(r2)], "broken chain healed");
        assert_eq!(store.listed(0).unwrap().len(), initial_rows);

        // Scroll back up to [r1, r2, r3] and [r0, r1, r2]: read status stays 100% stable.
        let s2 = store
            .tell(
                &[
                    Some(row(p2, 9000)),
                    Some(row(p3, 9000)),
                    Some(row(p4, 9000)),
                ],
                &[None, Some(r2), Some(r3)],
                &[true; 3],
            )
            .unwrap();
        assert_eq!(ids(&s2), [Some(r1), Some(r2), Some(r3)]);
        assert!(s2.rows.iter().all(|s| s.read == Some(true)));
        assert_eq!(store.listed(0).unwrap().len(), initial_rows);
    }

    #[test]
    fn what_a_record_told_of_a_row_is_taken_over_from_the_rows_kept_at_places() {
        // A database as the version 0.1.7 left it.
        let old = Store::open(Path::new(":memory:")).unwrap();
        let read = old.keep(&battle(100)).unwrap();
        let other = old.keep(&battle(200)).unwrap();
        old.0
            .execute_batch(&format!(
                "CREATE TABLE listed (
                     id INTEGER PRIMARY KEY, place REAL NOT NULL, attacked INTEGER NOT NULL,
                     won INTEGER NOT NULL, opponent INTEGER REFERENCES players (id),
                     earliest INTEGER NOT NULL, latest INTEGER NOT NULL,
                     battle INTEGER UNIQUE REFERENCES battles (id)
                 );
                 INSERT INTO listed (place, attacked, won, earliest, latest, battle) VALUES
                     (1.0, 1, 1, 4000, 5000, {}), (3.0, 0, 1, 8000, 9000, {}),
                     (2.0, 0, 0, 6000, 7000, NULL);",
                read.id, other.id
            ))
            .unwrap();
        let store = Store::prepared(old.0).unwrap();
        let listed = store.listed(0).unwrap();
        let rows: Vec<_> = listed.iter().map(|row| (row.range, row.battle)).collect();
        assert_eq!(
            rows,
            [
                ((8000, 9000), Some(other.id)),
                ((4000, 5000), Some(read.id))
            ],
            "the rows a record was read of, the upper first"
        );
        assert!(listed.iter().all(|row| row.above.is_none()));
        assert!(store.battles().unwrap()[1].fought.is_some());
        // The old version run once more made its table anew and read the same record of a
        // row: taken over again, the record stays with the row that has it.
        store
            .0
            .execute_batch(&format!(
                "CREATE TABLE listed (
                     id INTEGER PRIMARY KEY, place REAL NOT NULL, attacked INTEGER NOT NULL,
                     won INTEGER NOT NULL, opponent INTEGER REFERENCES players (id),
                     earliest INTEGER NOT NULL, latest INTEGER NOT NULL,
                     battle INTEGER UNIQUE REFERENCES battles (id)
                 );
                 INSERT INTO listed (place, attacked, won, earliest, latest, battle) VALUES
                     (1.0, 1, 1, 4100, 4900, {});",
                read.id
            ))
            .unwrap();
        let store = Store::prepared(store.0).unwrap();
        assert_eq!(store.listed(0).unwrap(), listed);
        // Opened again, there is nothing left to take over.
        assert_eq!(
            Store::prepared(store.0).unwrap().listed(0).unwrap().len(),
            2
        );
    }

    #[test]
    fn known_caches_decoded_plates_in_memory_and_syncs_on_inserts() {
        let store = store();
        let p1 = plate(2);
        let p2 = plate(5);
        let p3 = plate(6);

        // Initial lookup loads empty cache once.
        assert_eq!(store.known(&p1).unwrap(), None);
        assert_eq!(store.1.borrow().loads, 1);

        // Inserting through `opponent` updates the cache in place without reloading from SQLite.
        let id1 = store.opponent(Some(&p1)).unwrap().expect("inserted p1");
        let id2 = store.opponent(Some(&p2)).unwrap().expect("inserted p2");
        assert_eq!(
            store.1.borrow().loads,
            1,
            "inserts sync cache incrementally"
        );

        // Repeated lookups (hits and misses) stay purely in memory.
        for _ in 0..10 {
            assert_eq!(store.known(&p1).unwrap(), Some(id1));
            assert_eq!(store.known(&p2).unwrap(), Some(id2));
            assert_eq!(store.known(&p3).unwrap(), None);
        }
        assert_eq!(
            store.1.borrow().loads,
            1,
            "repeated known() calls must not re-query SQLite"
        );

        // Naming a player keeps plate lookups intact.
        assert!(store.name(id1, "player-one").unwrap());
        assert_eq!(store.known(&p1).unwrap(), Some(id1));

        // Width slack check must still allow plates differing within `PLATE_SLACK` pixels
        // and reject plates outside `PLATE_SLACK` without changing recognition thresholds.
        let mut slightly_wider = GrayImage::new(82, 32);
        for y in 0..32 {
            for x in 0..80 {
                slightly_wider.put_pixel(x, y, *p1.0.get_pixel(x, y));
            }
        }
        let wide_plate = Plate(slightly_wider);
        assert_eq!(
            store.known(&wide_plate).unwrap(),
            p1.same(&wide_plate).then_some(id1),
            "cached lookup matches direct Plate::same semantics"
        );
    }

    #[test]
    fn known_cache_reloads_when_another_connection_modifies_players() {
        let dir = std::env::temp_dir().join(format!(
            "bluearchive-rio-store-cache-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("rio.db");

        let reader_store = Store::open(&db_path).unwrap();
        let writer_store = Store::open(&db_path).unwrap();

        let p_a = plate(2);
        let p_b = plate(4);
        let p_c = plate(6);

        let id_a = reader_store.opponent(Some(&p_a)).unwrap().unwrap();
        assert_eq!(reader_store.known(&p_a).unwrap(), Some(id_a));
        assert_eq!(reader_store.known(&p_b).unwrap(), None);
        let loads_initial = reader_store.1.borrow().loads;

        // Another connection inserts a new player.
        let id_b = writer_store.opponent(Some(&p_b)).unwrap().unwrap();
        assert_eq!(
            reader_store.known(&p_b).unwrap(),
            Some(id_b),
            "cross-connection insert invalidates cache via PRAGMA data_version"
        );
        assert_eq!(reader_store.1.borrow().loads, loads_initial + 1);

        // Another connection updates a player's plate in place.
        writer_store
            .0
            .execute(
                "UPDATE players SET plate = ?1 WHERE id = ?2",
                rusqlite::params![p_c.png(), id_b],
            )
            .unwrap();
        assert_eq!(reader_store.known(&p_b).unwrap(), None);
        assert_eq!(reader_store.known(&p_c).unwrap(), Some(id_b));

        // Another connection deletes a player row.
        writer_store
            .0
            .execute("DELETE FROM players WHERE id = ?1", [id_b])
            .unwrap();
        assert_eq!(reader_store.known(&p_c).unwrap(), None);

        drop(reader_store);
        drop(writer_store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn defense_battles_selects_user_defenses_across_current_and_legacy_rows() {
        let store = store();
        // User's plate is 5; opponents are 2 and 3.
        let mut user_attacked = battle(100);
        user_attacked.attacker = party(5, 10000, 100);
        user_attacked.defender = party(2, 20000, 100);
        user_attacked.user_attacked = true;
        store.save(&user_attacked).unwrap();

        // Explicit defense battle (`user_attacked = 0`), linked to a narrow list_row.
        let mut defended_named = battle(200);
        defended_named.attacker = party(2, 10000, 200);
        defended_named.defender = party(5, 20000, 200);
        defended_named.attacker_won = false;
        defended_named.user_attacked = false;
        let saved_named = store.keep(&defended_named).unwrap();
        let attacker_id = store.known(&plate(2)).unwrap().unwrap();
        store.name(attacker_id, "チャレンジャー").unwrap();
        let row_id = store
            .list(&Sighting {
                fight: Fight {
                    attacked: false,
                    won: true,
                    opponent: Some(attacker_id),
                },
                range: (1_763_400_000, 1_763_400_120),
            })
            .unwrap();
        store.link(row_id, saved_named.id).unwrap();

        // Explicit defense battle with an anonymous attacker (`attacker IS NULL`) and no list_row.
        let mut defended_anon = battle(300);
        defended_anon.attacker = Party {
            plate: None,
            ..party(3, 10000, 300)
        };
        defended_anon.defender = party(5, 20000, 300);
        defended_anon.attacker_won = true;
        defended_anon.user_attacked = false;
        let saved_anon = store.keep(&defended_anon).unwrap();

        // Legacy row (`user_attacked IS NULL`) where `defender = me` (5) -> included.
        let mut legacy_defense = battle(400);
        legacy_defense.attacker = party(3, 10000, 400);
        legacy_defense.defender = party(5, 20000, 400);
        legacy_defense.attacker_won = true;
        legacy_defense.user_attacked = false;
        let saved_legacy_def = store.keep(&legacy_defense).unwrap();
        store
            .0
            .execute(
                "UPDATE battles SET user_attacked = NULL WHERE id = ?1",
                [saved_legacy_def.id],
            )
            .unwrap();

        // Legacy row (`user_attacked IS NULL`) where `attacker = me` (5) -> excluded.
        let mut legacy_attack = battle(500);
        legacy_attack.attacker = party(5, 10000, 500);
        legacy_attack.defender = party(3, 20000, 500);
        legacy_attack.user_attacked = true;
        let saved_legacy_atk = store.keep(&legacy_attack).unwrap();
        store
            .0
            .execute(
                "UPDATE battles SET user_attacked = NULL WHERE id = ?1",
                [saved_legacy_atk.id],
            )
            .unwrap();

        // Defense battle under a renamed user plate (`user_attacked = 0`, defender = 7) -> still included.
        let mut renamed_def = battle(600);
        renamed_def.attacker = party(2, 10000, 600);
        renamed_def.defender = party(7, 20000, 600);
        renamed_def.attacker_won = false;
        renamed_def.user_attacked = false;
        let saved_renamed = store.keep(&renamed_def).unwrap();

        let kept = store.defense_battles().unwrap();
        let ids: Vec<i64> = kept.iter().map(|b| b.id).collect();
        assert_eq!(
            ids,
            vec![
                saved_renamed.id,
                saved_legacy_def.id,
                saved_anon.id,
                saved_named.id,
            ],
            "only defense battles, latest first"
        );

        // Linked battle has `fought` and midpoint `at`.
        let named_entry = kept.iter().find(|b| b.id == saved_named.id).unwrap();
        assert_eq!(
            named_entry
                .attacker
                .as_ref()
                .and_then(|p| p.name.as_deref()),
            Some("チャレンジャー")
        );
        assert_eq!(named_entry.at, 1_763_400_060);
        assert_eq!(named_entry.fought.as_ref().map(|f| f.within), Some(120));
        assert!(!named_entry.attacker_won);

        // Unlinked anonymous battle has `attacker = None` and `fought = None`.
        let anon_entry = kept.iter().find(|b| b.id == saved_anon.id).unwrap();
        assert!(anon_entry.attacker.is_none());
        assert!(anon_entry.fought.is_none());
        assert!(anon_entry.attacker_won);
    }

    #[test]
    fn defense_battles_uses_list_row_side_for_legacy_null_user_attacked() {
        let store = store();
        // Legacy battle with no `me` match (defender is anonymous), but list_rows.attacked = 0.
        let mut b = battle(700);
        b.attacker = party(2, 10000, 700);
        b.defender = Party {
            plate: None,
            ..party(5, 20000, 700)
        };
        b.user_attacked = false;
        let saved = store.keep(&b).unwrap();
        store
            .0
            .execute(
                "UPDATE battles SET user_attacked = NULL WHERE id = ?1",
                [saved.id],
            )
            .unwrap();
        let attacker_id = store.known(&plate(2)).unwrap().unwrap();
        let row_id = store
            .list(&Sighting {
                fight: Fight {
                    attacked: false,
                    won: false,
                    opponent: Some(attacker_id),
                },
                range: (1_763_500_000, 1_763_503_600),
            })
            .unwrap();
        store.link(row_id, saved.id).unwrap();

        let kept = store.defense_battles().unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].id, saved.id);
        assert_eq!(kept[0].fought.as_ref().map(|f| f.within), Some(3600));
    }

    #[test]
    fn defense_battles_identifies_me_in_pure_legacy_database() {
        let store = store();
        // Pure 0.1.10-style DB: every battle has `user_attacked = NULL`, user is plate 5.
        let mut atk1 = battle(800);
        atk1.attacker = party(5, 10000, 800);
        atk1.defender = party(2, 20000, 800);
        let id_atk1 = store.keep(&atk1).unwrap().id;

        let mut def1 = battle(801);
        def1.attacker = party(3, 10000, 801);
        def1.defender = party(5, 20000, 801);
        def1.attacker_won = false;
        let id_def1 = store.keep(&def1).unwrap().id;

        let mut def2 = battle(802);
        def2.attacker = party(4, 10000, 802);
        def2.defender = party(5, 20000, 802);
        def2.attacker_won = true;
        let id_def2 = store.keep(&def2).unwrap().id;

        store
            .0
            .execute("UPDATE battles SET user_attacked = NULL", [])
            .unwrap();

        let kept = store.defense_battles().unwrap();
        let ids: Vec<i64> = kept.iter().map(|b| b.id).collect();
        assert_eq!(ids, vec![id_def2, id_def1]);
        assert!(!ids.contains(&id_atk1));
    }

    #[test]
    fn sheet_battles_import_deduplicates_prunes_and_integrates_with_bias_policies() {
        use crate::sheet::{ParseResult, SheetBattle, SheetBiasPolicy};

        let store = store();
        let url = "https://docs.google.com/spreadsheets/d/test/edit?gid=1";
        let def = [20000, 20001, 20002, 20003, 20004, 20005];
        let atk_stats = [10001, 10002, 10003, 10004, 20010, 20011];
        let atk_biased = [10011, 10012, 10013, 10014, 20010, 20011];
        let atk_loss = [10021, 10022, 10023, 10024, 20010, 20011];

        let mk = |attack, attacker_won, stats, video: Option<&str>, fp: &str| SheetBattle {
            attack,
            defense: def,
            attacker_won,
            video_url: video.map(str::to_owned),
            note: None,
            version: Some("v1".to_owned()),
            stats,
            fingerprint: fp.to_owned(),
        };

        let parsed = ParseResult {
            battles: vec![
                mk(atk_stats, true, true, Some("https://youtu.be/s1"), "fp1"),
                mk(atk_stats, false, true, Some("https://youtu.be/s2"), "fp2"),
                mk(atk_biased, true, false, Some("https://youtu.be/b1"), "fp3"),
                mk(atk_biased, true, false, Some("https://youtu.be/b2"), "fp4"),
                mk(atk_loss, false, true, Some("https://youtu.be/l1"), "fp5"),
            ],
            duplicates: 1,
            skipped: 2,
            unresolved: vec!["不明生徒".to_owned()],
        };

        let first = store.import_sheet_battles(url, &parsed, 1_000).unwrap();
        assert_eq!(first.total, 5);
        assert_eq!(first.imported, 5);
        assert_eq!(first.duplicates, 1);
        assert_eq!(first.skipped, 2);
        assert_eq!(first.unresolved, vec!["不明生徒"]);
        assert_eq!(store.sheet_sync().unwrap(), Some(first));
        // Sheet battles never pollute user's own `battles` or `registered`.
        assert!(store.battles().unwrap().is_empty());
        assert!(store.registered().unwrap().is_empty());

        // Re-importing the same data counts all DB rows as duplicates.
        let again = store.import_sheet_battles(url, &parsed, 2_000).unwrap();
        assert_eq!(again.total, 5);
        assert_eq!(again.imported, 0);
        assert_eq!(again.duplicates, 6);

        // Counsel under ReferenceOnly (default):
        // - Defense appears under Ground::Sheet with sheet_count = 5.
        // - atk_stats (1/2 = 50% unbiased) ranks BEFORE atk_biased (2/2 biased, 0 weight).
        // - atk_loss (0 wins) is excluded.
        let ref_only = store
            .counsel_with(&FRONT, Who::Untold, NOW, SheetBiasPolicy::ReferenceOnly)
            .unwrap();
        assert_eq!(ref_only.likely.len(), 1);
        let d = &ref_only.likely[0];
        assert_eq!(d.ground, Ground::Sheet);
        assert_eq!(d.sheet_count, 5);
        assert_eq!(d.attacks.len(), 2);
        assert_eq!(d.attacks[0].attack, atk_stats);
        assert_eq!(d.attacks[1].attack, atk_biased);
        let rec0 = d.attacks[0].sheet.as_ref().unwrap();
        assert_eq!((rec0.stats_battles, rec0.stats_wins), (2, 1));
        assert_eq!(rec0.video_urls[0], "https://youtu.be/s1");
        let rec1 = d.attacks[1].sheet.as_ref().unwrap();
        assert_eq!((rec1.biased_battles, rec1.biased_wins), (2, 2));

        // Counsel under Weighted:
        // - atk_biased (2/2 at 1/4 weight = 100% share) now ranks BEFORE atk_stats (50% share).
        let weighted = store
            .counsel_with(&FRONT, Who::Untold, NOW, SheetBiasPolicy::Weighted)
            .unwrap();
        assert_eq!(weighted.likely[0].attacks[0].attack, atk_biased);
        assert_eq!(weighted.likely[0].attacks[1].attack, atk_stats);

        // Counsel under Exclude:
        // - stats=FALSE rows are completely excluded (sheet_count = 3, only atk_stats offered).
        let excluded = store
            .counsel_with(&FRONT, Who::Untold, NOW, SheetBiasPolicy::Exclude)
            .unwrap();
        assert_eq!(excluded.likely[0].sheet_count, 3);
        assert_eq!(excluded.likely[0].attacks.len(), 1);
        assert_eq!(excluded.likely[0].attacks[0].attack, atk_stats);

        // Clear removes all sheet rows and sync report.
        store.clear_sheet_battles().unwrap();
        assert_eq!(store.sheet_sync().unwrap(), None);
        assert!(
            store
                .counsel_with(&FRONT, Who::Untold, NOW, SheetBiasPolicy::ReferenceOnly)
                .unwrap()
                .likely
                .is_empty()
        );
    }

    #[test]
    fn similar_defense_inference_crosses_all_three_sources_and_handles_unseen_front() {
        use crate::{
            history::{Battle, Fighter, Party},
            sheet::{ParseResult, SheetBattle, SheetBiasPolicy},
            similar::SignatureMatch,
            source::{Reported, Source},
        };

        let store = store();
        let make_battle = |attack: [i64; 6], defense: [i64; 6], won: bool, dmg: u32| {
            let team = |ids: [i64; 6], base: u32| -> [Fighter; 6] {
                std::array::from_fn(|i| Fighter {
                    student: ids[i],
                    damage: base + i as u32,
                })
            };
            Battle {
                attacker: Party {
                    plate: Some(plate(1)),
                    team: team(attack, dmg),
                },
                defender: Party {
                    plate: Some(plate(2)),
                    team: team(defense, dmg + 100),
                },
                attacker_won: won,
                user_attacked: true,
            }
        };

        // Target defense: ユウカ(3c), ホシノ(3), イオリ(6c), ハルナ(7c) | イロハ(20016), 水シロコ(20027)
        let target_def = [13010, 10005, 10006, 10002, 20016, 20027];
        let target_front = Front {
            first: 13010,
            specials: [20016, 20027],
        };
        // Exact attack already recorded against target_def (must not be duplicated in `inferred`).
        let exact_atk = [10005, 10037, 10059, 10006, 20016, 20008];
        store
            .save(&make_battle(exact_atk, target_def, true, 1000))
            .unwrap();

        // Source 1 (own battles): similar defense with exact same signature `3c / 3 / 6c / 7c`
        // (ハルナ 10002 -> アル 10000, both 7c DamageDealer).
        let sim_own_def = [13010, 10005, 10006, 10000, 20016, 20027];
        let sim_own_atk = [10005, 10006, 10007, 10008, 20016, 20027];
        store
            .save(&make_battle(sim_own_atk, sim_own_def, true, 2000))
            .unwrap();
        store
            .save(&make_battle(exact_atk, sim_own_def, true, 2100))
            .unwrap();

        // Source 2 (manual registration): similar defense with 1 special swapped (水シロコ -> ヒビキ).
        let sim_reg_def = [13010, 10005, 10006, 10002, 20001, 20016];
        let sim_reg_atk = [10005, 10006, 10012, 10016, 20016, 20027];
        store
            .register(
                sim_reg_atk,
                sim_reg_def,
                &Source {
                    reported: Reported::new(5, 4),
                    url: None,
                },
            )
            .unwrap();

        // Source 3 (imported spreadsheet): biased-only winning attack on another similar defense.
        let sim_sheet_def = [13010, 10005, 10006, 10000, 20001, 20016];
        let sim_sheet_atk = [10005, 10006, 10017, 10018, 20016, 20027];
        let parsed = ParseResult {
            battles: vec![SheetBattle {
                attack: sim_sheet_atk,
                defense: sim_sheet_def,
                attacker_won: true,
                video_url: Some("https://youtu.be/sim1".to_owned()),
                note: None,
                version: Some("v1".to_owned()),
                stats: false,
                fingerprint: "sim-sheet-1".to_owned(),
            }],
            duplicates: 0,
            skipped: 0,
            unresolved: Vec::new(),
        };
        store
            .import_sheet_battles("https://example.com/sheet.csv", &parsed, 1_000)
            .unwrap();

        // Case A: Exact-front defense exists -> `likely[0].inferred` gathers candidates from all 3 sources
        // without duplicating `exact_atk`.
        let counsel = store
            .counsel_with(
                &target_front,
                Who::Untold,
                NOW,
                SheetBiasPolicy::ReferenceOnly,
            )
            .unwrap();
        assert!(counsel.inferred.is_empty());
        let first_likely = counsel
            .likely
            .iter()
            .find(|l| l.rest == [10005, 10006, 10002])
            .expect("target defense is in likely");
        let inferred_attacks: Vec<[i64; 6]> = first_likely
            .inferred
            .iter()
            .map(|i| i.tried.attack)
            .collect();
        assert!(
            !inferred_attacks.contains(&exact_atk),
            "exact attack must not duplicate in inferred"
        );
        assert!(inferred_attacks.contains(&sim_own_atk));
        assert!(inferred_attacks.contains(&sim_reg_atk));
        assert!(inferred_attacks.contains(&sim_sheet_atk));
        let own_inf = first_likely
            .inferred
            .iter()
            .find(|i| i.tried.attack == sim_own_atk)
            .unwrap();
        assert_eq!(own_inf.basis.source_defense, sim_own_def);
        assert_eq!(own_inf.basis.signature, "3c / 3 / 6c / 7c");
        assert_eq!(own_inf.basis.signature_match, SignatureMatch::Exact);

        // Under Exclude policy, biased-only sheet attack disappears from inference too.
        let excluded = store
            .counsel_with(&target_front, Who::Untold, NOW, SheetBiasPolicy::Exclude)
            .unwrap();
        let excluded_likely = excluded
            .likely
            .iter()
            .find(|l| l.rest == [10005, 10006, 10002])
            .unwrap();
        assert!(
            !excluded_likely
                .inferred
                .iter()
                .any(|i| i.tried.attack == sim_sheet_atk)
        );

        // Case B: Unseen front (same D1 ユウカ + SP イロハ / アコ, no exact defense recorded)
        // -> `counsel.likely` is empty, `counsel.inferred` recommends attacks from similar fronts.
        let unseen_front = Front {
            first: 13010,
            specials: [20008, 20016],
        };
        let front_counsel = store
            .counsel_with(
                &unseen_front,
                Who::Untold,
                NOW,
                SheetBiasPolicy::ReferenceOnly,
            )
            .unwrap();
        assert!(front_counsel.likely.is_empty());
        assert!(
            !front_counsel.inferred.is_empty(),
            "unseen front still gets inferred attack candidates from similar defenses"
        );
        assert!(
            front_counsel
                .inferred
                .iter()
                .any(|i| i.tried.attack == sim_own_atk)
        );
    }

    fn solid_icon_png(rgb: [u8; 3]) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(8, 8, image::Rgb(rgb));
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .expect("png");
        png
    }

    #[test]
    fn ranking_records_icons_merges_stars_and_computes_rank_deltas() {
        use crate::ranking::{ExposedUnit, RankingRow};

        // Simulate an older DB that lacks players.icon and verify migration succeeds safely.
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE players (id INTEGER PRIMARY KEY, plate BLOB NOT NULL, name TEXT);",
        )
        .unwrap();
        let store = Store::prepared(conn).unwrap();

        let p1 = plate(1);
        let p2 = plate(2);
        let p3 = plate(3);
        let icon_a = solid_icon_png([220, 60, 60]);
        let icon_b = solid_icon_png([40, 120, 230]);
        let icon_c = solid_icon_png([80, 200, 90]);

        // Session 1: p1 at rank 1 (yellow star first, then weapon star), anonymous at rank 2,
        // p2 at rank 3.
        let s1 = store.start_ranking_session(1_700_000_000).unwrap();
        let r1_yellow = RankingRow {
            rank: 1,
            plate: Some(p1.clone()),
            profile_icon: Some(icon_a.clone()),
            d1: ExposedUnit {
                student: 10124,
                star: Some(5),
                weapon: None,
            },
            sp1: Some(ExposedUnit {
                student: 20016,
                star: Some(5),
                weapon: None,
            }),
            sp2: Some(ExposedUnit {
                student: 20053,
                star: Some(5),
                weapon: None,
            }),
        };
        store
            .record_ranking_row(s1, &r1_yellow, 1_700_000_001)
            .unwrap();
        // Upsert blue weapon star on same session/rank preserves yellow star=5.
        let r1_blue = RankingRow {
            rank: 1,
            plate: Some(p1.clone()),
            profile_icon: Some(icon_a.clone()),
            d1: ExposedUnit {
                student: 10124,
                star: None,
                weapon: Some(4),
            },
            sp1: Some(ExposedUnit {
                student: 20016,
                star: None,
                weapon: Some(3),
            }),
            sp2: Some(ExposedUnit {
                student: 20053,
                star: None,
                weapon: Some(2),
            }),
        };
        store
            .record_ranking_row(s1, &r1_blue, 1_700_000_002)
            .unwrap();

        // Anonymous row at rank 2: even if profile_icon were Some, anonymous must never create a player.
        let r2_anon = RankingRow {
            rank: 2,
            plate: None,
            profile_icon: None,
            d1: ExposedUnit {
                student: 10037,
                star: Some(5),
                weapon: Some(2),
            },
            sp1: None,
            sp2: None,
        };
        store
            .record_ranking_row(s1, &r2_anon, 1_700_000_003)
            .unwrap();

        let r3_p2 = RankingRow {
            rank: 3,
            plate: Some(p2.clone()),
            profile_icon: Some(icon_b.clone()),
            d1: ExposedUnit {
                student: 10005,
                star: Some(4),
                weapon: None,
            },
            sp1: None,
            sp2: None,
        };
        store.record_ranking_row(s1, &r3_p2, 1_700_000_004).unwrap();

        let snap1 = store.latest_ranking().unwrap();
        assert_eq!(snap1.session_id, Some(s1));
        assert_eq!(snap1.entries.len(), 3);
        assert_eq!(snap1.entries[0].rank, 1);
        assert_eq!(snap1.entries[0].d1.star, Some(5));
        assert_eq!(snap1.entries[0].d1.weapon, Some(4));
        assert_eq!(snap1.entries[0].sp1.unwrap().weapon, Some(3));
        assert_eq!(snap1.entries[0].sp2.unwrap().weapon, Some(2));
        assert!(
            !snap1.entries[0].is_new,
            "first session has no prior baseline"
        );
        assert_eq!(snap1.entries[0].rank_delta, None);
        let p1_id = snap1.entries[0].player.as_ref().unwrap().id;
        assert_eq!(store.player_icon(p1_id).unwrap(), Some(icon_a.clone()));
        assert!(snap1.entries[1].player.is_none(), "rank 2 is anonymous");

        // Session 2: p2 climbs 3 -> 1 (+2), p1 drops 1 -> 2 (-1) and changes icon to icon_c,
        // p3 enters at rank 3 (NEW).
        let s2 = store.start_ranking_session(1_700_003_600).unwrap();
        store
            .record_ranking_row(
                s2,
                &RankingRow {
                    rank: 1,
                    ..r3_p2.clone()
                },
                1_700_003_601,
            )
            .unwrap();
        store
            .record_ranking_row(
                s2,
                &RankingRow {
                    rank: 2,
                    profile_icon: Some(icon_c.clone()),
                    ..r1_blue.clone()
                },
                1_700_003_602,
            )
            .unwrap();
        store
            .record_ranking_row(
                s2,
                &RankingRow {
                    rank: 3,
                    plate: Some(p3),
                    profile_icon: Some(icon_b),
                    d1: ExposedUnit {
                        student: 10042,
                        star: Some(5),
                        weapon: Some(1),
                    },
                    sp1: None,
                    sp2: None,
                },
                1_700_003_603,
            )
            .unwrap();

        let snap2 = store.latest_ranking().unwrap();
        assert_eq!(snap2.session_id, Some(s2));
        assert_eq!(snap2.entries.len(), 3);
        assert_eq!(
            (
                snap2.entries[0].rank,
                snap2.entries[0].previous_rank,
                snap2.entries[0].rank_delta,
                snap2.entries[0].is_new
            ),
            (1, Some(3), Some(2), false),
            "p2 climbed +2"
        );
        assert_eq!(
            (
                snap2.entries[1].rank,
                snap2.entries[1].previous_rank,
                snap2.entries[1].rank_delta,
                snap2.entries[1].is_new
            ),
            (2, Some(1), Some(-1), false),
            "p1 dropped -1"
        );
        assert_eq!(
            store.player_icon(p1_id).unwrap(),
            Some(icon_c),
            "p1 profile icon updated when changed"
        );
        assert_eq!(
            (
                snap2.entries[2].rank,
                snap2.entries[2].previous_rank,
                snap2.entries[2].rank_delta,
                snap2.entries[2].is_new
            ),
            (3, None, None, true),
            "p3 newly entered top 100"
        );

        let history = store.player_rank_history(p1_id, 10).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].rank, 2);
        assert_eq!(history[1].rank, 1);
    }

    #[test]
    fn detail_first_and_list_first_paths_auto_link_battles_and_connect_boundary_chains() {
        let store = store();
        let set_seen = |id: i64, epoch: i64| {
            store
                .0
                .execute(
                    "UPDATE battles SET seen_at = datetime(?2, 'unixepoch', 'localtime') WHERE id = ?1",
                    [id, epoch],
                )
                .unwrap();
        };
        let attack_battle = |opp_strokes: u32, won: bool, dmg: u32| Battle {
            attacker: party(1, 10000, dmg),
            defender: party(opp_strokes, 20000, dmg + 10),
            attacker_won: won,
            user_attacked: true,
        };
        let list_row = |opp_strokes: Option<u32>, attacked: bool, won: bool, minutes: u32| {
            Some(Row {
                attacked,
                won,
                opponent: opp_strokes.map(plate),
                ago: Ago {
                    count: minutes,
                    unit: Unit::Minute,
                },
            })
        };

        // 1. Seed an existing 2-row chain via "list first -> detail opened":
        //    R_old0 (opp 2, 15m ago) -> R_old1 (opp 3, 20m ago).
        let clock = 1_796_700_000i64;
        let seeded = store
            .see(
                &[
                    list_row(Some(2), true, true, 15),
                    list_row(Some(3), true, false, 20),
                ],
                &[None; 2],
                &[true; 2],
                Some(clock),
                clock,
            )
            .unwrap();
        let r_old0 = seeded.rows[0].row.expect("r_old0").id;
        let r_old1 = seeded.rows[1].row.expect("r_old1").id;
        assert_eq!(above(&store, &[r_old0, r_old1]), [None, Some(r_old0)]);
        // Save R_old0's battle via explicit link (list -> detail), and save R_old1's battle
        // WITHOUT explicit link (simulating missed press-ring) to verify re-observation links it.
        let b_old0 = store.keep(&attack_battle(2, true, 100)).unwrap().id;
        set_seen(b_old0, clock - 15 * 60 - 20);
        store.link(r_old0, b_old0).unwrap();
        let b_old1 = store.keep(&attack_battle(3, false, 200)).unwrap().id;
        set_seen(b_old1, clock - 20 * 60 - 20);

        // 2. Detail-first path with 2 new battles added above the existing chain:
        //    B_new1 (opp 4, 2m ago) and B_new0 (opp 5, 0m ago) are saved BEFORE opening the list.
        let b_new1 = store.keep(&attack_battle(4, true, 300)).unwrap().id;
        set_seen(b_new1, clock - 2 * 60 - 10);
        let b_new0 = store.keep(&attack_battle(5, true, 400)).unwrap().id;
        set_seen(b_new0, clock - 15);

        // 3. Open the list showing [B_new0 (0m), B_new1 (2m), R_old0 (15m)] (only 1 edge row
        //    of the existing chain is visible!).
        let top = store
            .see(
                &[
                    list_row(Some(5), true, true, 0),
                    list_row(Some(4), true, true, 2),
                    list_row(Some(2), true, true, 15),
                ],
                &[None; 3],
                &[true; 3],
                Some(clock),
                clock,
            )
            .unwrap();
        let r_new0 = top.rows[0].row.expect("r_new0");
        let r_new1 = top.rows[1].row.expect("r_new1");
        let r_edge = top.rows[2].row.expect("r_edge");
        assert!(r_new0.sure && r_new1.sure && r_edge.sure);
        assert_eq!(r_edge.id, r_old0);
        assert_eq!(
            (r_new0.battle, r_new1.battle, r_edge.battle),
            (Some(b_new0), Some(b_new1), Some(b_old0)),
            "detail-first battles auto-link and mark read immediately"
        );
        assert_eq!(
            top.rows.iter().map(|s| s.read).collect::<Vec<_>>(),
            vec![Some(true), Some(true), Some(true)]
        );
        assert_eq!(
            above(&store, &[r_new0.id, r_new1.id, r_old0, r_old1]),
            [None, Some(r_new0.id), Some(r_new1.id), Some(r_old0)],
            "2+ new rows connect seamlessly to the existing chain in one continuous run"
        );
        assert_eq!(
            top.below.map(|b| b.id),
            Some(r_old1),
            "edge-cut row below confirmed boundary is exposed"
        );

        // 4. Scrolling down to [R_old0, R_old1] also auto-links the previously unlinked B_old1.
        let down = store
            .see(
                &[
                    list_row(Some(2), true, true, 15),
                    list_row(Some(3), true, false, 20),
                ],
                &[Some(r_old0), None],
                &[true; 2],
                Some(clock),
                clock,
            )
            .unwrap();
        assert_eq!(down.rows[1].row.expect("r_old1").battle, Some(b_old1));
        assert_eq!(down.rows[1].read, Some(true));
        // Every battle now has a `fought` time from its linked list_row.
        assert!(store.battles().unwrap().iter().all(|b| b.fought.is_some()));
    }

    #[test]
    fn ambiguous_consecutive_anonymous_and_since_none_never_mislink_or_corrupt_chain() {
        let store = store();
        let set_seen = |id: i64, epoch: i64| {
            store
                .0
                .execute(
                    "UPDATE battles SET seen_at = datetime(?2, 'unixepoch', 'localtime') WHERE id = ?1",
                    [id, epoch],
                )
                .unwrap();
        };
        let clock = 1_796_710_000i64;
        let atk = |opp: Option<u32>, dmg: u32| Battle {
            attacker: party(1, 10000, dmg),
            defender: Party {
                plate: opp.map(plate),
                ..party(2, 20000, dmg + 10)
            },
            attacker_won: true,
            user_attacked: true,
        };
        let list_row = |opp: Option<u32>, minutes: u32| {
            Some(Row {
                attacked: true,
                won: true,
                opponent: opp.map(plate),
                ago: Ago {
                    count: minutes,
                    unit: Unit::Minute,
                },
            })
        };

        // Case A: Two close consecutive battles against the same opponent (opp 4) saved in
        // `battles` within overlapping minute ranges -> neither list row may guess-link.
        let b_a1 = store.keep(&atk(Some(4), 100)).unwrap().id;
        let b_a2 = store.keep(&atk(Some(4), 200)).unwrap().id;
        set_seen(b_a1, clock - 45);
        set_seen(b_a2, clock - 15);
        let close = store
            .see(
                &[list_row(Some(4), 0), list_row(Some(4), 1)],
                &[None; 2],
                &[true; 2],
                Some(clock),
                clock,
            )
            .unwrap();
        assert_eq!(
            close.rows.iter().map(|s| s.read).collect::<Vec<_>>(),
            vec![Some(false), Some(false)],
            "close consecutive fights against same opponent stay unlinked"
        );
        assert!(close.rows.iter().all(|s| s.row.unwrap().battle.is_none()));

        // Case B: Two overlapping anonymous rows with only 1 unlinked anonymous battle ->
        // bijective uniqueness holds both unlinked.
        let b_anon = store.keep(&atk(None, 300)).unwrap().id;
        set_seen(b_anon, clock - 600);
        let anon = store
            .see(
                &[list_row(None, 10), list_row(None, 10)],
                &[None; 2],
                &[true; 2],
                Some(clock),
                clock,
            )
            .unwrap();
        assert_eq!(
            anon.rows.iter().map(|s| s.read).collect::<Vec<_>>(),
            vec![Some(false), Some(false)],
            "duplicate anonymous rows must not steal single anonymous battle"
        );

        // Case C: `since = None` (list open before Rio started) with an unlinked battle
        // and existing rows -> zero new `list_rows`, zero auto-links, zero chain mutations.
        let rows_before = store.listed(0).unwrap();
        let b_unseen = store.keep(&atk(Some(6), 400)).unwrap().id;
        set_seen(b_unseen, clock - 30);
        let open_before = store
            .see(
                &[list_row(Some(6), 0), list_row(Some(4), 0)],
                &[None; 2],
                &[true; 2],
                None,
                clock,
            )
            .unwrap();
        assert_eq!(open_before.rows[0].row, None);
        assert_eq!(
            store.listed(0).unwrap(),
            rows_before,
            "since = None must never insert rows, auto-link, or mutate chains"
        );
    }

    #[test]
    fn chain_monotonicity_and_seen_at_tighten_across_all_update_paths() {
        let store = store();
        let range_of = |store: &Store, id: i64| -> (i64, i64) {
            store
                .listed(0)
                .unwrap()
                .into_iter()
                .find(|r| r.id == id)
                .expect("row exists")
                .range
        };
        let p1 = store.opponent(Some(&plate(1))).unwrap();
        let p2 = store.opponent(Some(&plate(2))).unwrap();
        let p3 = store.opponent(Some(&plate(3))).unwrap();
        let sighting = |opp: Option<i64>, range: (i64, i64)| Sighting {
            fight: Fight {
                attacked: true,
                won: true,
                opponent: opp,
            },
            range,
        };

        // 1. `join`: connecting a wide upper row ("1 day ago") above a narrow lower row
        //    immediately propagates `lower.earliest` upward; joining a narrow top row above
        //    propagates `upper.latest` downward.
        let r_top = store.list(&sighting(p1, (100_000, 100_300))).unwrap();
        let r_mid = store.list(&sighting(p2, (50_000, 136_400))).unwrap();
        let r_bot = store.list(&sighting(p3, (100_000, 100_060))).unwrap();
        store.join(r_mid, r_bot).unwrap();
        assert_eq!(range_of(&store, r_mid), (100_000, 136_400));
        store.join(r_top, r_mid).unwrap();
        assert_eq!(range_of(&store, r_mid), (100_000, 100_300));
        assert_eq!(range_of(&store, r_top), (100_000, 100_300));
        assert_eq!(range_of(&store, r_bot), (100_000, 100_060));

        // 2. `narrow` & `tell` re-observation: narrowing `r_top`'s latest propagates down to
        //    `r_mid`; narrowing `r_bot`'s earliest via `tell` propagates up to `r_mid` & `r_top`.
        store.narrow(r_top, (100_000, 100_200)).unwrap();
        assert_eq!(range_of(&store, r_mid), (100_000, 100_200));
        store
            .tell(
                &[
                    Some(sighting(p2, (100_000, 100_200))),
                    Some(sighting(p3, (100_020, 100_060))),
                ],
                &[Some(r_mid), Some(r_bot)],
                &[true; 2],
            )
            .unwrap();
        assert_eq!(range_of(&store, r_bot), (100_020, 100_060));
        assert_eq!(range_of(&store, r_mid), (100_020, 100_200));
        assert_eq!(range_of(&store, r_top), (100_020, 100_200));

        // 3. Explicit `link`: battle `seen_at` caps `latest` on `r_top` and propagates down.
        let b_top = store.keep(&battle(101)).unwrap().id;
        store.set_battle_seen_at_for_test(b_top, 100_120).unwrap();
        store.link(r_top, b_top).unwrap();
        assert_eq!(range_of(&store, r_top), (100_020, 100_120));
        assert_eq!(range_of(&store, r_mid), (100_020, 100_120));
        assert_eq!(range_of(&store, r_bot), (100_020, 100_060));

        // 3b. `link` duplicate consolidation also tightens the surviving stitched chain,
        //     and `link` battle swap tightens both swapped rows' chains.
        let dup_top = store.list(&sighting(p1, (150_000, 153_600))).unwrap();
        let dup_mid = store.list(&sighting(p2, (150_000, 153_600))).unwrap();
        store.join(dup_top, dup_mid).unwrap();
        let b_dup = store.keep(&battle(151)).unwrap().id;
        store.set_battle_seen_at_for_test(b_dup, 150_400).unwrap();
        store.link(dup_mid, b_dup).unwrap();
        let dup_copy = store.list(&sighting(p2, (150_000, 153_600))).unwrap();
        let dup_older = store.list(&sighting(p3, (140_000, 153_600))).unwrap();
        store.join(dup_copy, dup_older).unwrap();
        store.link(dup_copy, b_dup).unwrap();
        // `dup_older` stitched under the surviving `dup_mid` inherits `latest <= 150_400`.
        assert_eq!(range_of(&store, dup_older), (140_000, 150_400));

        // Battle swap between two rows of the same fight tightens both rows' chains.
        let swap_a = store.list(&sighting(p1, (160_000, 163_600))).unwrap();
        let swap_b = store.list(&sighting(p1, (160_000, 163_600))).unwrap();
        let swap_b_child = store.list(&sighting(p3, (155_000, 163_600))).unwrap();
        store.join(swap_b, swap_b_child).unwrap();
        let b_swap1 = store.keep(&battle(161)).unwrap().id;
        let b_swap2 = store.keep(&battle(162)).unwrap().id;
        store.set_battle_seen_at_for_test(b_swap1, 162_000).unwrap();
        store.set_battle_seen_at_for_test(b_swap2, 161_000).unwrap();
        store.link(swap_a, b_swap1).unwrap();
        store.link(swap_b, b_swap2).unwrap();
        // Swapping `b_swap2` onto `swap_a` moves `b_swap1` onto `swap_b` and tightens `swap_a`.
        store.link(swap_a, b_swap2).unwrap();
        assert_eq!(range_of(&store, swap_a), (160_000, 161_000));
        assert_eq!(range_of(&store, swap_b_child), (155_000, 161_000));

        // 4. `join_boundary`: bridging two open chains propagates `seen_at` and monotonicity.
        let c1 = store.list(&sighting(p1, (200_000, 203_600))).unwrap();
        let b_c1 = store.keep(&battle(102)).unwrap().id;
        store.set_battle_seen_at_for_test(b_c1, 200_500).unwrap();
        store.link(c1, b_c1).unwrap();
        assert_eq!(range_of(&store, c1), (200_000, 200_500));
        let c2 = store.list(&sighting(p2, (190_000, 276_400))).unwrap();
        let c3 = store.list(&sighting(p3, (200_100, 200_160))).unwrap();
        store.join(c2, c3).unwrap();
        assert!(store.join_boundary(c1, c2).unwrap());
        assert_eq!(range_of(&store, c1), (200_100, 200_500));
        assert_eq!(range_of(&store, c2), (200_100, 200_500));
        assert_eq!(range_of(&store, c3), (200_100, 200_160));

        // 5. Auto-link via `see`: a detail-first battle caps `latest <= seen_at` and propagates
        //    to the row directly below it in the same frame.
        let clock = 1_796_700_000i64;
        let detail_first = Battle {
            attacker: party(1, 10000, 203),
            defender: party(4, 20000, 213),
            attacker_won: true,
            user_attacked: true,
        };
        let b_auto = store.keep(&detail_first).unwrap().id;
        store
            .set_battle_seen_at_for_test(b_auto, clock - 5_000)
            .unwrap();
        let auto_sights = store
            .see(
                &[
                    Some(Row {
                        attacked: true,
                        won: true,
                        opponent: Some(plate(4)),
                        ago: Ago {
                            count: 1,
                            unit: Unit::Hour,
                        },
                    }),
                    Some(Row {
                        attacked: true,
                        won: true,
                        opponent: Some(plate(5)),
                        ago: Ago {
                            count: 1,
                            unit: Unit::Hour,
                        },
                    }),
                ],
                &[None; 2],
                &[true; 2],
                Some(clock),
                clock,
            )
            .unwrap();
        let r_auto_top = auto_sights.rows[0].row.expect("auto top");
        let r_auto_bot = auto_sights.rows[1].row.expect("auto bot");
        assert_eq!(r_auto_top.battle, Some(b_auto));
        assert_eq!(
            range_of(&store, r_auto_top.id),
            (clock - 7200, clock - 5000)
        );
        assert_eq!(
            range_of(&store, r_auto_bot.id),
            (clock - 7200, clock - 5000)
        );

        // 6. Legacy DB opened with `Store::prepared` tightens existing untightened chains.
        let legacy = Store::open(Path::new(":memory:")).unwrap();
        let lp1 = legacy.opponent(Some(&plate(1))).unwrap();
        let lp2 = legacy.opponent(Some(&plate(2))).unwrap();
        let lb = legacy.keep(&battle(301)).unwrap().id;
        legacy.set_battle_seen_at_for_test(lb, 300_200).unwrap();
        legacy
            .0
            .execute(
                "INSERT INTO list_rows (id, above, attacked, won, opponent, earliest, latest, battle)
                 VALUES (10, NULL, 1, 1, ?1, 290000, 310000, ?3),
                        (11, 10,   1, 1, ?2, 300050, 310000, NULL)",
                rusqlite::params![lp1, lp2, lb],
            )
            .unwrap();
        let reopened = Store::prepared(legacy.0).unwrap();
        assert_eq!(range_of(&reopened, 10), (300_050, 300_200));
        assert_eq!(range_of(&reopened, 11), (300_050, 300_200));
    }

    #[test]
    fn chain_tightening_preserves_valid_bounds_on_skew_unlinked_standalone_and_empty_tables() {
        // Empty table opens cleanly.
        let empty = Store::prepared(rusqlite::Connection::open_in_memory().unwrap()).unwrap();
        assert!(empty.listed(0).unwrap().is_empty());

        let store = store();
        let range_of = |id: i64| -> (i64, i64) {
            store
                .listed(0)
                .unwrap()
                .into_iter()
                .find(|r| r.id == id)
                .expect("row exists")
                .range
        };
        let sighting = |range: (i64, i64)| Sighting {
            fight: Fight {
                attacked: false,
                won: true,
                opponent: None,
            },
            range,
        };

        // Standalone unlinked row stays unchanged.
        let standalone = store.list(&sighting((50_000, 53_600))).unwrap();
        assert_eq!(range_of(standalone), (50_000, 53_600));

        // Standalone linked row whose `seen_at` is earlier than `earliest` (clock skew)
        // keeps its existing valid range instead of inverting.
        let skewed_row = store.list(&sighting((60_000, 60_060))).unwrap();
        let b_skew = store.keep(&battle(401)).unwrap().id;
        store.set_battle_seen_at_for_test(b_skew, 59_950).unwrap();
        store.link(skewed_row, b_skew).unwrap();
        assert_eq!(range_of(skewed_row), (60_000, 60_060));

        // Adjacent SLACK-inverted chain (`lower.earliest > upper.latest`) keeps both ranges intact.
        let upper = store.list(&sighting((70_000, 70_050))).unwrap();
        let lower = store.list(&sighting((70_060, 70_120))).unwrap();
        store.join(upper, lower).unwrap();
        assert_eq!(range_of(upper), (70_000, 70_050));
        assert_eq!(range_of(lower), (70_060, 70_120));
    }

    #[test]
    fn chain_and_seen_at_tightening_feeds_battles_and_defense_battles() {
        use crate::defense::{self, Period};

        let store = store();
        let me_plate = plate(1);
        let opp_plate = plate(2);
        let base_t = 1_765_000_000i64;

        // Defense loss against an anonymous attacker, initially observed as a wide "1 day ago"
        // row (86,400s wide -> excluded from 2h defense hourly stats).
        let def_loss = Battle {
            attacker: Party {
                plate: None,
                team: party(3, 10000, 501).team,
            },
            defender: Party {
                plate: Some(me_plate),
                team: party(1, 20000, 511).team,
            },
            attacker_won: true,
            user_attacked: false,
        };
        let b_loss = store.keep(&def_loss).unwrap().id;
        // Detail was opened 300s after `base_t` (e.g., result / early detail view).
        store
            .set_battle_seen_at_for_test(b_loss, base_t + 300)
            .unwrap();

        // Row for `b_loss`: 1-day-wide range spanning `[base_t - 40_000, base_t + 46_400]`.
        let r_loss = store
            .list(&Sighting {
                fight: Fight {
                    attacked: false,
                    won: false,
                    opponent: None,
                },
                range: (base_t - 40_000, base_t + 46_400),
            })
            .unwrap();
        // Adjacent older row directly below `r_loss`, narrowly observed around `base_t - 300`.
        let opp_id = store.opponent(Some(&opp_plate)).unwrap();
        let r_older = store
            .list(&Sighting {
                fight: Fight {
                    attacked: true,
                    won: true,
                    opponent: opp_id,
                },
                range: (base_t - 300, base_t - 240),
            })
            .unwrap();

        // Before linking & joining, `r_loss` is 86,400s wide.
        store.link(r_loss, b_loss).unwrap();
        // After linking, `seen_at` caps `latest` to `base_t + 300`, still 40,300s wide (> 2h).
        let before_join = store.defense_battles().unwrap();
        let report_before = defense::analyze(&before_join, Period::All, base_t + 1000);
        assert_eq!(report_before.overall_hourly.timed, 0);
        assert_eq!(report_before.overall_hourly.too_wide, 1);

        // Joining `r_loss -> r_older` propagates `earliest = base_t - 300` upward, tightening
        // `r_loss` to `[base_t - 300, base_t + 300]` (600s wide <= 2h).
        store.join(r_loss, r_older).unwrap();

        // 1. `Store::battles` reflects the tightened 600s window.
        let battles = store.battles().unwrap();
        let fought = battles[0].fought.as_ref().expect("fought time present");
        assert_eq!(fought.within, 600);

        // 2. `Store::defense_battles` + `defense::analyze` now includes the battle in hourly stats.
        let def_battles = store.defense_battles().unwrap();
        let report_after = defense::analyze(&def_battles, Period::All, base_t + 1000);
        assert_eq!(report_after.overall_hourly.timed, 1);
        assert_eq!(report_after.overall_hourly.too_wide, 0);
    }

    #[test]
    fn existing_db_with_legacy_deduction_tables_opens_cleanly_and_preserves_data() {
        use crate::ranking::{ExposedUnit, RankingRow};

        let path = std::env::temp_dir().join(format!(
            "rio-legacy-deduction-compat-{}-{:?}.db",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&path);

        let now = 1_765_000_000i64;
        let me_plate = plate(1);
        let rival_plate = plate(2);
        let anon_defense = [13010, 10037, 10062, 10006, 20008, 20016];
        let rival_defense = [13010, 10005, 10062, 10006, 20008, 20016];
        let my_attack = [10011, 10022, 10033, 10044, 20001, 20002];

        // 1. Seed a realistic database on disk, then add populated legacy `deduction_notes` and
        //    `tentative_links` tables exactly as earlier versions created them.
        {
            let store = Store::open(&path).unwrap();
            let b_anon = store
                .keep(&Battle {
                    attacker: Party {
                        plate: Some(me_plate.clone()),
                        team: std::array::from_fn(|i| Fighter {
                            student: my_attack[i],
                            damage: 100 + i as u32,
                        }),
                    },
                    defender: Party {
                        plate: None,
                        team: std::array::from_fn(|i| Fighter {
                            student: anon_defense[i],
                            damage: 200 + i as u32,
                        }),
                    },
                    attacker_won: true,
                    user_attacked: true,
                })
                .unwrap();
            let list_anon = store
                .list(&Sighting {
                    fight: Fight {
                        attacked: true,
                        won: true,
                        opponent: None,
                    },
                    range: (now - 10 * 60, now - 9 * 60),
                })
                .unwrap();
            store.link(list_anon, b_anon.id).unwrap();

            let b_named = store
                .keep(&Battle {
                    attacker: Party {
                        plate: Some(rival_plate.clone()),
                        team: std::array::from_fn(|i| Fighter {
                            student: my_attack[i],
                            damage: 300 + i as u32,
                        }),
                    },
                    defender: Party {
                        plate: Some(me_plate.clone()),
                        team: std::array::from_fn(|i| Fighter {
                            student: rival_defense[i],
                            damage: 400 + i as u32,
                        }),
                    },
                    attacker_won: false,
                    user_attacked: false,
                })
                .unwrap();
            let rival_id = store.known(&rival_plate).unwrap().unwrap();
            store.name(rival_id, "SynthRival").unwrap();

            let s1 = store.start_ranking_session(now - 3600).unwrap();
            store
                .record_ranking_row(
                    s1,
                    &RankingRow {
                        rank: 2,
                        plate: Some(rival_plate.clone()),
                        profile_icon: None,
                        d1: ExposedUnit {
                            student: 13010,
                            star: Some(5),
                            weapon: Some(3),
                        },
                        sp1: None,
                        sp2: None,
                    },
                    now - 3600,
                )
                .unwrap();
            let s2 = store.start_ranking_session(now).unwrap();
            store
                .record_ranking_row(
                    s2,
                    &RankingRow {
                        rank: 1,
                        plate: Some(rival_plate.clone()),
                        profile_icon: None,
                        d1: ExposedUnit {
                            student: 13010,
                            star: Some(5),
                            weapon: Some(3),
                        },
                        sp1: Some(ExposedUnit {
                            student: 20008,
                            star: Some(5),
                            weapon: None,
                        }),
                        sp2: Some(ExposedUnit {
                            student: 20016,
                            star: Some(5),
                            weapon: Some(2),
                        }),
                    },
                    now,
                )
                .unwrap();
            store
                .record_ranking_row(
                    s2,
                    &RankingRow {
                        rank: 2,
                        plate: None,
                        profile_icon: None,
                        d1: ExposedUnit {
                            student: 13010,
                            star: Some(5),
                            weapon: Some(4),
                        },
                        sp1: None,
                        sp2: None,
                    },
                    now,
                )
                .unwrap();

            // Inject legacy deduction tables and records directly.
            store
                .0
                .execute_batch(
                    "CREATE TABLE IF NOT EXISTS deduction_notes (
                         target_key TEXT PRIMARY KEY,
                         note TEXT NOT NULL,
                         updated_at TEXT NOT NULL DEFAULT (datetime('now', 'localtime'))
                     );
                     CREATE TABLE IF NOT EXISTS tentative_links (
                         target_key TEXT PRIMARY KEY,
                         player_id INTEGER NOT NULL REFERENCES players (id) ON DELETE CASCADE,
                         updated_at TEXT NOT NULL DEFAULT (datetime('now', 'localtime'))
                     );
                     CREATE INDEX IF NOT EXISTS idx_tentative_links_player
                         ON tentative_links (player_id);",
                )
                .unwrap();
            store
                .0
                .execute(
                    "INSERT INTO deduction_notes (target_key, note) VALUES (?1, ?2), (?3, ?4)",
                    rusqlite::params![
                        format!("battle:{}:defender", b_anon.id),
                        "legacy battle note",
                        format!("ranking:{s2}:2"),
                        "legacy ranking note",
                    ],
                )
                .unwrap();
            store
                .0
                .execute(
                    "INSERT INTO tentative_links (target_key, player_id) VALUES (?1, ?2)",
                    rusqlite::params![format!("battle:{}:defender", b_anon.id), rival_id],
                )
                .unwrap();
            assert!(b_named.id > 0);
        }

        // 2. Re-open via `Store::open` and verify all maintained features work with zero errors.
        {
            let reopened = Store::open(&path).unwrap();

            // Battle history & defense research
            let battles = reopened.battles().unwrap();
            assert_eq!(battles.len(), 2);
            let defense_battles = reopened.defense_battles().unwrap();
            assert_eq!(defense_battles.len(), 1);

            // Top-100 ranking & rank delta vs prior session
            let ranking = reopened.latest_ranking().unwrap();
            assert_eq!(ranking.entries.len(), 2);
            assert_eq!(ranking.entries[0].rank, 1);
            assert_eq!(ranking.entries[0].rank_delta, Some(1));
            assert_eq!(
                ranking.entries[0]
                    .player
                    .as_ref()
                    .and_then(|p| p.name.as_deref()),
                Some("SynthRival")
            );
            assert!(ranking.entries[1].player.is_none());

            // Existing 30-minute `AGAIN` rule for anonymous opponent counsel
            let front = Front {
                first: 13010,
                specials: [20008, 20016],
            };
            let counsel = reopened
                .counsel_with(
                    &front,
                    Who::Hidden,
                    now,
                    crate::sheet::SheetBiasPolicy::Exclude,
                )
                .unwrap();
            assert!(
                !counsel.likely.is_empty(),
                "recent anonymous battle must still produce counsel"
            );
            assert_eq!(
                counsel.likely[0].rest,
                [anon_defense[1], anon_defense[2], anon_defense[3]]
            );
            assert!(
                counsel.likely[0].again.is_some(),
                "30-minute AGAIN anonymous counsel must remain intact"
            );

            // Legacy deduction tables and their records must remain intact (never destructively dropped).
            let notes_count: i64 = reopened
                .0
                .query_row("SELECT COUNT(*) FROM deduction_notes", [], |r| r.get(0))
                .unwrap();
            let links_count: i64 = reopened
                .0
                .query_row("SELECT COUNT(*) FROM tentative_links", [], |r| r.get(0))
                .unwrap();
            assert_eq!(notes_count, 2);
            assert_eq!(links_count, 1);
        }

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn confidence_ranking_puts_proven_multi_battle_attacks_ahead_of_one_win_noise() {
        use crate::sheet::SheetBiasPolicy;
        use crate::store::SheetRecord;

        let sheet_tried = |first: i64, sw: u32, sb: u32, bw: u32, bb: u32| Tried {
            attack: [first, 10001, 10002, 10003, 10004, 10005],
            wins: 0,
            battles: 0,
            registered: false,
            reported: None,
            sheet: Some(SheetRecord {
                stats_battles: sb,
                stats_wins: sw,
                biased_battles: bb,
                biased_wins: bw,
                video_urls: Vec::new(),
            }),
        };

        let attacks = vec![
            tried(1, (1, 1), None, false), // 1戦1勝
            tried(2, (5, 6), None, false), // 6戦5勝
            tried(3, (4, 5), None, false), // 5戦4勝
            tried(4, (5, 7), None, false), // 7戦5勝
            tried(5, (2, 3), None, false), // 3戦2勝
            tried(6, (2, 2), None, false), // 2戦2勝
            tried(7, (1, 2), None, false), // 2戦1勝
            sheet_tried(8, 1, 1, 0, 0),    // シート 1戦1勝
            sheet_tried(9, 0, 0, 1, 1),    // シート参考 1戦1勝 (biased)
            tried(10, (0, 1), None, true), // 1戦0勝 (registered)
            tried(11, (0, 0), None, true), // unrated registered
        ];
        let order = firsts(ranked_with(attacks, SheetBiasPolicy::Weighted));
        let pos = |id: i64| order.iter().position(|&x| x == id).unwrap();

        // Proven multi-battle records must all beat 1-win noise (own, sheet, biased).
        assert!(pos(2) < pos(6), "6戦5勝 should outrank 2戦2勝: {order:?}");
        assert!(pos(2) < pos(1), "6戦5勝 should outrank 1戦1勝: {order:?}");
        assert!(pos(3) < pos(1), "5戦4勝 should outrank 1戦1勝: {order:?}");
        assert!(pos(4) < pos(1), "7戦5勝 should outrank 1戦1勝: {order:?}");
        assert!(pos(5) < pos(1), "3戦2勝 should outrank 1戦1勝: {order:?}");
        assert!(
            pos(5) < pos(8),
            "3戦2勝 should outrank sheet 1戦1勝: {order:?}"
        );
        assert!(
            pos(5) < pos(9),
            "3戦2勝 should outrank biased 1戦1勝: {order:?}"
        );
        // 1戦1勝 still outranks 2戦1勝 (50%), 1戦0勝 (0%), and unrated.
        assert!(pos(1) < pos(7), "1戦1勝 should outrank 2戦1勝: {order:?}");
        assert!(pos(7) < pos(10), "2戦1勝 should outrank 1戦0勝: {order:?}");
        assert!(
            pos(10) < pos(11),
            "rated 1戦0勝 should outrank unrated: {order:?}"
        );
    }

    #[test]
    fn cloned_user_defense_surfaces_challenger_wins_and_losses_in_counsel() {
        use crate::{
            sheet::{ParseResult, SheetBattle, SheetBiasPolicy},
            view,
        };

        let store = store();
        let def_second = 20001;
        let defense = [20000, def_second, 20002, 20003, 20004, 20005];
        let mut dmg = 1000u32;
        let mut next_dmg = || {
            dmg += 100;
            dmg
        };

        // 1. Challengers attack the user's own defense (`user_attacked = false`, `defender = me`).
        //    - Challenger A (11000): 6 battles (5 wins = defense losses, 1 loss = defense win) -> 6戦5勝
        //    - Challenger B (12000): 3 battles (2 wins, 1 loss) -> 3戦2勝
        //    - Challenger C (13000): 2 battles (0 wins, 2 losses = user held twice) -> 2戦0勝
        //    - Anonymous challenger D (14000): 2 battles (1 win, 1 loss) -> 2戦1勝
        let mut record_defense = |atk_first: i64, atk_won: bool, anon: bool, days: i64| {
            let mut b = attacked(next_dmg(), def_second);
            b.attacker.team[0].student = atk_first;
            b.attacker_won = atk_won;
            if anon {
                b.attacker.plate = None;
            }
            days_ago(&store, days, &b);
        };
        for won in [true, true, true, true, true, false] {
            record_defense(11000, won, false, 10);
        }
        for won in [true, true, false] {
            record_defense(12000, won, false, 10);
        }
        for won in [false, false] {
            record_defense(13000, won, false, 10);
        }
        for won in [true, false] {
            record_defense(14000, won, true, 10);
        }

        // 2. Rival (plate 5) clones the user's defense; user attacks rival with 5 distinct 1戦1勝 teams
        //    plus 1 loss-only team (15999) and 1 loss on a sheet-winning team (16000).
        for i in 0..5 {
            let mut b = against(next_dmg(), 5, def_second);
            b.attacker.team[0].student = 15000 + i;
            b.attacker_won = true;
            days_ago(&store, 1, &b);
        }
        let mut user_loss = against(next_dmg(), 5, def_second);
        user_loss.attacker.team[0].student = 15999;
        user_loss.attacker_won = false;
        days_ago(&store, 1, &user_loss);

        let mut sheet_loss = against(next_dmg(), 5, def_second);
        sheet_loss.attacker.team[0].student = 16000;
        sheet_loss.attacker_won = false;
        days_ago(&store, 1, &sheet_loss);

        let sheet_atk_with_loss = [16000, 10001, 10002, 10003, 10004, 10005];
        let sheet_atk_pure = [16001, 10001, 10002, 10003, 10004, 10005];
        let mk_sheet = |attack, fp: &str| SheetBattle {
            attack,
            defense,
            attacker_won: true,
            video_url: None,
            note: None,
            version: Some(fp.to_owned()),
            stats: true,
            fingerprint: fp.to_owned(),
        };
        store
            .import_sheet_battles(
                "https://example.com/sheet.csv",
                &ParseResult {
                    battles: vec![
                        mk_sheet(sheet_atk_with_loss, "s1"),
                        mk_sheet(sheet_atk_with_loss, "s2"),
                        mk_sheet(sheet_atk_with_loss, "s3"),
                        mk_sheet(sheet_atk_pure, "p1"),
                        mk_sheet(sheet_atk_pure, "p2"),
                        mk_sheet(sheet_atk_pure, "p3"),
                    ],
                    duplicates: 0,
                    skipped: 0,
                    unresolved: Vec::new(),
                },
                NOW,
            )
            .unwrap();

        // Raw `attacks_with` must count ALL wins AND losses across both user attacks & defense challengers.
        let raw = store
            .attacks_with(defense, SheetBiasPolicy::Weighted)
            .unwrap();
        let stats_of = |first: i64| {
            raw.iter()
                .find(|t| t.attack[0] == first)
                .map(|t| (t.wins, t.battles))
        };
        assert_eq!(stats_of(11000), Some((5, 6)), "challenger A: 6戦5勝");
        assert_eq!(stats_of(12000), Some((2, 3)), "challenger B: 3戦2勝");
        assert_eq!(
            stats_of(13000),
            Some((0, 2)),
            "challenger C: 2戦0勝 (defense holds counted)"
        );
        assert_eq!(
            stats_of(14000),
            Some((1, 2)),
            "anonymous challenger D: 2戦1勝"
        );
        assert_eq!(stats_of(15999), Some((0, 1)), "user loss-only: 1戦0勝");
        assert_eq!(
            stats_of(16000),
            Some((0, 1)),
            "user loss on sheet team: 1戦0勝"
        );

        // Counsel for rival using the cloned defense:
        let counsel = store
            .counsel_with(
                &FRONT,
                Who::Named(&plate(5)),
                NOW,
                SheetBiasPolicy::Weighted,
            )
            .unwrap();
        let likely = counsel
            .likely
            .iter()
            .find(|l| l.rest == [def_second, 20002, 20003])
            .expect("cloned defense is in likely");
        let offered: Vec<i64> = view::offered(&likely.attacks, None, &[])
            .into_iter()
            .map(|(t, _)| t.attack[0])
            .collect();

        // Top 5 MUST include proven challengers (6戦5勝, 3戦2勝) ahead of 1戦1勝 noise,
        // and MUST NOT include 0-win attacks (13000, 15999).
        assert_eq!(
            offered[0], 11000,
            "6戦5勝 challenger must rank #1: {offered:?}"
        );
        assert!(
            offered.contains(&12000),
            "3戦2勝 challenger must appear in top 5 ahead of 1戦1勝: {offered:?}"
        );
        assert!(
            !likely
                .attacks
                .iter()
                .any(|t| t.attack[0] == 13000 || t.attack[0] == 15999),
            "0-win attacks must not be recommended"
        );
        // The team with a user loss (1戦0勝 + シート 3戦3勝) must rank strictly below pure シート 3戦3勝.
        let pos_all = |first: i64| {
            likely
                .attacks
                .iter()
                .position(|t| t.attack[0] == first)
                .unwrap()
        };
        assert!(
            pos_all(16001) < pos_all(16000),
            "user loss must penalize ranking vs pure sheet 3戦3勝"
        );
    }

    #[test]
    fn active_user_defense_and_trend_outrank_stale_manual_registrations() {
        let store = store();
        let def = |second: i64| [20000, second, 20002, 20003, 20004, 20005];
        // Six stale manual registrations with zero real battles behind the same front.
        for second in 70..76 {
            store
                .register(
                    [10000 + second, 10001, 10002, 10003, 10004, 10005],
                    def(second),
                    &bare(),
                )
                .unwrap();
        }
        // User's active defense (79) attacked 2 days ago, and another player's trend defense (78)
        // fought 1 day ago: both MUST appear in `likely` ahead of stale battle-less registrations.
        days_ago(&store, 2, &attacked(100, 79));
        days_ago(&store, 1, &against(200, 3, 78));

        let counsel = store.counsel(&FRONT, Who::Untold, NOW).unwrap();
        let summary: Vec<(i64, Ground, bool)> = counsel
            .likely
            .iter()
            .map(|l| (l.rest[0], l.ground, l.mine))
            .collect();
        assert_eq!(summary.len(), super::SHOWN);
        assert_eq!(summary[0], (78, Ground::Trend, false));
        assert_eq!(summary[1], (79, Ground::Trend, true));
        // Remaining 3 slots hold the newest manual registrations (`ORDER BY MAX(id) DESC`).
        assert_eq!(
            &summary[2..],
            [
                (75, Ground::Registered, false),
                (74, Ground::Registered, false),
                (73, Ground::Registered, false),
            ]
        );
    }

    #[test]
    fn own_real_battles_beat_tied_external_sheet_records_despite_newer_import_timestamp() {
        use crate::sheet::{ParseResult, SheetBattle, SheetBiasPolicy};

        let store = store();
        let defense = [20000, 81, 20002, 20003, 20004, 20005];
        let own_3_2 = [11001, 10001, 10002, 10003, 10004, 10005];
        let sheet_6_4 = [11002, 10001, 10002, 10003, 10004, 10005];
        let own_1_1 = [11003, 10001, 10002, 10003, 10004, 10005];
        let sheet_2_2 = [11004, 10001, 10002, 10003, 10004, 10005];

        // Record older own defense battles: 3戦2勝 (wq=8, bq=12) and 1戦1勝 (wq=4, bq=4).
        let mut dmg = 100u32;
        for won in [true, true, false] {
            dmg += 1;
            let mut b = attacked(dmg, 81);
            b.attacker.team[0].student = own_3_2[0];
            b.attacker_won = won;
            days_ago(&store, 20, &b);
        }
        dmg += 1;
        let mut b = attacked(dmg, 81);
        b.attacker.team[0].student = own_1_1[0];
        b.attacker_won = true;
        days_ago(&store, 20, &b);

        // Import newer spreadsheet rows with identical Wilson + weighted quarters:
        // シート 6戦4勝 (wq=8, bq=12) and シート 2戦2勝 (wq=4, bq=4).
        let mk = |attack, won, fp: &str| SheetBattle {
            attack,
            defense,
            attacker_won: won,
            video_url: None,
            note: None,
            version: None,
            stats: true,
            fingerprint: fp.to_owned(),
        };
        store
            .import_sheet_battles(
                "https://example.com/sheet.csv",
                &ParseResult {
                    battles: vec![
                        mk(sheet_6_4, true, "a1"),
                        mk(sheet_6_4, true, "a2"),
                        mk(sheet_6_4, true, "a3"),
                        mk(sheet_6_4, true, "a4"),
                        mk(sheet_6_4, false, "a5"),
                        mk(sheet_6_4, false, "a6"),
                        mk(sheet_2_2, true, "b1"),
                        mk(sheet_2_2, true, "b2"),
                    ],
                    duplicates: 0,
                    skipped: 0,
                    unresolved: Vec::new(),
                },
                NOW,
            )
            .unwrap();

        let ranked = store
            .attacks_with(defense, SheetBiasPolicy::Weighted)
            .unwrap();
        let order: Vec<i64> = ranked.iter().map(|t| t.attack[0]).collect();
        assert_eq!(
            order,
            [own_3_2[0], sheet_6_4[0], own_1_1[0], sheet_2_2[0]],
            "own real battles must win exact Wilson + weighted-battle ties over external sheet rows"
        );
    }
}
