//! Pure deduction helpers for correlating top-100 ranking snapshots, rank transitions,
//! battle history, and user-authored memos / tentative player links.
//!
//! Every output from this module is explicitly speculative (`推定`) and never mutates the
//! confirmed `players` or `battles` tables.

use std::collections::HashMap;

use crate::{
    opponent::Front,
    ranking::ExposedUnit,
    store::{RankingEntry, RankingPlayer, RankingSnapshot},
};

/// Slack added around `[prev_session_epoch, latest_session_epoch]` when matching battle
/// timing windows (accounts for list-row rounding and ranking scroll duration).
pub const WINDOW_SLACK_SECS: i64 = 300;

/// Maximum elapsed seconds between a battle's midpoint and the latest ranking scan for a
/// rank-swap correlation to be reported.
pub const MAX_SWAP_SPAN_SECS: i64 = 12 * 3600;

/// Maximum elapsed seconds for a tight-window rank swap to earn `Confidence::High`.
pub const HIGH_CONFIDENCE_DIFF_SECS: i64 = 3600;

/// Maximum list-row uncertainty width (2 hours) for a battle to qualify as tight-window.
pub const TIGHT_RANGE_WIDTH_SECS: i64 = 2 * 3600;

/// Maximum number of exposed-front candidates returned for the Match tab.
pub const MAX_MATCH_CANDIDATES: usize = 6;

/// Maximum number of exposed-front candidates returned per battle in History.
pub const MAX_BATTLE_CANDIDATES: usize = 3;

/// Which side of a battle record is anonymous.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BattleSide {
    Attacker,
    Defender,
}

impl BattleSide {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Attacker => "attacker",
            Self::Defender => "defender",
        }
    }

    pub fn jp_label(self) -> &'static str {
        match self {
            Self::Attacker => "攻撃",
            Self::Defender => "防衛",
        }
    }
}

/// Stable identifier for an entity that can hold a user memo or tentative link in the
/// dedicated deduction tables (`deduction_notes`, `tentative_links`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TargetKey {
    /// Anonymous side of a recorded battle (`battle:<id>:attacker` / `battle:<id>:defender`).
    Battle { battle_id: i64, side: BattleSide },
    /// A ranking row in a specific ranking session (`ranking:<session_id>:<rank>`).
    RankingRow { session_id: i64, rank: u32 },
    /// A known named player (`player:<id>`), used for cross-session memos.
    Player(i64),
}

impl TargetKey {
    /// Serializes this key for storage in `deduction_notes` / `tentative_links`.
    pub fn as_db_key(&self) -> String {
        match self {
            Self::Battle { battle_id, side } => format!("battle:{battle_id}:{}", side.as_str()),
            Self::RankingRow { session_id, rank } => format!("ranking:{session_id}:{rank}"),
            Self::Player(player_id) => format!("player:{player_id}"),
        }
    }
}

/// User-authored memos and tentative player links loaded from SQLite.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeductionAnnotations {
    /// `target_key` -> trimmed memo text.
    pub notes: HashMap<String, String>,
    /// `target_key` -> tentatively linked known player (including profile icon if known).
    pub links: HashMap<String, RankingPlayer>,
}

impl DeductionAnnotations {
    pub fn note(&self, key: &TargetKey) -> Option<&str> {
        self.notes.get(&key.as_db_key()).map(String::as_str)
    }

    pub fn link(&self, key: &TargetKey) -> Option<&RankingPlayer> {
        self.links.get(&key.as_db_key())
    }
}

/// Minimal battle record with timing bounds for pure deduction correlation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimedBattle {
    pub id: i64,
    pub attacker_id: Option<i64>,
    pub defender_id: Option<i64>,
    pub attacker_won: bool,
    pub user_attacked: Option<bool>,
    pub attack: [i64; 6],
    pub defense: [i64; 6],
    /// Earliest unix epoch seconds when this battle could have occurred.
    pub earliest: i64,
    /// Latest unix epoch seconds when this battle could have occurred.
    pub latest: i64,
    /// Whether timing comes from `list_rows` (as opposed to falling back to `seen_at`).
    pub from_list: bool,
}

impl TimedBattle {
    /// Midpoint of the battle's allowed time range.
    pub fn midpoint(&self) -> i64 {
        self.earliest + (self.latest - self.earliest) / 2
    }

    /// Width of the battle's allowed time range in seconds.
    pub fn width(&self) -> i64 {
        (self.latest - self.earliest).max(0)
    }

    /// Whether the user was on the defending side of this battle.
    pub fn is_user_defense(&self, me: i64) -> bool {
        match self.user_attacked {
            Some(false) => true,
            Some(true) => false,
            None => self.defender_id == Some(me),
        }
    }

    /// Whether the user was on the attacking side of this battle.
    pub fn is_user_attack(&self, me: i64) -> bool {
        match self.user_attacked {
            Some(true) => true,
            Some(false) => false,
            None => self.attacker_id == Some(me),
        }
    }

    /// Exposed defense front (D1 + canonicalized SP1/SP2) of this battle's defender.
    pub fn defense_front(&self) -> Front {
        let mut specials = [self.defense[4], self.defense[5]];
        specials.sort_unstable();
        Front {
            first: self.defense[0],
            specials,
        }
    }
}

/// Determines the primary anonymous side of a battle, if any.
pub fn anon_side(
    attacker_id: Option<i64>,
    defender_id: Option<i64>,
    user_attacked: Option<bool>,
) -> Option<BattleSide> {
    match (attacker_id, defender_id) {
        (None, Some(_)) => Some(BattleSide::Attacker),
        (Some(_), None) => Some(BattleSide::Defender),
        (None, None) => match user_attacked {
            Some(false) => Some(BattleSide::Attacker),
            _ => Some(BattleSide::Defender),
        },
        (Some(_), Some(_)) => None,
    }
}

