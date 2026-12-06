//! Pure aggregation for defense research: win rates per defense formation, attacking
//! formations that broke through or were held, and hourly attack patterns overall and per
//! opponent. Independent of SQLite and GPUI so every rule is tested directly.

use std::cmp::Reverse;

use crate::store::{Fought, Player};

/// Seconds in one day.
pub const DAY_SECS: i64 = 24 * 3600;

/// Maximum `list_rows` time window width (`latest - earliest`, in seconds) accepted into the
/// hourly attack distribution (2 hours). Rows wider than this (such as "1日前") or battles
/// without a linked list row are counted in battle totals only and never placed in an hour
/// bucket.
pub const MAX_HOUR_SPAN_SECS: i64 = 2 * 3600;

/// Lookback period for defense research.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Period {
    Days7,
    Days14,
    Days30,
    All,
}

impl Period {
    pub const ALL: [Self; 4] = [Self::Days7, Self::Days14, Self::Days30, Self::All];

    /// Short Japanese label shown in the period selector.
    pub fn label(self) -> &'static str {
        match self {
            Self::Days7 => "7日",
            Self::Days14 => "14日",
            Self::Days30 => "30日",
            Self::All => "全期間",
        }
    }

    /// Stable identifier for UI element IDs and selectors.
    pub fn id(self) -> &'static str {
        match self {
            Self::Days7 => "7d",
            Self::Days14 => "14d",
            Self::Days30 => "30d",
            Self::All => "all",
        }
    }

    /// Lookback window in seconds, or `None` for all time.
    pub const fn seconds(self) -> Option<i64> {
        match self {
            Self::Days7 => Some(7 * DAY_SECS),
            Self::Days14 => Some(14 * DAY_SECS),
            Self::Days30 => Some(30 * DAY_SECS),
            Self::All => None,
        }
    }

    /// Whether a battle timestamp `at` (Unix epoch seconds) belongs to this period at `now`.
    pub const fn includes(self, at: i64, now: i64) -> bool {
        match self.seconds() {
            Some(span) => now.saturating_sub(at) <= span,
            None => true,
        }
    }
}

/// One battle where the user was on the defending side, prepared for pure analysis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefenseBattle {
    pub id: i64,
    /// Local time when Rio first saw the record ("YYYY-MM-DD HH:MM:SS").
    pub seen_at: String,
    /// Opponent who attacked (`None` when anonymous).
    pub attacker: Option<Player>,
    /// `true` if the attacker won (defense failed); `false` if defense held.
    pub attacker_won: bool,
    /// Attacker's formation: A1..A4, then SP1, SP2.
    pub attack: [i64; 6],
    /// User's defense formation: D1..D4, then SP1, SP2.
    pub defense: [i64; 6],
    /// Best-known battle timestamp in seconds since Unix epoch (midpoint of `list_rows` when
    /// linked, otherwise `seen_at` converted to epoch seconds).
    pub at: i64,
    /// Local calendar date of `at`, formatted "YYYY-MM-DD".
    pub local_day: String,
    /// Battle time range from `list_rows`, if the battle was linked to a list row.
    pub fought: Option<Fought>,
}

/// Normalizes a 6-student team by sorting its two specials (slots 4 and 5) ascending.
/// Striker positions (slots 0..4) stay in order because placement affects PvP outcomes.
pub fn normalize_team(mut team: [i64; 6]) -> [i64; 6] {
    team[4..].sort_unstable();
    team
}

/// Computes a rounded integer percentage (0..=100) using exact integer arithmetic.
pub const fn rate_pct(numerator: u32, denominator: u32) -> Option<u32> {
    if denominator == 0 {
        return None;
    }
    let num = numerator as u64;
    let den = denominator as u64;
    Some(((num * 100 + den / 2) / den) as u32)
}

/// Parses the local hour (0..=23) from a local datetime string formatted "YYYY-MM-DD HH:MM:SS".
pub fn local_hour(local_datetime: &str) -> Option<u8> {
    let bytes = local_datetime.as_bytes();
    if bytes.len() < 13 || bytes[10] != b' ' {
        return None;
    }
    let hour: u8 = local_datetime.get(11..13)?.parse().ok()?;
    (hour < 24).then_some(hour)
}