/// Speculative confidence level for a deduced match (never a confirmed identity).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Confidence {
    High,
    Medium,
    Low,
}

/// Direction of `me`'s rank change between two consecutive ranking sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwapDirection {
    /// User dropped in rank after losing a defense battle against an anonymous attacker.
    DefenseLoss,
    /// User climbed in rank after winning an attack battle against an anonymous defender.
    AttackWin,
}

/// Structured evidence linking a rank swap of `me` across two ranking sessions to a
/// battle against an anonymous player and the anonymous row now holding the vacated rank.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RankSwapEvidence {
    pub direction: SwapDirection,
    pub my_prev_rank: u32,
    pub my_curr_rank: u32,
    pub target_rank: u32,
    pub target_session_id: i64,
    pub battle_id: i64,
    /// Seconds from battle midpoint to the latest ranking observation (`latest_epoch - mid`).
    pub time_diff_secs: i64,
    pub d1: ExposedUnit,
    pub sp1: Option<ExposedUnit>,
    pub sp2: Option<ExposedUnit>,
    /// True when the battle's or opponent's exposed front also matches the target ranking row.
    pub front_matched: bool,
    pub confidence: Confidence,
    pub ranking_note: Option<String>,
    pub ranking_link: Option<RankingPlayer>,
}

/// How closely a ranking entry's exposed defense matches a target `Front` (D1 + 2 SPs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FrontMatchKind {
    /// D1 and both SP1/SP2 are observed and match.
    Full,
    /// D1 and one observed SP match; the other SP was unobserved in the ranking scan.
    D1AndOneSp,
    /// D1 matches and both SPs were unobserved in the ranking scan.
    D1Only,
}

/// A top-100 ranking entry matched against an anonymous opponent's exposed front.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RankingCandidate {
    pub session_id: i64,
    pub rank: u32,
    pub previous_rank: Option<u32>,
    pub rank_delta: Option<i32>,
    pub is_new: bool,
    /// `Some` for a named candidate from the top-100 list; `None` for an anonymous row.
    pub player: Option<RankingPlayer>,
    pub d1: ExposedUnit,
    pub sp1: Option<ExposedUnit>,
    pub sp2: Option<ExposedUnit>,
    pub match_kind: FrontMatchKind,
    pub confidence: Confidence,
    /// User memo on `ranking:<session_id>:<rank>` (anonymous) or `player:<id>` (named).
    pub note: Option<String>,
    /// User tentative link on `ranking:<session_id>:<rank>` (anonymous rows only).
    pub tentative_link: Option<RankingPlayer>,
    /// Attached rank-swap evidence when this exact ranking row is also a rank-swap candidate.
    pub rank_swap: Option<RankSwapEvidence>,
}

/// Deduced hints shown on the Match tab when the recognized opponent is anonymous.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpponentDeduction {
    /// Recent rank-swap candidates (most recent / highest confidence first).
    pub rank_swaps: Vec<RankSwapEvidence>,
    /// Latest top-100 ranking entries whose exposed D1/SP matches the opponent's front.
    pub front_candidates: Vec<RankingCandidate>,
}

impl OpponentDeduction {
    pub fn has_hints(&self) -> bool {
        !self.rank_swaps.is_empty() || !self.front_candidates.is_empty()
    }
}

/// Deduced hints and user annotations for an anonymous battle row in History.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BattleDeduction {
    pub battle_id: i64,
    pub anon_side: BattleSide,
    pub target_key: TargetKey,
    pub note: Option<String>,
    pub tentative_link: Option<RankingPlayer>,
    pub rank_swap: Option<RankSwapEvidence>,
    /// Exposed-front matches against the latest ranking (populated for anonymous defenders).
    pub front_candidates: Vec<RankingCandidate>,
}

/// Checks whether a ranking entry's exposed D1/SP units are consistent with `front`.
/// Any observed SP that contradicts `front.specials` rejects the match.
pub fn match_front(front: Front, entry: &RankingEntry) -> Option<FrontMatchKind> {
    if entry.d1.student != front.first {
        return None;
    }
    let mut target_sps = front.specials;
    target_sps.sort_unstable();
    match (entry.sp1, entry.sp2) {
        (Some(a), Some(b)) => {
            let mut got = [a.student, b.student];
            got.sort_unstable();
            (got == target_sps).then_some(FrontMatchKind::Full)
        }
        (Some(a), None) | (None, Some(a)) => target_sps
            .contains(&a.student)
            .then_some(FrontMatchKind::D1AndOneSp),
        (None, None) => Some(FrontMatchKind::D1Only),
    }
}

/// Finds rank-swap correlations between two consecutive ranking sessions and battles
/// involving anonymous players within that time window.
pub fn detect_rank_swaps(
    latest: &RankingSnapshot,
    previous: Option<&RankingSnapshot>,
    me: Option<i64>,
    battles: &[TimedBattle],
    annotations: &DeductionAnnotations,
) -> Vec<RankSwapEvidence> {
    let (Some(me_id), Some(prev)) = (me, previous) else {
        return Vec::new();
    };
    let (Some(t_prev), Some(t_latest)) = (prev.observed_at_epoch, latest.observed_at_epoch) else {
        return Vec::new();
    };
    if t_latest < t_prev {
        return Vec::new();
    }
    let my_prev_rank = prev
        .entries
        .iter()
        .find(|e| e.player.as_ref().is_some_and(|p| p.id == me_id))
        .map(|e| e.rank);
    let my_curr_rank = latest
        .entries
        .iter()
        .find(|e| e.player.as_ref().is_some_and(|p| p.id == me_id))
        .map(|e| e.rank);
    let (Some(my_prev_rank), Some(my_curr_rank)) = (my_prev_rank, my_curr_rank) else {
        return Vec::new();
    };
    if my_prev_rank == my_curr_rank {
        return Vec::new();
    }

    // In both directions of a swap (dropping after a defense loss or climbing after an
    // attack win), the opponent involved in the swap occupies `my_prev_rank` in `latest`.
    let Some(target_entry) = latest
        .entries
        .iter()
        .find(|e| e.rank == my_prev_rank && e.player.is_none())
    else {
        return Vec::new();
    };

    let direction = if my_curr_rank > my_prev_rank {
        SwapDirection::DefenseLoss
    } else {
        SwapDirection::AttackWin
    };

    let window_start = t_prev - WINDOW_SLACK_SECS;
    let window_end = t_latest + WINDOW_SLACK_SECS;

    let mut matching_battles: Vec<&TimedBattle> = battles
        .iter()
        .filter(|b| {
            let role_ok = match direction {
                SwapDirection::DefenseLoss => {
                    b.is_user_defense(me_id) && b.attacker_id.is_none() && b.attacker_won
                }
                SwapDirection::AttackWin => {
                    b.is_user_attack(me_id) && b.defender_id.is_none() && b.attacker_won
                }
            };
            if !role_ok {
                return false;
            }
            let overlaps = b.latest >= window_start && b.earliest <= window_end;
            let within_max = (t_latest - b.midpoint()).abs() <= MAX_SWAP_SPAN_SECS;
            overlaps && within_max
        })
        .collect();

    if matching_battles.is_empty() {
        return Vec::new();
    }

    // Most recent battle (closest to `t_latest`) first.
    matching_battles.sort_by(|a, b| {
        b.midpoint()
            .cmp(&a.midpoint())
            .then_with(|| b.id.cmp(&a.id))
    });

    let ranking_key = TargetKey::RankingRow {
        session_id: target_entry.session_id,
        rank: target_entry.rank,
    };
    let ranking_note = annotations.note(&ranking_key).map(str::to_owned);
    let ranking_link = annotations.link(&ranking_key).cloned();

    let count = matching_battles.len();
    let mut results = Vec::with_capacity(count);
    for (idx, battle) in matching_battles.into_iter().enumerate() {
        let time_diff_secs = t_latest - battle.midpoint();
        let front_matched = match direction {
            SwapDirection::DefenseLoss => false,
            SwapDirection::AttackWin => match_front(battle.defense_front(), target_entry).is_some(),
        };
        let tight = battle.from_list
            && battle.width() <= TIGHT_RANGE_WIDTH_SECS
            && time_diff_secs.abs() <= HIGH_CONFIDENCE_DIFF_SECS;
        let confidence = match direction {
            SwapDirection::DefenseLoss => {
                if tight && idx == 0 && count == 1 {
                    Confidence::High
                } else {
                    Confidence::Medium
                }
            }
            SwapDirection::AttackWin => {
                if front_matched && tight {
                    Confidence::High
                } else if front_matched || tight {
                    Confidence::Medium
                } else {
                    Confidence::Low
                }
            }
        };
        results.push(RankSwapEvidence {
            direction,
            my_prev_rank,
            my_curr_rank,
            target_rank: target_entry.rank,
            target_session_id: target_entry.session_id,
            battle_id: battle.id,
            time_diff_secs,
            d1: target_entry.d1,
            sp1: target_entry.sp1,
            sp2: target_entry.sp2,
            front_matched,
            confidence,
            ranking_note: ranking_note.clone(),
            ranking_link: ranking_link.clone(),
        });
    }

    results.sort_by(|a, b| {
        a.confidence
            .cmp(&b.confidence)
            .then_with(|| b.front_matched.cmp(&a.front_matched))
            .then_with(|| a.time_diff_secs.abs().cmp(&b.time_diff_secs.abs()))
            .then_with(|| b.battle_id.cmp(&a.battle_id))
    });
    results
}

/// Computes exposed-front ranking candidates for `front` from `latest`, annotated with
/// user memos, tentative links, and optional rank-swap evidence.
fn find_front_candidates(
    front: Front,
    latest: &RankingSnapshot,
    swaps: &[RankSwapEvidence],
    annotations: &DeductionAnnotations,
    limit: usize,
) -> Vec<RankingCandidate> {
    let mut candidates = Vec::new();
    for entry in &latest.entries {
        let Some(match_kind) = match_front(front, entry) else {
            continue;
        };
        let (note, tentative_link) = match &entry.player {
            Some(player) => (
                annotations
                    .note(&TargetKey::Player(player.id))
                    .map(str::to_owned),
                None,
            ),
            None => {
                let key = TargetKey::RankingRow {
                    session_id: entry.session_id,
                    rank: entry.rank,
                };
                (
                    annotations.note(&key).map(str::to_owned),
                    annotations.link(&key).cloned(),
                )
            }
        };
        let rank_swap = swaps
            .iter()
            .find(|s| s.target_session_id == entry.session_id && s.target_rank == entry.rank)
            .cloned()
            .map(|mut s| {
                s.front_matched = true;
                s
            });
        let confidence = if rank_swap.is_some() && match_kind == FrontMatchKind::Full {
            Confidence::High
        } else if rank_swap.is_some() || match_kind == FrontMatchKind::Full {
            Confidence::Medium
        } else {
            Confidence::Low
        };
        candidates.push(RankingCandidate {
            session_id: entry.session_id,
            rank: entry.rank,
            previous_rank: entry.previous_rank,
            rank_delta: entry.rank_delta,
            is_new: entry.is_new,
            player: entry.player.clone(),
            d1: entry.d1,
            sp1: entry.sp1,
            sp2: entry.sp2,
            match_kind,
            confidence,
            note,
            tentative_link,
            rank_swap,
        });
    }

    candidates.sort_by(|a, b| {
        b.rank_swap
            .is_some()
            .cmp(&a.rank_swap.is_some())
            .then_with(|| a.match_kind.cmp(&b.match_kind))
            .then_with(|| a.confidence.cmp(&b.confidence))
            .then_with(|| {
                let a_annotated = a.tentative_link.is_some() || a.note.is_some();
                let b_annotated = b.tentative_link.is_some() || b.note.is_some();
                b_annotated.cmp(&a_annotated)
            })
            .then_with(|| a.rank.cmp(&b.rank))
    });
    candidates.truncate(limit);
    candidates
}