/// Returns the local hour (0..=23) when `fought` is present and its time window width is
/// within `MAX_HOUR_SPAN_SECS`.
pub fn reliable_hour(fought: Option<&Fought>) -> Option<u8> {
    let fought = fought?;
    if fought.within < 0 || fought.within > MAX_HOUR_SPAN_SECS {
        return None;
    }
    local_hour(&fought.about)
}

/// Shortens "YYYY-MM-DD" to "MM-DD" for compact display.
pub fn short_day(day: &str) -> &str {
    day.get(5..10).unwrap_or(day)
}

/// Attack frequency by local hour (0..=23) alongside counts of battles excluded from the
/// hourly buckets.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HourlyDistribution {
    /// Attacks counted in each local hour bucket (0..=23).
    pub hours: [u32; 24],
    /// Battles included in `hours` (linked with `0 <= within <= MAX_HOUR_SPAN_SECS`).
    pub timed: u32,
    /// Linked battles excluded because `within` exceeded `MAX_HOUR_SPAN_SECS` (or was invalid).
    pub too_wide: u32,
    /// Battles excluded because no `list_rows` time was attached.
    pub unknown_time: u32,
}

impl HourlyDistribution {
    fn record(&mut self, fought: Option<&Fought>) {
        let Some(fought) = fought else {
            self.unknown_time += 1;
            return;
        };
        match reliable_hour(Some(fought)) {
            Some(hour) => {
                self.hours[usize::from(hour)] += 1;
                self.timed += 1;
            }
            None => {
                self.too_wide += 1;
            }
        }
    }

    /// Total battles excluded from the hourly buckets (too wide + unknown).
    pub const fn excluded(&self) -> u32 {
        self.too_wide + self.unknown_time
    }

    /// Highest attack count in any single hour bucket.
    pub fn max_count(&self) -> u32 {
        self.hours.iter().copied().max().unwrap_or(0)
    }

    /// Up to `limit` busiest hours with non-zero counts, ordered by count descending then
    /// hour ascending.
    pub fn peak_hours(&self, limit: usize) -> Vec<(u8, u32)> {
        let mut pairs: Vec<(u8, u32)> = self
            .hours
            .iter()
            .copied()
            .enumerate()
            .filter_map(|(hour, count)| (count > 0).then_some((hour as u8, count)))
            .collect();
        pairs.sort_by_key(|&(hour, count)| (Reverse(count), hour));
        pairs.truncate(limit);
        pairs
    }
}

/// Formats up to `limit` peak hours as "13時台 (4回)・22時台 (2回)", or `None` if no battles
/// had reliable timing.
pub fn format_peak_hours(hourly: &HourlyDistribution, limit: usize) -> Option<String> {
    let peaks = hourly.peak_hours(limit);
    if peaks.is_empty() {
        return None;
    }
    let parts: Vec<String> = peaks
        .into_iter()
        .map(|(hour, count)| format!("{hour}時台 ({count}回)"))
        .collect();
    Some(parts.join("・"))
}

/// Performance of one attacking formation against one of the user's defense formations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttackMatchup {
    /// Attacking team (A1..A4, then SP1 <= SP2).
    pub attack: [i64; 6],
    /// Total battles against this defense.
    pub battles: u32,
    /// Battles where the attacker won (defense broken).
    pub broken: u32,
    /// Battles where the user's defense held.
    pub held: u32,
    /// Latest battle timestamp (Unix epoch seconds).
    pub last_at: i64,
    /// Local calendar date ("YYYY-MM-DD") of the latest battle.
    pub last_day: String,
}

impl AttackMatchup {
    /// Attacker breakthrough rate as a rounded integer percentage (0..=100).
    pub const fn break_rate_pct(&self) -> Option<u32> {
        rate_pct(self.broken, self.battles)
    }

    /// Defense hold rate as a rounded integer percentage (0..=100).
    pub const fn hold_rate_pct(&self) -> Option<u32> {
        rate_pct(self.held, self.battles)
    }
}