/// Computes speculative deduction hints for an anonymous opponent displayed in the Match tab.
pub fn deduce_opponent(
    front: Front,
    latest: &RankingSnapshot,
    previous: Option<&RankingSnapshot>,
    me: Option<i64>,
    battles: &[TimedBattle],
    annotations: &DeductionAnnotations,
) -> OpponentDeduction {
    let all_swaps = detect_rank_swaps(latest, previous, me, battles, annotations);
    let front_candidates =
        find_front_candidates(front, latest, &all_swaps, annotations, MAX_MATCH_CANDIDATES);

    // Mark rank swaps with whether the target ranking row also matches the displayed front.
    let mut rank_swaps: Vec<RankSwapEvidence> = all_swaps
        .into_iter()
        .map(|mut swap| {
            let entry_matches = latest
                .entries
                .iter()
                .find(|e| e.session_id == swap.target_session_id && e.rank == swap.target_rank)
                .is_some_and(|e| match_front(front, e).is_some());
            swap.front_matched = entry_matches;
            if entry_matches && swap.confidence == Confidence::Medium {
                swap.confidence = Confidence::High;
            }
            swap
        })
        .collect();
    rank_swaps.sort_by(|a, b| {
        b.front_matched
            .cmp(&a.front_matched)
            .then_with(|| a.confidence.cmp(&b.confidence))
            .then_with(|| a.time_diff_secs.abs().cmp(&b.time_diff_secs.abs()))
    });
    rank_swaps.truncate(2);

    OpponentDeduction {
        rank_swaps,
        front_candidates,
    }
}

/// Computes deduction hints and attaches user annotations for every battle involving an
/// anonymous participant.
pub fn deduce_battles(
    battles: &[TimedBattle],
    latest: &RankingSnapshot,
    previous: Option<&RankingSnapshot>,
    me: Option<i64>,
    annotations: &DeductionAnnotations,
) -> HashMap<i64, BattleDeduction> {
    let swaps = detect_rank_swaps(latest, previous, me, battles, annotations);
    let mut swap_by_battle: HashMap<i64, RankSwapEvidence> = HashMap::new();
    for swap in &swaps {
        swap_by_battle
            .entry(swap.battle_id)
            .or_insert_with(|| swap.clone());
    }

    let mut out = HashMap::new();
    for battle in battles {
        let Some(side) = anon_side(battle.attacker_id, battle.defender_id, battle.user_attacked)
        else {
            continue;
        };
        let target_key = TargetKey::Battle {
            battle_id: battle.id,
            side,
        };
        let note = annotations.note(&target_key).map(str::to_owned);
        let tentative_link = annotations.link(&target_key).cloned();
        let rank_swap = swap_by_battle.get(&battle.id).cloned();
        let front_candidates = if side == BattleSide::Defender {
            find_front_candidates(
                battle.defense_front(),
                latest,
                &swaps,
                annotations,
                MAX_BATTLE_CANDIDATES,
            )
        } else {
            Vec::new()
        };
        out.insert(
            battle.id,
            BattleDeduction {
                battle_id: battle.id,
                anon_side: side,
                target_key,
                note,
                tentative_link,
                rank_swap,
                front_candidates,
            },
        );
    }
    out
}

/// Formats a signed time difference (`latest_ranking_epoch - battle_midpoint`) into a
/// compact Japanese label (e.g. `"約12分前"`, `"1分未満前"`, `"約2時間前"`).
pub fn format_time_diff(secs: i64) -> String {
    let suffix = if secs >= 0 { "前" } else { "後" };
    let abs = secs.unsigned_abs();
    if abs < 60 {
        if secs >= 0 {
            "1分未満前".to_owned()
        } else {
            "直後".to_owned()
        }
    } else if abs < 3600 {
        let mins = (abs + 30) / 60;
        format!("約{mins}分{suffix}")
    } else if abs < 86400 {
        let hours = (abs + 1800) / 3600;
        format!("約{hours}時間{suffix}")
    } else {
        let days = (abs + 43200) / 86400;
        format!("約{days}日{suffix}")
    }
}

/// Formats confirmed star / unique weapon star for a single exposed unit without inventing
/// unobserved values.
pub fn format_unit_star(unit: ExposedUnit) -> Option<String> {
    match (unit.star, unit.weapon) {
        (Some(s), Some(w)) if s < 5 => Some(format!("★{s} 固有★{w}")),
        (_, Some(w)) => Some(format!("固有★{w}")),
        (Some(s), None) => Some(format!("★{s}")),
        (None, None) => None,
    }
}