/// Aggregated statistics for one of the user's defense formations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefenseStat {
    /// User's defense team (D1..D4, then SP1 <= SP2).
    pub defense: [i64; 6],
    /// Total defense battles.
    pub battles: u32,
    /// Defense successes (`!attacker_won`).
    pub wins: u32,
    /// Defense defeats (`attacker_won`).
    pub losses: u32,
    /// Latest battle timestamp (Unix epoch seconds).
    pub last_at: i64,
    /// Local calendar date ("YYYY-MM-DD") of the latest battle.
    pub last_day: String,
    /// Attacking formations that broke through this defense at least once (`broken > 0`).
    pub broken_by: Vec<AttackMatchup>,
    /// Attacking formations that this defense held against at least once (`held > 0`).
    pub held_against: Vec<AttackMatchup>,
}

impl DefenseStat {
    /// Defense win rate as a rounded integer percentage (0..=100).
    pub const fn win_rate_pct(&self) -> Option<u32> {
        rate_pct(self.wins, self.battles)
    }
}

/// Per-opponent attack statistics and hourly pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttackerStat {
    /// Attacking player (`None` aggregates all anonymous attackers together).
    pub player: Option<Player>,
    /// Total battles attacked by this opponent in the period.
    pub battles: u32,
    /// Battles won by the opponent (`attacker_won`).
    pub opponent_wins: u32,
    /// Battles held by the user's defense (`!attacker_won`).
    pub defense_wins: u32,
    /// Hourly attack distribution for narrow-span battles by this opponent.
    pub hourly: HourlyDistribution,
    /// Timestamp (Unix epoch seconds) of the most recent attack.
    pub last_at: i64,
    /// Local calendar date ("YYYY-MM-DD") of the most recent attack.
    pub last_day: String,
    /// List-derived battle time of the most recent attack, if linked.
    pub last_fought: Option<Fought>,
    /// `seen_at` of the most recent attack (fallback when `last_fought` is `None`).
    pub last_seen_at: String,
}

impl AttackerStat {
    /// User's defense win rate against this opponent as a rounded integer percentage (0..=100).
    pub const fn defense_win_rate_pct(&self) -> Option<u32> {
        rate_pct(self.defense_wins, self.battles)
    }
}

/// Complete defense research report for a period.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DefenseReport {
    pub total_battles: u32,
    pub total_wins: u32,
    pub total_losses: u32,
    pub defenses: Vec<DefenseStat>,
    pub overall_hourly: HourlyDistribution,
    pub attackers: Vec<AttackerStat>,
}

impl DefenseReport {
    /// Overall defense win rate as a rounded integer percentage (0..=100).
    pub const fn win_rate_pct(&self) -> Option<u32> {
        rate_pct(self.total_wins, self.total_battles)
    }
}

/// Returns whether `(at, id)` is strictly newer than `(last_at, last_id)`.
fn is_newer(at: i64, id: i64, last_at: i64, last_id: i64) -> bool {
    (at, id) > (last_at, last_id)
}

/// Aggregates defense battles within `period` relative to `now` (Unix epoch seconds).
pub fn analyze(battles: &[DefenseBattle], period: Period, now: i64) -> DefenseReport {
    struct MatchupAcc {
        attack: [i64; 6],
        battles: u32,
        broken: u32,
        held: u32,
        last_at: i64,
        last_id: i64,
        last_day: String,
    }

    struct DefenseAcc {
        defense: [i64; 6],
        battles: u32,
        wins: u32,
        losses: u32,
        last_at: i64,
        last_id: i64,
        last_day: String,
        matchups: Vec<MatchupAcc>,
    }

    struct AttackerAcc {
        key: Option<i64>,
        player: Option<Player>,
        battles: u32,
        opponent_wins: u32,
        defense_wins: u32,
        hourly: HourlyDistribution,
        last_at: i64,
        last_id: i64,
        last_day: String,
        last_fought: Option<Fought>,
        last_seen_at: String,
    }

    let mut report = DefenseReport::default();
    let mut defenses: Vec<DefenseAcc> = Vec::new();
    let mut attackers: Vec<AttackerAcc> = Vec::new();

    for battle in battles {
        if !period.includes(battle.at, now) {
            continue;
        }
        report.total_battles += 1;
        if battle.attacker_won {
            report.total_losses += 1;
        } else {
            report.total_wins += 1;
        }
        report.overall_hourly.record(battle.fought.as_ref());

        let defense_team = normalize_team(battle.defense);
        let attack_team = normalize_team(battle.attack);

        let def = match defenses.iter_mut().find(|d| d.defense == defense_team) {
            Some(existing) => existing,
            None => {
                defenses.push(DefenseAcc {
                    defense: defense_team,
                    battles: 0,
                    wins: 0,
                    losses: 0,
                    last_at: battle.at,
                    last_id: battle.id,
                    last_day: battle.local_day.clone(),
                    matchups: Vec::new(),
                });
                defenses
                    .last_mut()
                    .expect("just pushed defense accumulator")
            }
        };
        def.battles += 1;
        if battle.attacker_won {
            def.losses += 1;
        } else {
            def.wins += 1;
        }
        if is_newer(battle.at, battle.id, def.last_at, def.last_id) {
            def.last_at = battle.at;
            def.last_id = battle.id;
            def.last_day = battle.local_day.clone();
        }

        let matchup = match def.matchups.iter_mut().find(|m| m.attack == attack_team) {
            Some(existing) => existing,
            None => {
                def.matchups.push(MatchupAcc {
                    attack: attack_team,
                    battles: 0,
                    broken: 0,
                    held: 0,
                    last_at: battle.at,
                    last_id: battle.id,
                    last_day: battle.local_day.clone(),
                });
                def.matchups
                    .last_mut()
                    .expect("just pushed matchup accumulator")
            }
        };
        matchup.battles += 1;
        if battle.attacker_won {
            matchup.broken += 1;
        } else {
            matchup.held += 1;
        }
        if is_newer(battle.at, battle.id, matchup.last_at, matchup.last_id) {
            matchup.last_at = battle.at;
            matchup.last_id = battle.id;
            matchup.last_day = battle.local_day.clone();
        }

        let attacker_key = battle.attacker.as_ref().map(|player| player.id);
        let opp = match attackers.iter_mut().find(|a| a.key == attacker_key) {
            Some(existing) => existing,
            None => {
                attackers.push(AttackerAcc {
                    key: attacker_key,
                    player: battle.attacker.clone(),
                    battles: 0,
                    opponent_wins: 0,
                    defense_wins: 0,
                    hourly: HourlyDistribution::default(),
                    last_at: battle.at,
                    last_id: battle.id,
                    last_day: battle.local_day.clone(),
                    last_fought: battle.fought.clone(),
                    last_seen_at: battle.seen_at.clone(),
                });
                attackers
                    .last_mut()
                    .expect("just pushed attacker accumulator")
            }
        };
        opp.battles += 1;
        if battle.attacker_won {
            opp.opponent_wins += 1;
        } else {
            opp.defense_wins += 1;
        }
        opp.hourly.record(battle.fought.as_ref());
        if let (Some(existing), Some(incoming)) = (&mut opp.player, &battle.attacker) {
            if existing.name.is_none() && incoming.name.is_some() {
                existing.name = incoming.name.clone();
            }
            if existing.plate.is_empty() && !incoming.plate.is_empty() {
                existing.plate = incoming.plate.clone();
            }
        }
        if is_newer(battle.at, battle.id, opp.last_at, opp.last_id) {
            opp.last_at = battle.at;
            opp.last_id = battle.id;
            opp.last_day = battle.local_day.clone();
            opp.last_fought = battle.fought.clone();
            opp.last_seen_at = battle.seen_at.clone();
        }
    }

    report.defenses = defenses
        .into_iter()
        .map(|def| {
            let mut broken_by = Vec::new();
            let mut held_against = Vec::new();
            for m in def.matchups {
                let item = AttackMatchup {
                    attack: m.attack,
                    battles: m.battles,
                    broken: m.broken,
                    held: m.held,
                    last_at: m.last_at,
                    last_day: m.last_day,
                };
                if item.broken > 0 {
                    broken_by.push(item.clone());
                }
                if item.held > 0 {
                    held_against.push(item);
                }
            }
            // Most breakthroughs first, then higher break rate, then more recent.
            broken_by.sort_by(|a, b| {
                b.broken
                    .cmp(&a.broken)
                    .then_with(|| {
                        (u64::from(b.broken) * u64::from(a.battles))
                            .cmp(&(u64::from(a.broken) * u64::from(b.battles)))
                    })
                    .then_with(|| b.last_at.cmp(&a.last_at))
                    .then_with(|| a.attack.cmp(&b.attack))
            });
            // Most holds first, then higher hold rate, then more recent.
            held_against.sort_by(|a, b| {
                b.held
                    .cmp(&a.held)
                    .then_with(|| {
                        (u64::from(b.held) * u64::from(a.battles))
                            .cmp(&(u64::from(a.held) * u64::from(b.battles)))
                    })
                    .then_with(|| b.last_at.cmp(&a.last_at))
                    .then_with(|| a.attack.cmp(&b.attack))
            });
            DefenseStat {
                defense: def.defense,
                battles: def.battles,
                wins: def.wins,
                losses: def.losses,
                last_at: def.last_at,
                last_day: def.last_day,
                broken_by,
                held_against,
            }
        })
        .collect();

    // Most battle-tested defenses first, then most recently used, then higher wins.
    report.defenses.sort_by_key(|stat| {
        (
            Reverse(stat.battles),
            Reverse(stat.last_at),
            Reverse(stat.wins),
            stat.defense,
        )
    });

    report.attackers = attackers
        .into_iter()
        .map(|opp| AttackerStat {
            player: opp.player,
            battles: opp.battles,
            opponent_wins: opp.opponent_wins,
            defense_wins: opp.defense_wins,
            hourly: opp.hourly,
            last_at: opp.last_at,
            last_day: opp.last_day,
            last_fought: opp.last_fought,
            last_seen_at: opp.last_seen_at,
        })
        .collect();

    // Named/plated opponents first (most frequent first), then anonymous rollup at the end.
    report.attackers.sort_by_key(|opp| {
        (
            opp.player.is_none(),
            Reverse(opp.battles),
            Reverse(opp.last_at),
            opp.player.as_ref().map(|p| p.id),
        )
    });

    report
}