/// Formats exposed D1 and SP star / unique weapon ratings into one compact line
/// (e.g. `"D1 固有★4 / SP 固有★3・★4"`).
pub fn format_exposed_stars(
    d1: ExposedUnit,
    sp1: Option<ExposedUnit>,
    sp2: Option<ExposedUnit>,
) -> String {
    let mut parts = Vec::new();
    if let Some(d1_s) = format_unit_star(d1) {
        parts.push(format!("D1 {d1_s}"));
    }
    let sp_stars: Vec<String> = [sp1, sp2]
        .into_iter()
        .flatten()
        .filter_map(format_unit_star)
        .collect();
    if !sp_stars.is_empty() {
        parts.push(format!("SP {}", sp_stars.join("・")));
    }
    if parts.is_empty() {
        "星未観測".to_owned()
    } else {
        parts.join(" / ")
    }
}

/// Formats a rank-swap evidence summary string containing transition, target anonymous row,
/// and time difference (e.g. `"順位交換 1位→2位・現在 1位の匿名・約12分前"`).
pub fn format_rank_swap(ev: &RankSwapEvidence) -> String {
    format!(
        "順位交換 {}位→{}位・現在 {}位の匿名・{}",
        ev.my_prev_rank,
        ev.my_curr_rank,
        ev.target_rank,
        format_time_diff(ev.time_diff_secs),
    )
}

/// Speculative confidence label (always explicitly marked as `推定`).
pub fn format_confidence(confidence: Confidence) -> &'static str {
    match confidence {
        Confidence::High => "推定（高）",
        Confidence::Medium => "推定（中）",
        Confidence::Low => "推定（低）",
    }
}