#[cfg(test)]
mod tests {
    use super::{
        DAY_SECS, DefenseBattle, HourlyDistribution, MAX_HOUR_SPAN_SECS, Period, analyze,
        format_peak_hours, local_hour, normalize_team, rate_pct, reliable_hour, short_day,
    };
    use crate::store::{Fought, Player};

    const NOW: i64 = 1_800_000_000;
    const DEF_A: [i64; 6] = [13010, 10037, 10062, 10006, 20016, 20053];
    const DEF_A_SWAPPED_SP: [i64; 6] = [13010, 10037, 10062, 10006, 20053, 20016];
    const DEF_B: [i64; 6] = [10005, 10037, 10062, 10006, 20008, 20016];
    const ATK_1: [i64; 6] = [10005, 10037, 10059, 10006, 20016, 20008];
    const ATK_1_SWAPPED_SP: [i64; 6] = [10005, 10037, 10059, 10006, 20008, 20016];
    const ATK_2: [i64; 6] = [10005, 10037, 10062, 10006, 20008, 20016];

    fn player(id: i64, name: Option<&str>) -> Player {
        Player {
            id,
            name: name.map(str::to_owned),
            plate: vec![id as u8],
        }
    }

    fn fought(about: &str, within: i64) -> Fought {
        Fought {
            about: about.to_owned(),
            within,
        }
    }

    fn make_battle(
        id: i64,
        attacker: Option<Player>,
        attacker_won: bool,
        teams: ([i64; 6], [i64; 6]),
        when: (i64, &str, Option<Fought>),
    ) -> DefenseBattle {
        let (attack, defense) = teams;
        let (at, local_day, fought) = when;
        DefenseBattle {
            id,
            seen_at: format!("{local_day} 12:00:00"),
            attacker,
            attacker_won,
            attack,
            defense,
            at,
            local_day: local_day.to_owned(),
            fought,
        }
    }

    #[test]
    fn empty_battles_produce_empty_report() {
        let report = analyze(&[], Period::All, NOW);
        assert_eq!(report.total_battles, 0);
        assert_eq!(report.total_wins, 0);
        assert_eq!(report.total_losses, 0);
        assert_eq!(report.win_rate_pct(), None);
        assert!(report.defenses.is_empty());
        assert!(report.attackers.is_empty());
        assert_eq!(report.overall_hourly, HourlyDistribution::default());
        assert_eq!(format_peak_hours(&report.overall_hourly, 3), None);
    }

    #[test]
    fn team_normalization_sorts_specials_only() {
        assert_eq!(normalize_team(DEF_A_SWAPPED_SP), DEF_A);
        let reordered_strikers = [10037, 13010, 10062, 10006, 20053, 20016];
        assert_eq!(
            normalize_team(reordered_strikers),
            [10037, 13010, 10062, 10006, 20016, 20053]
        );
    }