/// Label for how completely a ranking row's exposed defense matched a target front.
pub fn format_match_kind(kind: FrontMatchKind) -> &'static str {
    match kind {
        FrontMatchKind::Full => "D1+SP一致",
        FrontMatchKind::D1AndOneSp => "D1+SP1一致",
        FrontMatchKind::D1Only => "D1一致",
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BattleSide, Confidence, DeductionAnnotations, FrontMatchKind, SwapDirection, TargetKey,
        TimedBattle, anon_side, deduce_battles, deduce_opponent, detect_rank_swaps,
        format_confidence, format_exposed_stars, format_match_kind, format_rank_swap,
        format_time_diff, match_front,
    };
    use crate::{
        opponent::Front,
        ranking::ExposedUnit,
        store::{RankingEntry, RankingPlayer, RankingSnapshot},
    };

    const ME: i64 = 1;
    const RIVAL_A: i64 = 2;
    const RIVAL_B: i64 = 3;

    const D1: i64 = 13010;
    const D1_OTHER: i64 = 10005;
    const SP_A: i64 = 20016;
    const SP_B: i64 = 20053;
    const SP_C: i64 = 20008;

    fn unit(student: i64, star: Option<u8>, weapon: Option<u8>) -> ExposedUnit {
        ExposedUnit {
            student,
            star,
            weapon,
        }
    }

    fn named_player(id: i64, name: &str, has_icon: bool) -> RankingPlayer {
        RankingPlayer {
            id,
            name: Some(name.to_owned()),
            plate: vec![1, 2, 3],
            icon: has_icon.then(|| vec![9, 8, 7]),
        }
    }

    fn entry(
        session_id: i64,
        epoch: i64,
        rank: u32,
        player: Option<RankingPlayer>,
        d1: ExposedUnit,
        sp1: Option<ExposedUnit>,
        sp2: Option<ExposedUnit>,
    ) -> RankingEntry {
        RankingEntry {
            session_id,
            observed_at: "2026-12-06 12:00:00".to_owned(),
            observed_at_epoch: epoch,
            rank,
            previous_rank: None,
            rank_delta: None,
            is_new: false,
            player,
            d1,
            sp1,
            sp2,
        }
    }

    fn snapshot(session_id: i64, epoch: i64, entries: Vec<RankingEntry>) -> RankingSnapshot {
        RankingSnapshot {
            session_id: Some(session_id),
            observed_at: Some("2026-12-06 12:00:00".to_owned()),
            observed_at_epoch: Some(epoch),
            entries,
        }
    }

    fn battle(
        id: i64,
        attacker_id: Option<i64>,
        defender_id: Option<i64>,
        attacker_won: bool,
        user_attacked: Option<bool>,
        defense: [i64; 6],
        range: (i64, i64),
    ) -> TimedBattle {
        TimedBattle {
            id,
            attacker_id,
            defender_id,
            attacker_won,
            user_attacked,
            attack: [10005, 10037, 10059, 10006, SP_A, SP_C],
            defense,
            earliest: range.0,
            latest: range.1,
            from_list: true,
        }
    }

    #[test]
    fn defense_loss_rank_swap_identifies_new_anon_holder_at_vacated_rank() {
        let t_prev = 1_765_000_000;
        let t_battle = t_prev + 18 * 60;
        let t_latest = t_battle + 12 * 60; // 12 minutes after battle

        let prev = snapshot(
            1,
            t_prev,
            vec![entry(
                1,
                t_prev,
                1,
                Some(named_player(ME, "Self", true)),
                unit(D1_OTHER, Some(5), Some(3)),
                None,
                None,
            )],
        );
        let latest = snapshot(
            2,
            t_latest,
            vec![
                entry(
                    2,
                    t_latest,
                    1,
                    None,
                    unit(D1, Some(5), Some(4)),
                    Some(unit(SP_A, Some(5), Some(3))),
                    Some(unit(SP_B, Some(4), None)),
                ),
                entry(
                    2,
                    t_latest,
                    2,
                    Some(named_player(ME, "Self", true)),
                    unit(D1_OTHER, Some(5), Some(3)),
                    None,
                    None,
                ),
            ],
        );

        let def_loss = battle(
            10,
            None,
            Some(ME),
            true,
            Some(false),
            [D1_OTHER, 10037, 10062, 10006, SP_A, SP_C],
            (t_battle - 30, t_battle + 30),
        );

        let mut annotations = DeductionAnnotations::default();
        let rk_key = TargetKey::RankingRow {
            session_id: 2,
            rank: 1,
        };
        annotations
            .notes
            .insert(rk_key.as_db_key(), "昼に殴ってくる".to_owned());
        annotations
            .links
            .insert(rk_key.as_db_key(), named_player(RIVAL_A, "RivalA", true));

        let swaps = detect_rank_swaps(&latest, Some(&prev), Some(ME), &[def_loss], &annotations);
        assert_eq!(swaps.len(), 1);
        let sw = &swaps[0];
        assert_eq!(sw.direction, SwapDirection::DefenseLoss);
        assert_eq!(
            (sw.my_prev_rank, sw.my_curr_rank, sw.target_rank),
            (1, 2, 1)
        );
        assert_eq!(sw.battle_id, 10);
        assert_eq!(sw.time_diff_secs, 12 * 60);
        assert_eq!(sw.confidence, Confidence::High);
        assert_eq!(sw.ranking_note.as_deref(), Some("昼に殴ってくる"));
        assert_eq!(sw.ranking_link.as_ref().map(|p| p.id), Some(RIVAL_A));
        assert_eq!(
            format_rank_swap(sw),
            "順位交換 1位→2位・現在 1位の匿名・約12分前"
        );
        assert_eq!(
            format_exposed_stars(sw.d1, sw.sp1, sw.sp2),
            "D1 固有★4 / SP 固有★3・★4"
        );
    }

    #[test]
    fn attack_win_rank_swap_correlates_climbed_user_with_defeated_anon_at_old_rank() {
        let t_prev = 1_765_000_000;
        let t_battle = t_prev + 5 * 60;
        let t_latest = t_battle + 4 * 60;

        let prev = snapshot(
            1,
            t_prev,
            vec![
                entry(1, t_prev, 1, None, unit(D1, Some(5), Some(4)), None, None),
                entry(
                    1,
                    t_prev,
                    5,
                    Some(named_player(ME, "Self", false)),
                    unit(D1_OTHER, Some(5), None),
                    None,
                    None,
                ),
            ],
        );
        let latest = snapshot(
            2,
            t_latest,
            vec![
                entry(
                    2,
                    t_latest,
                    1,
                    Some(named_player(ME, "Self", false)),
                    unit(D1_OTHER, Some(5), None),
                    None,
                    None,
                ),
                entry(
                    2,
                    t_latest,
                    5,
                    None,
                    unit(D1, Some(5), Some(4)),
                    Some(unit(SP_A, Some(5), Some(3))),
                    Some(unit(SP_B, Some(5), Some(2))),
                ),
            ],
        );

        let atk_win = battle(
            22,
            Some(ME),
            None,
            true,
            Some(true),
            [D1, 10037, 10062, 10006, SP_A, SP_B],
            (t_battle - 30, t_battle + 30),
        );

        let swaps = detect_rank_swaps(
            &latest,
            Some(&prev),
            Some(ME),
            &[atk_win],
            &DeductionAnnotations::default(),
        );
        assert_eq!(swaps.len(), 1);
        let sw = &swaps[0];
        assert_eq!(sw.direction, SwapDirection::AttackWin);
        assert_eq!(
            (sw.my_prev_rank, sw.my_curr_rank, sw.target_rank),
            (5, 1, 5)
        );
        assert!(sw.front_matched);
        assert_eq!(sw.confidence, Confidence::High);
        assert_eq!(
            format_rank_swap(sw),
            "順位交換 5位→1位・現在 5位の匿名・約4分前"
        );
    }

    #[test]
    fn rank_swap_ignores_out_of_window_named_or_unchanged_rank_cases() {
        let t_prev = 1_765_000_000;
        let t_latest = t_prev + 600;
        let prev = snapshot(
            1,
            t_prev,
            vec![entry(
                1,
                t_prev,
                1,
                Some(named_player(ME, "Self", false)),
                unit(D1, None, None),
                None,
                None,
            )],
        );
        let latest = snapshot(
            2,
            t_latest,
            vec![
                entry(2, t_latest, 1, None, unit(D1, None, None), None, None),
                entry(
                    2,
                    t_latest,
                    2,
                    Some(named_player(ME, "Self", false)),
                    unit(D1, None, None),
                    None,
                    None,
                ),
            ],
        );

        // Too old (2 hours before prev session).
        let old_battle = battle(
            1,
            None,
            Some(ME),
            true,
            Some(false),
            [D1, 1, 2, 3, SP_A, SP_B],
            (t_prev - 7200, t_prev - 7140),
        );
        // Named attacker (not anonymous).
        let named_battle = battle(
            2,
            Some(RIVAL_A),
            Some(ME),
            true,
            Some(false),
            [D1, 1, 2, 3, SP_A, SP_B],
            (t_prev + 60, t_prev + 120),
        );
        // Defense win (no rank swap occurred).
        let def_win = battle(
            3,
            None,
            Some(ME),
            false,
            Some(false),
            [D1, 1, 2, 3, SP_A, SP_B],
            (t_prev + 60, t_prev + 120),
        );

        let swaps = detect_rank_swaps(
            &latest,
            Some(&prev),
            Some(ME),
            &[old_battle, named_battle, def_win],
            &DeductionAnnotations::default(),
        );
        assert!(swaps.is_empty());

        // Vacated rank now held by a named player -> no anonymous swap candidate.
        let latest_named = snapshot(
            2,
            t_latest,
            vec![
                entry(
                    2,
                    t_latest,
                    1,
                    Some(named_player(RIVAL_A, "RivalA", false)),
                    unit(D1, None, None),
                    None,
                    None,
                ),
                entry(
                    2,
                    t_latest,
                    2,
                    Some(named_player(ME, "Self", false)),
                    unit(D1, None, None),
                    None,
                    None,
                ),
            ],
        );
        let valid_loss = battle(
            4,
            None,
            Some(ME),
            true,
            Some(false),
            [D1, 1, 2, 3, SP_A, SP_B],
            (t_prev + 60, t_prev + 120),
        );
        assert!(
            detect_rank_swaps(
                &latest_named,
                Some(&prev),
                Some(ME),
                &[valid_loss],
                &DeductionAnnotations::default(),
            )
            .is_empty()
        );
    }

    #[test]
    fn match_front_handles_full_partial_unobserved_and_contradicting_specials() {
        let target = Front {
            first: D1,
            specials: [SP_B, SP_A], // intentionally unsorted
        };
        let make = |d1_id: i64, sp1: Option<i64>, sp2: Option<i64>| {
            entry(
                1,
                100,
                1,
                None,
                unit(d1_id, Some(5), Some(4)),
                sp1.map(|id| unit(id, Some(5), None)),
                sp2.map(|id| unit(id, Some(5), None)),
            )
        };

        assert_eq!(
            match_front(target, &make(D1, Some(SP_A), Some(SP_B))),
            Some(FrontMatchKind::Full)
        );
        assert_eq!(
            match_front(target, &make(D1, Some(SP_B), None)),
            Some(FrontMatchKind::D1AndOneSp)
        );
        assert_eq!(
            match_front(target, &make(D1, None, None)),
            Some(FrontMatchKind::D1Only)
        );
        assert_eq!(
            match_front(target, &make(D1, Some(SP_A), Some(SP_C))),
            None,
            "contradicting second SP is rejected"
        );
        assert_eq!(
            match_front(target, &make(D1, Some(SP_C), None)),
            None,
            "contradicting single observed SP is rejected"
        );
        assert_eq!(
            match_front(target, &make(D1_OTHER, Some(SP_A), Some(SP_B))),
            None,
            "different D1 is rejected"
        );
    }

    #[test]
    fn deduce_opponent_returns_both_anon_and_named_candidates_with_stars_and_annotations() {
        let t_prev = 1_765_000_000;
        let t_battle = t_prev + 300;
        let t_latest = t_battle + 600;
        let target = Front {
            first: D1,
            specials: [SP_A, SP_B],
        };

        let prev = snapshot(
            1,
            t_prev,
            vec![entry(
                1,
                t_prev,
                1,
                Some(named_player(ME, "Self", false)),
                unit(D1_OTHER, None, None),
                None,
                None,
            )],
        );
        let latest = snapshot(
            2,
            t_latest,
            vec![
                entry(
                    2,
                    t_latest,
                    1,
                    None,
                    unit(D1, Some(5), Some(4)),
                    Some(unit(SP_A, Some(5), Some(3))),
                    Some(unit(SP_B, Some(5), Some(2))),
                ),
                entry(
                    2,
                    t_latest,
                    2,
                    Some(named_player(ME, "Self", false)),
                    unit(D1_OTHER, None, None),
                    None,
                    None,
                ),
                entry(
                    2,
                    t_latest,
                    3,
                    Some(named_player(RIVAL_A, "RivalA", true)),
                    unit(D1, Some(5), Some(3)),
                    Some(unit(SP_A, Some(5), Some(3))),
                    Some(unit(SP_B, Some(4), None)),
                ),
                entry(
                    2,
                    t_latest,
                    4,
                    Some(named_player(RIVAL_B, "RivalB", false)),
                    unit(D1, Some(5), Some(2)),
                    Some(unit(SP_A, Some(5), None)),
                    None,
                ),
                entry(
                    2,
                    t_latest,
                    5,
                    None,
                    unit(D1, Some(5), Some(1)),
                    Some(unit(SP_A, Some(5), None)),
                    Some(unit(SP_C, Some(5), None)),
                ),
            ],
        );

        let def_loss = battle(
            50,
            None,
            Some(ME),
            true,
            Some(false),
            [D1_OTHER, 1, 2, 3, SP_A, SP_C],
            (t_battle - 30, t_battle + 30),
        );

        let mut annotations = DeductionAnnotations::default();
        annotations.notes.insert(
            TargetKey::RankingRow {
                session_id: 2,
                rank: 1,
            }
            .as_db_key(),
            "固有4確認済み".to_owned(),
        );
        annotations.links.insert(
            TargetKey::RankingRow {
                session_id: 2,
                rank: 1,
            }
            .as_db_key(),
            named_player(RIVAL_A, "RivalA", true),
        );
        annotations.notes.insert(
            TargetKey::Player(RIVAL_A).as_db_key(),
            "D2マリナ多め".to_owned(),
        );

        let result = deduce_opponent(
            target,
            &latest,
            Some(&prev),
            Some(ME),
            &[def_loss],
            &annotations,
        );
        assert!(result.has_hints());
        assert_eq!(result.rank_swaps.len(), 1);
        assert!(result.rank_swaps[0].front_matched);
        assert_eq!(result.rank_swaps[0].confidence, Confidence::High);

        // Rank 5 has contradicting SP_C so only ranks 1, 3, 4 match.
        let ranks: Vec<u32> = result.front_candidates.iter().map(|c| c.rank).collect();
        assert_eq!(ranks, [1, 3, 4]);
        // Rank 1 is anonymous, backed by rank swap + full front match + note + tentative link.
        assert_eq!(result.front_candidates[0].confidence, Confidence::High);
        assert!(result.front_candidates[0].player.is_none());
        assert_eq!(
            result.front_candidates[0].note.as_deref(),
            Some("固有4確認済み")
        );
        assert_eq!(
            result.front_candidates[0]
                .tentative_link
                .as_ref()
                .map(|p| p.id),
            Some(RIVAL_A)
        );
        // Rank 3 is named candidate with icon + player memo.
        assert_eq!(
            result.front_candidates[1].player.as_ref().map(|p| p.id),
            Some(RIVAL_A)
        );
        assert!(
            result.front_candidates[1]
                .player
                .as_ref()
                .and_then(|p| p.icon.as_ref())
                .is_some()
        );
        assert_eq!(
            result.front_candidates[1].note.as_deref(),
            Some("D2マリナ多め")
        );
        // Rank 4 is partial match (Low confidence).
        assert_eq!(
            result.front_candidates[2].match_kind,
            FrontMatchKind::D1AndOneSp
        );
        assert_eq!(result.front_candidates[2].confidence, Confidence::Low);
    }

    #[test]
    fn deduce_battles_attaches_hints_notes_and_tentative_links_only_to_anon_battles() {
        let t_prev = 1_765_000_000;
        let t_battle = t_prev + 300;
        let t_latest = t_battle + 720;

        let prev = snapshot(
            1,
            t_prev,
            vec![entry(
                1,
                t_prev,
                1,
                Some(named_player(ME, "Self", false)),
                unit(D1_OTHER, None, None),
                None,
                None,
            )],
        );
        let latest = snapshot(
            2,
            t_latest,
            vec![
                entry(
                    2,
                    t_latest,
                    1,
                    None,
                    unit(D1, Some(5), Some(4)),
                    Some(unit(SP_A, Some(5), Some(3))),
                    Some(unit(SP_B, Some(5), Some(2))),
                ),
                entry(
                    2,
                    t_latest,
                    2,
                    Some(named_player(ME, "Self", false)),
                    unit(D1_OTHER, None, None),
                    None,
                    None,
                ),
            ],
        );

        let b_def_anon = battle(
            101,
            None,
            Some(ME),
            true,
            Some(false),
            [D1_OTHER, 1, 2, 3, SP_A, SP_C],
            (t_battle - 30, t_battle + 30),
        );
        let b_atk_anon = battle(
            102,
            Some(ME),
            None,
            false,
            Some(true),
            [D1, 1, 2, 3, SP_A, SP_B],
            (t_battle - 600, t_battle - 540),
        );
        let b_named = battle(
            103,
            Some(ME),
            Some(RIVAL_A),
            true,
            Some(true),
            [D1, 1, 2, 3, SP_A, SP_B],
            (t_battle - 900, t_battle - 840),
        );

        let mut annotations = DeductionAnnotations::default();
        let b101_key = TargetKey::Battle {
            battle_id: 101,
            side: BattleSide::Attacker,
        };
        annotations
            .notes
            .insert(b101_key.as_db_key(), "水着ハナコ速攻".to_owned());
        annotations
            .links
            .insert(b101_key.as_db_key(), named_player(RIVAL_A, "RivalA", true));

        let map = deduce_battles(
            &[b_def_anon, b_atk_anon, b_named],
            &latest,
            Some(&prev),
            Some(ME),
            &annotations,
        );

        assert!(!map.contains_key(&103), "named-only battle gets no entry");
        let d101 = map.get(&101).expect("anon attacker battle");
        assert_eq!(d101.anon_side, BattleSide::Attacker);
        assert!(d101.rank_swap.is_some());
        assert!(d101.front_candidates.is_empty());
        assert_eq!(d101.note.as_deref(), Some("水着ハナコ速攻"));
        assert_eq!(d101.tentative_link.as_ref().map(|p| p.id), Some(RIVAL_A));

        let d102 = map.get(&102).expect("anon defender battle");
        assert_eq!(d102.anon_side, BattleSide::Defender);
        assert!(d102.rank_swap.is_none(), "attack loss causes no swap");
        assert_eq!(d102.front_candidates.len(), 1);
        assert_eq!(d102.front_candidates[0].rank, 1);
    }

    #[test]
    fn formatting_and_anon_side_helpers_cover_edge_cases() {
        assert_eq!(format_time_diff(20), "1分未満前");
        assert_eq!(format_time_diff(720), "約12分前");
        assert_eq!(format_time_diff(7200), "約2時間前");
        assert_eq!(format_time_diff(90_000), "約1日前");
        assert_eq!(format_time_diff(-20), "直後");
        assert_eq!(format_time_diff(-180), "約3分後");

        assert_eq!(format_confidence(Confidence::High), "推定（高）");
        assert_eq!(format_confidence(Confidence::Medium), "推定（中）");
        assert_eq!(format_confidence(Confidence::Low), "推定（低）");
        assert_eq!(format_match_kind(FrontMatchKind::Full), "D1+SP一致");
        assert_eq!(format_match_kind(FrontMatchKind::D1AndOneSp), "D1+SP1一致");
        assert_eq!(format_match_kind(FrontMatchKind::D1Only), "D1一致");

        assert_eq!(
            format_exposed_stars(unit(D1, None, None), None, None),
            "星未観測"
        );
        assert_eq!(
            format_exposed_stars(
                unit(D1, Some(4), None),
                Some(unit(SP_A, Some(5), Some(3))),
                None
            ),
            "D1 ★4 / SP 固有★3"
        );

        assert_eq!(
            anon_side(None, Some(ME), Some(false)),
            Some(BattleSide::Attacker)
        );
        assert_eq!(
            anon_side(Some(ME), None, Some(true)),
            Some(BattleSide::Defender)
        );
        assert_eq!(anon_side(Some(ME), Some(RIVAL_A), Some(true)), None);
        assert_eq!(
            anon_side(None, None, Some(false)),
            Some(BattleSide::Attacker)
        );
        assert_eq!(
            anon_side(None, None, Some(true)),
            Some(BattleSide::Defender)
        );
    }
}