    #[test]
    fn period_filter_respects_exact_boundaries() {
        let battles = vec![
            make_battle(
                1,
                Some(player(1, Some("A"))),
                false,
                (ATK_1, DEF_A),
                (
                    NOW - 7 * DAY_SECS,
                    "2026-11-11",
                    Some(fought("2026-11-11 13:00:00", 60)),
                ),
            ),
            make_battle(
                2,
                Some(player(1, Some("A"))),
                true,
                (ATK_1, DEF_A),
                (
                    NOW - 7 * DAY_SECS - 1,
                    "2026-11-10",
                    Some(fought("2026-11-10 14:00:00", 60)),
                ),
            ),
            make_battle(
                3,
                Some(player(1, Some("A"))),
                false,
                (ATK_1, DEF_A),
                (
                    NOW - 14 * DAY_SECS,
                    "2026-11-04",
                    Some(fought("2026-11-04 15:00:00", 60)),
                ),
            ),
            make_battle(
                4,
                Some(player(1, Some("A"))),
                true,
                (ATK_1, DEF_A),
                (
                    NOW - 30 * DAY_SECS,
                    "2026-10-19",
                    Some(fought("2026-10-19 16:00:00", 60)),
                ),
            ),
            make_battle(
                5,
                Some(player(1, Some("A"))),
                false,
                (ATK_1, DEF_A),
                (
                    NOW - 30 * DAY_SECS - 1,
                    "2026-10-18",
                    Some(fought("2026-10-18 17:00:00", 60)),
                ),
            ),
        ];

        assert_eq!(analyze(&battles, Period::Days7, NOW).total_battles, 1);
        assert_eq!(analyze(&battles, Period::Days14, NOW).total_battles, 3);
        assert_eq!(analyze(&battles, Period::Days30, NOW).total_battles, 4);
        assert_eq!(analyze(&battles, Period::All, NOW).total_battles, 5);
    }

    #[test]
    fn defenses_and_attack_matchups_aggregate_with_normalized_specials() {
        let battles = vec![
            // DEF_A held against ATK_1 (day 1)
            make_battle(
                1,
                Some(player(1, Some("A"))),
                false,
                (ATK_1, DEF_A),
                (NOW - 3 * DAY_SECS, "2026-11-15", None),
            ),
            // DEF_A (swapped SP) broken by ATK_1 (swapped SP) (day 2)
            make_battle(
                2,
                Some(player(2, Some("B"))),
                true,
                (ATK_1_SWAPPED_SP, DEF_A_SWAPPED_SP),
                (NOW - 2 * DAY_SECS, "2026-11-16", None),
            ),
            // DEF_A broken by ATK_1 again (day 3)
            make_battle(
                3,
                Some(player(1, Some("A"))),
                true,
                (ATK_1, DEF_A),
                (NOW - DAY_SECS, "2026-11-17", None),
            ),
            // DEF_A held against ATK_2 (day 3, later id)
            make_battle(
                4,
                Some(player(2, Some("B"))),
                false,
                (ATK_2, DEF_A),
                (NOW - DAY_SECS, "2026-11-18", None),
            ),
            // DEF_B held once
            make_battle(
                5,
                Some(player(3, Some("C"))),
                false,
                (ATK_2, DEF_B),
                (NOW, "2026-11-18", None),
            ),
        ];

        let report = analyze(&battles, Period::All, NOW);
        assert_eq!(report.total_battles, 5);
        assert_eq!(report.total_wins, 3);
        assert_eq!(report.total_losses, 2);
        assert_eq!(report.win_rate_pct(), Some(60));

        assert_eq!(report.defenses.len(), 2);
        let first = &report.defenses[0];
        assert_eq!(first.defense, DEF_A);
        assert_eq!((first.battles, first.wins, first.losses), (4, 2, 2));
        assert_eq!(first.win_rate_pct(), Some(50));
        assert_eq!(first.last_day, "2026-11-18");

        // Broken by ATK_1 (2 broken / 3 battles = 67% break rate).
        assert_eq!(first.broken_by.len(), 1);
        assert_eq!(first.broken_by[0].attack, normalize_team(ATK_1));
        assert_eq!(
            (
                first.broken_by[0].battles,
                first.broken_by[0].broken,
                first.broken_by[0].held,
                first.broken_by[0].break_rate_pct(),
            ),
            (3, 2, 1, Some(67))
        );
        assert_eq!(first.broken_by[0].last_day, "2026-11-17");

        // Held against ATK_2 (1/1 = 100%) ranked above ATK_1 (1/3 = 33%).
        assert_eq!(first.held_against.len(), 2);
        assert_eq!(first.held_against[0].attack, normalize_team(ATK_2));
        assert_eq!(first.held_against[0].hold_rate_pct(), Some(100));
        assert_eq!(first.held_against[1].attack, normalize_team(ATK_1));
        assert_eq!(first.held_against[1].hold_rate_pct(), Some(33));

        // Second defense: DEF_B (1 battle, 100% win rate).
        assert_eq!(report.defenses[1].defense, DEF_B);
        assert_eq!(report.defenses[1].win_rate_pct(), Some(100));
    }

    #[test]
    fn hourly_distribution_excludes_wide_spans_and_unknown_times() {
        let battles = vec![
            // Exact boundary: 2 hours (7200s) -> included at 00:xx
            make_battle(
                1,
                Some(player(1, Some("A"))),
                true,
                (ATK_1, DEF_A),
                (
                    NOW - 5000,
                    "2026-11-18",
                    Some(fought("2026-11-18 00:30:00", MAX_HOUR_SPAN_SECS)),
                ),
            ),
            // Narrow: 1 minute -> included at 23:xx
            make_battle(
                2,
                Some(player(1, Some("A"))),
                false,
                (ATK_1, DEF_A),
                (
                    NOW - 4000,
                    "2026-11-18",
                    Some(fought("2026-11-18 23:55:00", 60)),
                ),
            ),
            // Narrow: 1 hour -> included at 23:xx (so 23h has 2)
            make_battle(
                3,
                Some(player(1, Some("A"))),
                true,
                (ATK_1, DEF_A),
                (
                    NOW - 3000,
                    "2026-11-18",
                    Some(fought("2026-11-18 23:10:00", 3600)),
                ),
            ),
            // Just over boundary: 7201s -> excluded as too_wide
            make_battle(
                4,
                Some(player(1, Some("A"))),
                false,
                (ATK_1, DEF_A),
                (
                    NOW - 2000,
                    "2026-11-18",
                    Some(fought("2026-11-18 12:00:00", MAX_HOUR_SPAN_SECS + 1)),
                ),
            ),
            // Day-level range (86400s) -> excluded as too_wide
            make_battle(
                5,
                Some(player(1, Some("A"))),
                true,
                (ATK_1, DEF_A),
                (
                    NOW - 1000,
                    "2026-11-18",
                    Some(fought("2026-11-18 15:00:00", DAY_SECS)),
                ),
            ),
            // Unlinked battle (no list_rows) -> excluded as unknown_time
            make_battle(
                6,
                Some(player(1, Some("A"))),
                false,
                (ATK_1, DEF_A),
                (NOW, "2026-11-18", None),
            ),
        ];

        let report = analyze(&battles, Period::All, NOW);
        assert_eq!(report.total_battles, 6);
        let hourly = &report.overall_hourly;
        assert_eq!(hourly.timed, 3);
        assert_eq!(hourly.too_wide, 2);
        assert_eq!(hourly.unknown_time, 1);
        assert_eq!(hourly.excluded(), 3);
        assert_eq!(hourly.hours[0], 1);
        assert_eq!(hourly.hours[23], 2);
        assert_eq!(
            hourly.hours[12], 0,
            "wide battle must not leak into hour 12"
        );
        assert_eq!(hourly.hours[15], 0, "day battle must not leak into hour 15");
        assert_eq!(hourly.hours.iter().sum::<u32>(), 3);
        assert_eq!(hourly.peak_hours(2), vec![(23, 2), (0, 1)]);
        assert_eq!(
            format_peak_hours(hourly, 2).as_deref(),
            Some("23時台 (2回)・0時台 (1回)")
        );
    }

    #[test]
    fn attackers_group_named_players_and_rollup_anonymous_at_end() {
        let battles = vec![
            // Anonymous attacks 3 times (more than named players, still placed after named)
            make_battle(
                1,
                None,
                true,
                (ATK_1, DEF_A),
                (
                    NOW - 300,
                    "2026-11-18",
                    Some(fought("2026-11-18 13:15:00", 60)),
                ),
            ),
            make_battle(
                2,
                None,
                false,
                (ATK_1, DEF_A),
                (
                    NOW - 200,
                    "2026-11-18",
                    Some(fought("2026-11-18 13:45:00", 60)),
                ),
            ),
            make_battle(
                3,
                None,
                true,
                (ATK_2, DEF_A),
                (NOW - 100, "2026-11-18", None),
            ),
            // Player 10 (plate only, no text name) attacks twice
            make_battle(
                4,
                Some(player(10, None)),
                true,
                (ATK_1, DEF_A),
                (
                    NOW - 500,
                    "2026-11-17",
                    Some(fought("2026-11-17 21:10:00", 3600)),
                ),
            ),
            make_battle(
                5,
                Some(player(10, None)),
                false,
                (ATK_1, DEF_A),
                (
                    NOW - 50,
                    "2026-11-18",
                    Some(fought("2026-11-18 22:05:00", 60)),
                ),
            ),
            // Player 20 (named) attacks once with wide span
            make_battle(
                6,
                Some(player(20, Some("ライバル"))),
                false,
                (ATK_2, DEF_A),
                (
                    NOW - 10,
                    "2026-11-18",
                    Some(fought("2026-11-18 09:00:00", DAY_SECS)),
                ),
            ),
        ];

        let report = analyze(&battles, Period::All, NOW);
        assert_eq!(report.attackers.len(), 3);

        // First: Player 10 (2 battles, named/plated)
        let p10 = &report.attackers[0];
        assert_eq!(p10.player.as_ref().map(|p| p.id), Some(10));
        assert_eq!(
            (p10.battles, p10.defense_wins, p10.opponent_wins),
            (2, 1, 1)
        );
        assert_eq!(p10.hourly.timed, 2);
        assert_eq!(p10.hourly.peak_hours(2), vec![(21, 1), (22, 1)]);
        assert_eq!(
            p10.last_fought.as_ref().map(|f| f.about.as_str()),
            Some("2026-11-18 22:05:00")
        );

        // Second: Player 20 (1 battle, wide span excluded from hourly)
        let p20 = &report.attackers[1];
        assert_eq!(
            p20.player.as_ref().and_then(|p| p.name.as_deref()),
            Some("ライバル")
        );
        assert_eq!(p20.battles, 1);
        assert_eq!(p20.hourly.timed, 0);
        assert_eq!(p20.hourly.too_wide, 1);

        // Last: Anonymous rollup (3 battles: 2 timed at 13h, 1 unknown)
        let anon = &report.attackers[2];
        assert!(anon.player.is_none());
        assert_eq!(
            (anon.battles, anon.defense_wins, anon.opponent_wins),
            (3, 1, 2)
        );
        assert_eq!(anon.hourly.timed, 2);
        assert_eq!(anon.hourly.unknown_time, 1);
        assert_eq!(anon.hourly.hours[13], 2);
        assert!(anon.last_fought.is_none());
    }

    #[test]
    fn parsing_and_formatting_helpers_handle_edge_cases() {
        assert_eq!(local_hour("2026-11-18 00:00:00"), Some(0));
        assert_eq!(local_hour("2026-11-18 23:59:59"), Some(23));
        assert_eq!(local_hour("2026-11-18 24:00:00"), None);
        assert_eq!(local_hour("2026-11-18T12:00:00"), None);
        assert_eq!(local_hour("short"), None);

        assert_eq!(reliable_hour(None), None);
        assert_eq!(
            reliable_hour(Some(&fought("2026-11-18 05:00:00", -1))),
            None
        );
        assert_eq!(
            reliable_hour(Some(&fought("2026-11-18 05:00:00", 7200))),
            Some(5)
        );
        assert_eq!(
            reliable_hour(Some(&fought("2026-11-18 05:00:00", 7201))),
            None
        );

        assert_eq!(rate_pct(0, 0), None);
        assert_eq!(rate_pct(1, 3), Some(33));
        assert_eq!(rate_pct(2, 3), Some(67));
        assert_eq!(rate_pct(3, 3), Some(100));
        assert_eq!(short_day("2026-11-18"), "11-18");
        assert_eq!(short_day("bad"), "bad");
    }
}
