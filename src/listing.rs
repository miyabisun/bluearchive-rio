//! The rows of the game's list of battle records as Rio keeps them: telling a row seen again
//! from a new one. A row tells who fought as what and who won, and its time only roughly
//! ("3日前"): the same two players may fight twice within a minute and again the day after,
//! so many rows tell the same. What tells them apart is the rows beside them. The list runs
//! from the newest battle down and nothing ever comes between two of its rows, so two rows
//! once seen side by side stand side by side for good: Rio keeps for a row the row seen
//! right above it (`Listed::above`), and takes a row in sight for a row kept only where the
//! rows beside it say the same.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

/// What a row tells of a battle that stays as it is: whether the user attacked and won,
/// and the opponent (the player's number; `None` for an anonymous one).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fight {
    pub attacked: bool,
    pub won: bool,
    pub opponent: Option<i64>,
}

/// A row seen in a frame: the fight, and the earliest and the latest its time allows
/// (seconds since 1970, see `list::Ago::range`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sighting {
    pub fight: Fight,
    pub range: (i64, i64),
}

/// A row kept: the row seen right above it in the list (`None` where none was seen there
/// yet), and the record read of its battle, once its record was opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Listed {
    pub id: i64,
    pub above: Option<i64>,
    pub fight: Fight,
    pub range: (i64, i64),
    pub battle: Option<i64>,
}

/// A battle already saved in `battles` that is not yet linked to any `list_rows` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnlinkedBattle {
    pub id: i64,
    pub fight: Fight,
    /// Unix epoch seconds when Rio first saw the battle record (`battles.seen_at`).
    pub seen_at: i64,
}

/// One visible list slot after alignment and persistence, used to cross-match unlinked
/// `battles` without mislinking ambiguous candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisibleRow {
    /// Persisted `list_rows.id`, when this slot resolved to a kept or newly saved row.
    pub id: Option<i64>,
    /// Whether this slot is confirmed (`sure`) and eligible to receive an automatic link.
    pub sure: bool,
    pub fight: Option<Fight>,
    pub range: Option<(i64, i64)>,
    pub battle: Option<i64>,
}

/// Which row kept a row seen is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Match {
    /// The row kept at this index: the rows beside it say so, or it was told so a frame ago.
    Kept(usize),
    /// Likely the row kept at this index: it alone tells so, and nothing beside it tells
    /// either way. Not sure enough to say which rows stand beside it.
    Likely(usize),
    /// A row not kept yet.
    New,
    /// Not known: the row did not read, or it may be either of several rows kept. Whether
    /// its record was read, where all of those say the same.
    Unsure(Option<bool>),
}

/// What a row in sight was told to be: the row kept, where one is told (surely or likely),
/// and whether its record was read, where that is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Sight {
    pub row: Option<Told>,
    pub read: Option<bool>,
}

/// What a frame's rows were told to be, and the rows kept that stand right above the first
/// of them and right under the last, where those are surely known: the list's edges cut
/// them, and their buttons may show still.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Sights {
    pub rows: Vec<Sight>,
    pub above: Option<Told>,
    pub below: Option<Told>,
}

/// Two ranges of one battle's time may miss each other by this much: a row read a moment
/// before the minute turns.
pub(crate) const SLACK: i64 = 60;

/// Whether a row seen may be a row kept: the same fight, at a time both allow.
fn like(seen: &Sighting, kept: &Listed) -> bool {
    seen.fight == kept.fight
        && seen.range.0 <= kept.range.1 + SLACK
        && kept.range.0 <= seen.range.1 + SLACK
}

/// Whether a row seen may be a name-plate flicker of a row kept: same side, same result,
/// overlapping time range, both named players (anonymous `?` is never confused with a name
/// plate), and only the opponent plate differs.
fn plate_flicker(seen: &Sighting, kept: &Listed) -> bool {
    seen.fight.attacked == kept.fight.attacked
        && seen.fight.won == kept.fight.won
        && seen.fight.opponent.is_some()
        && kept.fight.opponent.is_some()
        && seen.fight.opponent != kept.fight.opponent
        && seen.range.0 <= kept.range.1 + SLACK
        && kept.range.0 <= seen.range.1 + SLACK
}

/// Whether two time ranges overlap by at least half the narrower range's span.
pub(crate) fn ranges_overlap_half(one: (i64, i64), other: (i64, i64)) -> bool {
    let shared = one.1.min(other.1) - one.0.max(other.0);
    shared * 2 >= (one.1 - one.0).min(other.1 - other.0)
}

/// Stricter time-overlap check for promoting an open single-row chain boundary from
/// `Match::Likely` to `Match::Kept`: prevents sliver overlaps across day boundaries from
/// connecting unrelated days while accepting minute and hour re-observations.
fn boundary_time_fits(seen: (i64, i64), kept: (i64, i64)) -> bool {
    let narrower = (seen.1 - seen.0).min(kept.1 - kept.0);
    let shared = seen.1.min(kept.1) - seen.0.max(kept.0);
    if narrower > 3600 {
        ranges_overlap_half(seen, kept)
    } else if narrower > SLACK {
        shared >= 0
    } else {
        shared >= -SLACK
    }
}

/// Which of the rows kept each row in sight is (`seen`, from the top; `None` for a row that
/// did not read). `carried` tells the rows that were told a frame ago (see `shift`): the
/// numbers of the rows kept they are.
///
/// A row told a frame ago is that row (one that tells another fight now is not told: the
/// list does not change, so its reading is off). From a row told, the row kept beside it is the row
/// in sight beside it, where that tells the same. Of the rest, a row is a row kept if the
/// rows kept beside that one are what the list shows beside it: two rows side by side that
/// are two kept side by side are sure (if they could be no other two), an open named chain
/// boundary sitting cleanly beside newer or older rows with zero ambiguity is confirmed,
/// and any ambiguous single row stays likely.
pub fn align(kept: &[Listed], seen: &[Option<Sighting>], carried: &[Option<i64>]) -> Vec<Match> {
    align_with_battles(kept, seen, carried, &[])
}

/// Like [`align`], also taking unlinked `battles` into account so a boundary row that already
/// owns a battle is never promoted when an unlinked battle of the same fight competes for the
/// same visible time window.
pub fn align_with_battles(
    kept: &[Listed],
    seen: &[Option<Sighting>],
    carried: &[Option<i64>],
    unlinked: &[UnlinkedBattle],
) -> Vec<Match> {
    let index: HashMap<i64, usize> = kept
        .iter()
        .enumerate()
        .map(|(at, row)| (row.id, at))
        .collect();
    let above: Vec<Option<usize>> = kept
        .iter()
        .map(|row| row.above.and_then(|id| index.get(&id).copied()))
        .collect();
    let mut below = vec![None; kept.len()];
    for (at, above) in above.iter().enumerate() {
        if let Some(above) = above {
            below[*above] = Some(at);
        }
    }
    // The run of rows side by side a row kept stands in (its top row), and how far down.
    let stand = |at: usize| {
        let up = std::iter::successors(Some(at), |at| above[*at]).take(kept.len());
        up.enumerate()
            .last()
            .map_or((at, 0), |(down, top)| (top, down as isize))
    };
    let stands: Vec<(usize, isize)> = (0..kept.len()).map(stand).collect();
    // The rows of each run, and those of them that have a record: by the run's top row.
    let mut runs: HashMap<usize, (usize, usize)> = HashMap::new();
    for (at, (run, _)) in stands.iter().enumerate() {
        let (records, rows) = runs.entry(*run).or_default();
        *records += usize::from(kept[at].battle.is_some());
        *rows += 1;
    }
    // Two rows kept that are one row of the list, kept twice: in two runs, telling the
    // same fight at the same time (half the time the narrower of them allows, at least).
    let twice = |a: usize, b: usize| {
        stands[a].0 != stands[b].0
            && kept[a].fight == kept[b].fight
            && ranges_overlap_half(kept[a].range, kept[b].range)
    };
    // Of rows kept that are one row kept twice, prefer one that already has a battle
    // record, then the run with more records, then the longer run, then the row kept first;
    // `None` if they are not all one row.
    let one = |fitting: &[usize]| {
        let first = *fitting.first()?;
        let weight = |at: &&usize| {
            (
                kept[**at].battle.is_some(),
                runs[&stands[**at].0],
                std::cmp::Reverse(**at),
            )
        };
        let all = fitting.iter().all(|at| *at == first || twice(*at, first));
        fitting.iter().max_by_key(weight).filter(|_| all).copied()
    };
    // A row told a frame ago that tells another fight now: its reading is off.
    let off = |(row, id): (&Option<Sighting>, &Option<i64>)| {
        let known = id.and_then(|id| index.get(&id)).map(|at| &kept[*at]);
        row.filter(|row| known.is_none_or(|known| like(row, known)))
    };
    let seen: Vec<Option<Sighting>> = seen.iter().zip(carried).map(off).collect();
    let same = |row: usize, at: usize| seen[row].as_ref().is_some_and(|row| like(row, &kept[at]));
    // The rows in sight above and under a row, and the rows kept above and under one.
    let beside = |row: usize| {
        [
            row.checked_sub(1),
            Some(row + 1).filter(|row| *row < seen.len()),
        ]
    };
    let kept_beside = |at: usize| [above[at], below[at]];
    // Whether the row kept `at` may be the row in sight `row`, going by where it is kept:
    // not in the run of a row told at another place than the list shows it; and along its
    // run up and down, as far as the list shows rows, each row kept is the row in sight
    // there (or a `twice` duplicate of a row already told there; `backed` if a row that
    // read or was told says so too).
    let fits = |told: &[Option<usize>], row: usize, at: usize| -> Option<bool> {
        // A row told that stands in the same run stands as far from it there as here.
        let apart = |(other, told): (usize, &Option<usize>)| {
            let (run, down) = stands[(*told)?];
            (run == stands[at].0).then_some((down - stands[at].1, other as isize - row as isize))
        };
        let mut apart = told.iter().enumerate().filter_map(apart);
        if apart.any(|(kept, shown)| kept != shown) {
            return None;
        }
        let mut backed = false;
        for (step, next) in [(-1, &above), (1, &below)] {
            let (mut shown, mut known) = (row as isize + step, next[at]);
            let inside = |shown: isize| usize::try_from(shown).ok().filter(|at| *at < seen.len());
            while let (Some(here), Some(at)) = (inside(shown), known) {
                match (told[here], &seen[here]) {
                    (Some(told), _) if told != at && !twice(told, at) => return None,
                    (None, Some(_)) if !same(here, at) || told.contains(&Some(at)) => return None,
                    (Some(_), _) | (None, Some(_)) => backed = true,
                    (None, None) => {}
                }
                (shown, known) = (shown + step, next[at]);
            }
        }
        Some(backed)
    };
    // Checks whether `at` (a read duplicate of an unread `told[row]`) can safely replace
    // `told[row]` without hard-conflicting with any visible row along `at`'s run (tolerating
    // `twice` duplicates and single-row polluted `plate_flicker` neighbors).
    let fits_promoting_read = |told: &[Option<usize>], row: usize, at: usize| -> bool {
        let apart = |(other, t): (usize, &Option<usize>)| {
            if other == row {
                return None;
            }
            let (run, down) = stands[(*t)?];
            (run == stands[at].0).then_some((down - stands[at].1, other as isize - row as isize))
        };
        if told
            .iter()
            .enumerate()
            .filter_map(apart)
            .any(|(k, s)| k != s)
        {
            return false;
        }
        let inside = |shown: isize| usize::try_from(shown).ok().filter(|i| *i < seen.len());
        for (step, next) in [(-1, &above), (1, &below)] {
            let (mut shown, mut known) = (row as isize + step, next[at]);
            while let (Some(here), Some(k)) = (inside(shown), known) {
                match (told[here], &seen[here]) {
                    (Some(t), _) if t == k || twice(t, k) => {}
                    (Some(_), _) => {
                        // A polluted flicker neighbor in `k`'s run does not disqualify `at`
                        // if `seen[here]` matches `k` except for opponent plate.
                        if !seen[here]
                            .as_ref()
                            .is_some_and(|s| plate_flicker(s, &kept[k]))
                        {
                            return false;
                        }
                    }
                    (None, Some(s)) if same(here, k) || plate_flicker(s, &kept[k]) => {}
                    (None, Some(_)) => return false,
                    (None, None) => {}
                }
                (shown, known) = (shown + step, next[k]);
            }
        }
        true
    };
    // Tells what the rows kept tell of the rows in sight, from the rows told already.
    let tell = |told: &mut Vec<Option<usize>>| {
        loop {
            let found = {
                let told: &[Option<usize>] = told;
                // From a row told to the rows beside it.
                let reached = (0..seen.len()).find_map(|row| {
                    let at = told[row]?;
                    let next = beside(row).into_iter().zip(kept_beside(at));
                    next.flat_map(|(shown, known)| shown.zip(known))
                        .find(|(shown, known)| {
                            told[*shown].is_none()
                                && same(*shown, *known)
                                && !told.contains(&Some(*known))
                        })
                });
                // A row that only one row kept can be, as the rows along its run say.
                let backed = || {
                    (0..seen.len()).find_map(|row| {
                        let free = |at: &usize| same(row, *at) && !told.contains(&Some(*at));
                        let backed = |at: &usize| fits(told, row, *at) == Some(true);
                        let fitting = (0..kept.len()).filter(free).filter(backed);
                        let fitting: Vec<usize> = fitting.collect();
                        Some((row, one(&fitting).filter(|_| told[row].is_none())?))
                    })
                };
                reached.or_else(backed)
            };
            let Some((row, at)) = found else {
                break;
            };
            told[row] = Some(at);
        }
    };
    // If an unread row in `told` has a `twice` duplicate in another run that already owns a
    // battle record (and whose run does not hard-conflict with `seen`), promote to the read
    // row and re-run `tell` so broken duplicate chains heal instead of hiding read badges.
    let promote_read = |told: &mut Vec<Option<usize>>| {
        let mut changed = false;
        for row in 0..seen.len() {
            let Some(cur) = told[row] else {
                continue;
            };
            if kept[cur].battle.is_some() {
                continue;
            }
            let read_dups: Vec<usize> = (0..kept.len())
                .filter(|&cand| {
                    kept[cand].battle.is_some()
                        && twice(cur, cand)
                        && same(row, cand)
                        && !told.contains(&Some(cand))
                        && fits_promoting_read(told, row, cand)
                })
                .collect();
            if let Some(best) = one(&read_dups) {
                told[row] = Some(best);
                changed = true;
            }
        }
        if changed {
            tell(told);
        }
    };
    // What the rows kept tell by themselves stands, if they tell every row that read: what
    // was carried may be off where rows that tell the same stand side by side. Else, the
    // rows carried are those rows, and the rows kept tell the rest.
    let mut told: Vec<Option<usize>> = vec![None; seen.len()];
    tell(&mut told);
    promote_read(&mut told);
    if told
        .iter()
        .zip(&seen)
        .any(|(told, seen)| told.is_none() && seen.is_some())
    {
        // The rows carried, each taken for the row `by` further down its run, and what the
        // rows kept tell from them; `None` if a row carried has no such row, or one that
        // tells another fight (as carried, by 0, such a row is left out).
        let from = |by: isize| {
            let mut told: Vec<Option<usize>> = vec![None; seen.len()];
            for (row, id) in carried.iter().enumerate().take(seen.len()) {
                let Some(at) = id.and_then(|id| index.get(&id).copied()) else {
                    continue;
                };
                let step = |at: usize, _| if by > 0 { below[at] } else { above[at] };
                let known = (0..by.abs()).try_fold(at, step);
                match known.filter(|at| same(row, *at) && !told.contains(&Some(*at))) {
                    Some(at) => told[row] = Some(at),
                    None if by == 0 => {}
                    None => return None,
                }
            }
            tell(&mut told);
            promote_read(&mut told);
            told.iter().any(Option::is_some).then_some(told)
        };
        // Whether the list shows, beside a row told, another row than the one kept there.
        let torn = |told: &[Option<usize>]| {
            (0..seen.len()).any(|row| {
                let Some(at) = told[row] else {
                    return false;
                };
                let sides = beside(row).into_iter().zip(kept_beside(at));
                sides
                    .flat_map(|(shown, known)| shown.zip(known))
                    .any(|(shown, known)| {
                        seen[shown].is_some()
                            && told[shown].is_none_or(|t| t != known && !twice(t, known))
                    })
            })
        };
        // What was carried may be a row or two off along a run of rows that tell the same
        // (the list's move between two frames was mistaken): if the rows kept do not fit
        // the rows as carried, and fit them a row or two further along, that is what they
        // are. Else the list shows what the rows kept do not tell, and they give way.
        let carried = from(0).unwrap_or_else(|| vec![None; seen.len()]);
        let along = || {
            [1, -1, 2, -2]
                .into_iter()
                .filter_map(from)
                .find(|told| !torn(told))
        };
        told = if torn(&carried) {
            along().unwrap_or(carried)
        } else {
            carried
        };
    }
    // The rest, from the last up: a new battle stands above the older ones like it.
    let mut matches: Vec<Match> = told
        .iter()
        .map(|told| told.map_or(Match::Unsure(None), Match::Kept))
        .collect();
    let mut taken: Vec<usize> = told.iter().flatten().copied().collect();
    let mut handled: Vec<bool> = told.iter().map(Option::is_some).collect();
    let mut flicker_handled: Vec<bool> = vec![false; seen.len()];

    // Partial-run fallback for 1-row name-plate flicker: when >= 2 visible rows match a
    // kept run at exact relative offsets and exactly 1 visible row differs only in opponent
    // plate (`plate_flicker`, with zero hard conflicts), keep the intact rows as `Likely`
    // and mark the flickered row `Unsure(None)` instead of duplicating all rows as `New`.
    let unmatched_readable = (0..seen.len())
        .filter(|&r| !handled[r] && seen[r].is_some())
        .count();
    if unmatched_readable >= 2 {
        struct Partial {
            run: usize,
            matched: Vec<(usize, usize)>,
            flickered: usize,
            battles: usize,
            min_kept: usize,
        }
        let mut seen_placements: Vec<(usize, isize)> = Vec::new();
        let mut partials: Vec<Partial> = Vec::new();
        let inside = |shown: isize| usize::try_from(shown).ok().filter(|i| *i < seen.len());
        for row in 0..seen.len() {
            if handled[row] || seen[row].is_none() {
                continue;
            }
            for at in 0..kept.len() {
                if !same(row, at) || taken.contains(&at) {
                    continue;
                }
                let placement = (stands[at].0, stands[at].1 - row as isize);
                if seen_placements.contains(&placement) {
                    continue;
                }
                seen_placements.push(placement);
                // Map every visible row in this run's span to its kept index.
                let mut slots: Vec<Option<usize>> = vec![None; seen.len()];
                slots[row] = Some(at);
                for (step, next) in [(-1, &above), (1, &below)] {
                    let (mut shown, mut known) = (row as isize + step, next[at]);
                    while let (Some(here), Some(k)) = (inside(shown), known) {
                        slots[here] = Some(k);
                        (shown, known) = (shown + step, next[k]);
                    }
                }
                // Verify consistency with any already-told rows.
                let consistent_told = (0..seen.len()).all(|r| match (told[r], slots[r]) {
                    (Some(t), Some(k)) => t == k || twice(t, k),
                    (Some(t), None) => stands[t].0 != placement.0,
                    _ => true,
                });
                if !consistent_told {
                    continue;
                }
                let mut matched = Vec::new();
                let mut total_matched = 0usize;
                let mut flickered = Vec::new();
                let mut hard_conflict = false;
                for r in 0..seen.len() {
                    let Some(k) = slots[r] else {
                        continue;
                    };
                    if told[r].is_some() {
                        total_matched += 1;
                    } else if let Some(s) = &seen[r] {
                        if same(r, k) && !taken.contains(&k) {
                            total_matched += 1;
                            matched.push((r, k));
                        } else if plate_flicker(s, &kept[k]) {
                            flickered.push(r);
                        } else {
                            hard_conflict = true;
                            break;
                        }
                    }
                }
                if !hard_conflict
                    && flickered.len() == 1
                    && total_matched >= 2
                    && !matched.is_empty()
                {
                    let battles = matched
                        .iter()
                        .filter(|&&(_, k)| kept[k].battle.is_some())
                        .count();
                    let min_kept = matched.iter().map(|&(_, k)| k).min().unwrap_or(usize::MAX);
                    partials.push(Partial {
                        run: placement.0,
                        matched,
                        flickered: flickered[0],
                        battles,
                        min_kept,
                    });
                }
            }
        }
        if !partials.is_empty() {
            let first = &partials[0];
            let all_same_run = partials.iter().all(|p| {
                p.flickered == first.flickered
                    && p.matched.len() == first.matched.len()
                    && p.matched
                        .iter()
                        .zip(&first.matched)
                        .all(|(&(r1, k1), &(r2, k2))| r1 == r2 && (k1 == k2 || twice(k1, k2)))
            });
            if all_same_run {
                let best = partials
                    .iter()
                    .max_by_key(|p| (p.battles, runs[&p.run], std::cmp::Reverse(p.min_kept)))
                    .expect("non-empty partials");
                for &(r, k) in &best.matched {
                    matches[r] = Match::Likely(k);
                    taken.push(k);
                    handled[r] = true;
                    flicker_handled[r] = true;
                }
                matches[best.flickered] = Match::Unsure(None);
                handled[best.flickered] = true;
                flicker_handled[best.flickered] = true;
            } else {
                // Multiple distinct non-duplicate runs fit with 1 flicker: never duplicate
                // into `New`; report `Unsure` (carrying read status if all candidates agree).
                for r in 0..seen.len() {
                    if handled[r] {
                        continue;
                    }
                    let matched_kept: Vec<usize> = partials
                        .iter()
                        .filter_map(|p| p.matched.iter().find(|&&(mr, _)| mr == r).map(|&(_, k)| k))
                        .collect();
                    let touched_flicker = partials.iter().any(|p| p.flickered == r);
                    if matched_kept.len() == partials.len() && !touched_flicker {
                        let read = kept[matched_kept[0]].battle.is_some();
                        let agreed = matched_kept
                            .iter()
                            .all(|&k| kept[k].battle.is_some() == read);
                        matches[r] = Match::Unsure(agreed.then_some(read));
                        handled[r] = true;
                    } else if !matched_kept.is_empty() || touched_flicker {
                        matches[r] = Match::Unsure(None);
                        handled[r] = true;
                    }
                }
            }
        }
    }

    let alone = |at: usize| above[at].is_none() && below[at].is_none();
    for row in (0..seen.len()).rev() {
        let (false, Some(sighting)) = (handled[row], &seen[row]) else {
            continue;
        };
        let free = |at: &usize| same(row, *at) && !taken.contains(at);
        let mut fitting: Vec<usize> = (0..kept.len())
            .filter(free)
            .filter(|at| fits(&told, row, *at).is_some())
            .collect();
        // Of rows kept alone, nothing but the time tells one from another: the one whose
        // time fits best, the latest of those (a list that was up before Rio looked tells
        // no earliest time), the one kept last.
        let shared = |at: &usize| {
            let (kept, seen) = (kept[*at].range, sighting.range);
            kept.1.min(seen.1) - kept.0.max(seen.0)
        };
        if fitting.len() > 1 && fitting.iter().all(|at| alone(*at)) {
            fitting = fitting
                .into_iter()
                .max_by_key(|at| (shared(at), kept[*at].range.1, *at))
                .into_iter()
                .collect();
        } else if let Some(one) = one(&fitting) {
            fitting = vec![one];
        }
        // If this unmatched row sits immediately beside an already-told row whose existing
        // kept neighbor matches it except for opponent plate, treat it as a plate flicker
        // (`Unsure(None)`) rather than inserting a duplicate `New` row and severing the link.
        let adjacent_flicker = || {
            beside(row).into_iter().enumerate().any(|(side, adj)| {
                let Some(adj_row) = adj else {
                    return false;
                };
                let Some(adj_kept) = told[adj_row] else {
                    return false;
                };
                // side 0 is `row - 1` (above `row`), so `row` is `below[adj_kept]`.
                // side 1 is `row + 1` (below `row`), so `row` is `above[adj_kept]`.
                let expected = if side == 0 {
                    below[adj_kept]
                } else {
                    above[adj_kept]
                };
                expected.is_some_and(|exp| plate_flicker(sighting, &kept[exp]))
            })
        };
        matches[row] = match fitting[..] {
            [] if adjacent_flicker() => Match::Unsure(None),
            [] => Match::New,
            [only] if alone(only) => {
                told[row] = Some(only);
                Match::Kept(only)
            }
            [only] => Match::Likely(only),
            [first, ..] => {
                let read = kept[first].battle.is_some();
                let agreed = fitting.iter().all(|at| kept[*at].battle.is_some() == read);
                Match::Unsure(agreed.then_some(read))
            }
        };
        if let [only] = fitting[..] {
            taken.push(only);
        }
    }

    // Boundary 1-row confirmation pass: when >= 2 rows are visible with zero ambiguity or
    // flicker, an open named edge of an existing chain sitting cleanly beside newer or older
    // rows can be promoted from `Match::Likely` to `Match::Kept` so `Store::tell_rows` joins
    // the chain instead of leaving it permanently severed.
    if seen.len() >= 2 && !matches.iter().any(|m| matches!(m, Match::Unsure(_))) {
        let snapshot = matches.clone();
        for row in 0..seen.len() {
            let (Match::Likely(only), false, Some(sighting)) =
                (snapshot[row], flicker_handled[row], &seen[row])
            else {
                continue;
            };
            let cand = &kept[only];
            if cand.fight.opponent.is_none()
                || sighting.range.0 <= 0
                || cand.range.0 <= 0
                || !boundary_time_fits(sighting.range, cand.range)
            {
                continue;
            }
            let top_edge_at_bottom = row == seen.len() - 1
                && above[only].is_none()
                && below[only].is_some()
                && (0..row).all(|u| {
                    matches!(snapshot[u], Match::Kept(_) | Match::New)
                        && seen[u].as_ref().is_some_and(|su| {
                            su.range.0 > 0
                                && su.range.1 + SLACK >= cand.range.0
                                && su.range.1 + SLACK >= sighting.range.0
                        })
                });
            let bottom_edge_at_top = row == 0
                && below[only].is_none()
                && above[only].is_some()
                && (1..seen.len()).all(|d| {
                    matches!(snapshot[d], Match::Kept(_) | Match::New)
                        && seen[d].as_ref().is_some_and(|sd| {
                            sd.range.0 > 0
                                && cand.range.1 + SLACK >= sd.range.0
                                && sighting.range.1 + SLACK >= sd.range.0
                        })
                });
            if !top_edge_at_bottom && !bottom_edge_at_top {
                continue;
            }
            let other_visible_competes = (0..seen.len())
                .any(|r| r != row && seen[r].as_ref().is_some_and(|s| like(s, cand)));
            let other_kept_competes =
                (0..kept.len()).any(|k| k != only && !twice(only, k) && like(sighting, &kept[k]));
            let unlinked_battle_competes = cand.battle.is_some()
                && unlinked.iter().any(|b| {
                    b.fight == sighting.fight
                        && b.seen_at >= sighting.range.0 - SLACK
                        && b.seen_at <= sighting.range.1 + SLACK
                });
            if !other_visible_competes && !other_kept_competes && !unlinked_battle_competes {
                matches[row] = Match::Kept(only);
            }
        }
    }

    matches
}

/// Matches confirmed (`sure`), unlinked visible list rows against unlinked `battles`
/// records whose `seen_at` is consistent with each row's time range and surrounding row order.
///
/// Only strictly unique 1-to-1 pairs (one battle fitting the row, and no other unlinked
/// visible or off-screen kept row fitting that battle) are returned as `(visible_index,
/// battle_id)`. Ambiguous cases (close consecutive fights against the same opponent,
/// overlapping anonymous rows, or unbounded `range.0 <= 0`) are left unlinked.
pub fn match_unlinked_battles(
    visible: &[VisibleRow],
    kept: &[Listed],
    unlinked: &[UnlinkedBattle],
) -> Vec<(usize, i64)> {
    if visible.is_empty() || unlinked.is_empty() {
        return Vec::new();
    }
    let index: HashMap<i64, usize> = kept
        .iter()
        .enumerate()
        .map(|(at, row)| (row.id, at))
        .collect();
    let above: Vec<Option<usize>> = kept
        .iter()
        .map(|row| row.above.and_then(|id| index.get(&id).copied()))
        .collect();
    let mut below = vec![None; kept.len()];
    for (at, parent) in above.iter().enumerate() {
        if let Some(parent) = parent {
            below[*parent] = Some(at);
        }
    }
    let stands: Vec<usize> = (0..kept.len())
        .map(|at| {
            std::iter::successors(Some(at), |cur| above[*cur])
                .take(kept.len())
                .last()
                .unwrap_or(at)
        })
        .collect();
    let twice = |a: usize, b: usize| {
        stands[a] != stands[b]
            && kept[a].fight == kept[b].fight
            && ranges_overlap_half(kept[a].range, kept[b].range)
    };
    let chain_bounds = |at: usize| -> (i64, i64) {
        let (mut min_t, mut max_t) = kept[at].range;
        for anc in std::iter::successors(above[at], |cur| above[*cur]).take(kept.len()) {
            max_t = max_t.min(kept[anc].range.1);
        }
        for desc in std::iter::successors(below[at], |cur| below[*cur]).take(kept.len()) {
            if kept[desc].range.0 > 0 {
                min_t = min_t.max(kept[desc].range.0);
            }
        }
        (min_t, max_t)
    };
    let visible_bounds: Vec<Option<(i64, i64)>> = (0..visible.len())
        .map(|i| {
            let (mut min_t, mut max_t) = visible[i].range?;
            for upper in &visible[..i] {
                if let Some((_, lu)) = upper.range {
                    max_t = max_t.min(lu);
                }
            }
            for lower in &visible[i + 1..] {
                if let Some((ed, _)) = lower.range
                    && ed > 0
                {
                    min_t = min_t.max(ed);
                }
            }
            if let Some(rid) = visible[i].id
                && let Some(&ki) = index.get(&rid)
            {
                let (c_min, c_max) = chain_bounds(ki);
                if c_min > 0 {
                    min_t = min_t.max(c_min);
                }
                max_t = max_t.min(c_max);
            }
            Some((min_t, max_t))
        })
        .collect();
    let battle_fits =
        |battle: &UnlinkedBattle, fight: Fight, bounds: (i64, i64), require_lower: bool| {
            if battle.fight != fight {
                return false;
            }
            let (min_t, max_t) = bounds;
            if require_lower && min_t <= 0 {
                return false;
            }
            (min_t <= 0 || battle.seen_at >= min_t - SLACK) && battle.seen_at <= max_t + SLACK
        };

    let mut matched = Vec::new();
    for (i, slot) in visible.iter().enumerate() {
        let (true, Some(rid), None, Some(fight), Some(raw_range), Some(bounds)) = (
            slot.sure,
            slot.id,
            slot.battle,
            slot.fight,
            slot.range,
            visible_bounds[i],
        ) else {
            continue;
        };
        if raw_range.0 <= 0 {
            continue;
        }
        let fitting_battles: Vec<&UnlinkedBattle> = unlinked
            .iter()
            .filter(|b| battle_fits(b, fight, bounds, true))
            .collect();
        let [only_battle] = fitting_battles[..] else {
            continue;
        };
        let other_visible_fits = visible.iter().enumerate().any(|(j, other)| {
            if j == i || other.battle.is_some() || other.id == Some(rid) {
                return false;
            }
            let (Some(other_fight), Some(other_bounds)) = (other.fight, visible_bounds[j]) else {
                return false;
            };
            battle_fits(only_battle, other_fight, other_bounds, false)
        });
        if other_visible_fits {
            continue;
        }
        let kept_idx = index.get(&rid).copied();
        let offscreen_kept_fits = kept.iter().enumerate().any(|(k, row)| {
            if row.battle.is_some()
                || visible.iter().any(|v| v.id == Some(row.id))
                || kept_idx.is_some_and(|ki| ki == k || twice(ki, k))
            {
                return false;
            }
            battle_fits(only_battle, row.fight, chain_bounds(k), false)
        });
        if !offscreen_kept_fits {
            matched.push((i, only_battle.id));
        }
    }
    matched
}

fn shifts_min<T>(
    before: &[Option<T>],
    now: &[Option<T>],
    needed: usize,
    same: impl Fn(&T, &T) -> bool,
) -> Vec<isize> {
    if needed == 0 {
        return Vec::new();
    }
    let fits = |by: &isize| {
        let mut alike = 0;
        for (row, now) in now.iter().enumerate() {
            let at = usize::try_from(row as isize + by).ok();
            match (at.and_then(|at| before.get(at)), now) {
                (Some(Some(before)), Some(now)) if same(before, now) => alike += 1,
                (Some(Some(_)), Some(_)) => return false,
                _ => {}
            }
        }
        alike >= needed
    };
    let far = before.len().max(now.len()) as isize;
    (0..far)
        .flat_map(|by| [by, -by])
        .skip(1)
        .filter(fits)
        .collect()
}

/// The moves of the list between two frames that their rows allow, the least first: `by`
/// where every row of `now` is the row `by` further down in `before` (`same` tells two
/// readings of one row), going by two rows read in both, or by all there are of fewer. None
/// if the frames share too little: the list jumped, or it is another list. Several where
/// the rows both frames show tell the same: such rows do not tell how far the list moved.
pub fn shifts<T>(
    before: &[Option<T>],
    now: &[Option<T>],
    same: impl Fn(&T, &T) -> bool,
) -> Vec<isize> {
    let read = |rows: &[Option<T>]| rows.iter().flatten().count();
    let needed = read(before).min(read(now)).min(2);
    shifts_min(before, now, needed, same)
}

/// Single-row overlap move candidates when `shifts` (requiring 2 rows) finds none during a
/// fast scroll: every overlapping pair of read rows must agree, with at least 1 row shared.
/// Callers must validate these candidates against the scroll pictures via `moved_one`.
pub fn shifts_one<T>(
    before: &[Option<T>],
    now: &[Option<T>],
    same: impl Fn(&T, &T) -> bool,
) -> Vec<isize> {
    let read = |rows: &[Option<T>]| rows.iter().flatten().count();
    let needed = read(before).min(read(now)).min(1);
    shifts_min(before, now, needed, same)
}

/// A line of the list's picture: how bright its parts are, from the left (see
/// `list::picture`).
pub type Band = [u8; 12];

/// How unlike two pictures of the list are if the list moved `down` lines down the screen
/// between them: the mean difference of the lines both show, `None` if they share fewer
/// than `SHARED`.
pub fn unlike(before: &[Band], now: &[Band], down: f32) -> Option<f32> {
    let down = down.round() as isize;
    let pairs = now.iter().enumerate().filter_map(|(at, now)| {
        let before = before.get(usize::try_from(at as isize - down).ok()?)?;
        Some(
            before
                .iter()
                .zip(now)
                .map(|(a, b)| u32::from(a.abs_diff(*b))),
        )
    });
    let (mut sum, mut count) = (0u32, 0u32);
    for pair in pairs {
        sum += pair.sum::<u32>();
        count += 1;
    }
    (count >= SHARED).then(|| sum as f32 / (count * 12) as f32)
}

/// Two pictures compare over this many lines at least: a row's height.
const SHARED: u32 = 165;
/// A move's pictures are clearly more alike than another's at this much of its unlikeness.
const CLEARLY: f32 = 0.6;
/// Maximum mean channel brightness difference (out of 255) for a 1-row overlap scroll
/// candidate to be confirmed by the list's scroll band pictures.
const ONE_ROW_UNLIKE: f32 = 4.0;

/// Which of the moves the rows allow (each with how far down it takes the rows) the list
/// made: the only one; of several, the one whose pictures are clearly more alike than any
/// other's (the rows cut by the list's edges are in them, and tell where rows in full sight
/// do not). `None` where the pictures do not tell either.
pub fn moved(moves: &[(isize, f32)], before: &[Band], now: &[Band]) -> Option<isize> {
    if let [(only, _)] = moves {
        return Some(*only);
    }
    let mut seen: Vec<(f32, isize)> = moves
        .iter()
        .filter_map(|(by, down)| Some((unlike(before, now, *down)?, *by)))
        .collect();
    seen.sort_by(|a, b| a.0.total_cmp(&b.0));
    match seen[..] {
        [(least, by), (next, _), ..] if least <= next * CLEARLY && next > 0.0 => Some(by),
        _ => None,
    }
}

/// Validates 1-row overlap move candidates (`shifts_one`) against the scroll band pictures
/// (`unlike`). Even a single candidate must be physically confirmed (`unlike <= ONE_ROW_UNLIKE`)
/// so a dimmed or unrelated frame is never mistaken for a fast scroll.
pub fn moved_one(moves: &[(isize, f32)], before: &[Band], now: &[Band]) -> Option<isize> {
    if moves.is_empty() {
        return None;
    }
    let mut seen: Vec<(f32, isize)> = moves
        .iter()
        .filter_map(|&(by, down)| Some((unlike(before, now, down)?, by)))
        .collect();
    seen.sort_by(|a, b| a.0.total_cmp(&b.0));
    match seen[..] {
        [(least, by)] if least <= ONE_ROW_UNLIKE => Some(by),
        [(least, by), (next, _), ..]
            if least <= ONE_ROW_UNLIKE && least <= next * CLEARLY && next > 0.0 =>
        {
            Some(by)
        }
        _ => None,
    }
}

/// Whether the list stood still between two frames though a row reads otherwise: the rows
/// at the same tops (`tops`: before and now, a pixel off at most), one of them alike at
/// least and one not alike at most. A press draws a ring over the row pressed, and the row
/// does not read, or reads otherwise, while the ring spreads.
pub fn still<T>(
    tops: (&[f32], &[f32]),
    before: &[Option<T>],
    now: &[Option<T>],
    same: impl Fn(&T, &T) -> bool,
) -> bool {
    let level = |(before, now): (&f32, &f32)| (before - now).abs() <= 1.0;
    let alike = |(before, now): (&Option<T>, &Option<T>)| match (before, now) {
        (Some(before), Some(now)) => same(before, now),
        _ => false,
    };
    let alike = before.iter().zip(now).filter(|pair| alike(*pair)).count();
    tops.0.len() == tops.1.len()
        && tops.0.iter().zip(tops.1).all(level)
        && before.len() == now.len()
        && alike >= 1
        && alike + 1 >= now.len()
}

/// The range of a battle's time kept so far, narrowed by what a row tells of it now.
pub fn narrowed(kept: (i64, i64), seen: (i64, i64)) -> (i64, i64) {
    let (earliest, latest) = (kept.0.max(seen.0), kept.1.min(seen.1));
    if earliest <= latest {
        (earliest, latest)
    } else {
        kept
    }
}

/// One row along a connected `list_rows` chain (ordered newest-first, from top to bottom)
/// used to mutually tighten battle time ranges via order monotonicity and `battles.seen_at`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChainRow {
    pub range: (i64, i64),
    /// Unix epoch seconds of `battles.seen_at` when this row is linked to a battle record.
    pub seen_at: Option<i64>,
}

/// Tightens the `(earliest, latest)` time ranges along a connected `list_rows` chain
/// (ordered newest-first, from top to bottom) using two invariants:
///
/// 1. A linked battle occurred at or before its detail record was first observed
///    (`latest <= seen_at`).
/// 2. The list order never changes, so an upper row is never older than a lower row
///    (`upper.earliest >= lower.earliest`, `lower.latest <= upper.latest`).
///
/// Any individual constraint that would invert a row's bounds (`earliest > latest`), such as
/// clock skew or `SLACK` jitter, is skipped non-destructively so valid ranges are preserved.
/// Already-inverted input rows are left untouched and never propagate to neighbors.
pub fn tighten_chain(chain: &[ChainRow]) -> Vec<(i64, i64)> {
    let mut ranges: Vec<(i64, i64)> = chain.iter().map(|row| row.range).collect();
    if ranges.is_empty() {
        return ranges;
    }
    let valid = |range: (i64, i64)| range.0 <= range.1;

    // 1. A linked battle occurred at or before its detail record was first observed.
    for (range, row) in ranges.iter_mut().zip(chain) {
        if !valid(*range) {
            continue;
        }
        if let Some(seen_at) = row.seen_at.filter(|&at| at > 0)
            && seen_at < range.1
            && range.0 <= seen_at
        {
            range.1 = seen_at;
        }
    }

    // 2. Top-to-bottom upper-bound propagation: a lower row is never newer than the row above it.
    for i in 1..ranges.len() {
        let upper = ranges[i - 1];
        let lower = &mut ranges[i];
        if valid(upper) && valid(*lower) && upper.1 < lower.1 && lower.0 <= upper.1 {
            lower.1 = upper.1;
        }
    }

    // 3. Bottom-to-top lower-bound propagation: an upper row is never older than the row below it.
    for i in (0..ranges.len() - 1).rev() {
        let lower = ranges[i + 1];
        let upper = &mut ranges[i];
        if valid(lower) && valid(*upper) && lower.0 > 0 && lower.0 > upper.0 && lower.0 <= upper.1 {
            upper.0 = lower.0;
        }
    }

    ranges
}

/// What a frame of the game shows, for telling how long the list has been up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shows {
    List,
    /// A battle record: opened from the list, which stays up behind it.
    Record,
    Other,
}

/// How long the list of records has been up. Its rows tell the time as it was when the
/// list came up ("5分前" stays "5分前" for as long as the list is left open: seen on
/// 2026-11-18 for a quarter of an hour), so what a row tells counts from then. A list that
/// was up before Rio looked has no such time.
#[derive(Debug, Default)]
pub struct Up {
    /// When the list came up (seconds since 1970) where Rio saw it come, and when the list
    /// or a record over it was last seen.
    up: Option<(Option<i64>, Instant)>,
    /// When another screen was last seen.
    other: Option<Instant>,
}

/// The list is gone when neither it nor a record was seen for this long: a record opens
/// and closes over it in less.
const GONE: Duration = Duration::from_secs(2);
/// The list came up under Rio's eyes if another screen was seen this shortly before it.
const JUST: Duration = Duration::from_millis(1500);

impl Up {
    /// What a frame read at `now` shows, `clock` seconds since 1970. For the list or a
    /// record: when the list came up, `None` if Rio did not see it come.
    pub fn see(&mut self, shows: Shows, now: Instant, clock: i64) -> Option<i64> {
        let gone = |seen: Instant| now.duration_since(seen) > GONE;
        if self.up.is_some_and(|(_, seen)| gone(seen)) {
            self.up = None;
        }
        if shows == Shows::Other {
            self.other = Some(now);
            return None;
        }
        let since = match self.up {
            Some((since, _)) => since,
            None => {
                let just = |other: Instant| now.duration_since(other) <= JUST;
                (shows == Shows::List && self.other.is_some_and(just)).then_some(clock)
            }
        };
        self.up = Some((since, now));
        since
    }
}

/// What the pointer is over as the list shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Pointed {
    /// The row in full sight at this index.
    Row(usize),
    /// The row at this index, by the ring the game draws where a press lands: the press
    /// that opened the record, whatever the pointer is over. `over` keeps the row under
    /// the cursor, if any, as a fallback when the pressed row disagrees with the record.
    Pressed { row: usize, over: Option<usize> },
    /// The game, but none of the rows in full sight.
    Elsewhere,
    /// Not known: the pointer is not over the game.
    #[default]
    Unknown,
}

/// What the pointer is over: `at` on the measured screen (`None` off the game), the rows in
/// full sight with their tops at `tops`, each `tall` high and reaching `across`.
pub fn pointed(at: Option<(f32, f32)>, tops: &[f32], tall: f32, across: (f32, f32)) -> Pointed {
    let Some((x, y)) = at else {
        return Pointed::Unknown;
    };
    let over = |top: &f32| (across.0..across.1).contains(&x) && (*top..top + tall).contains(&y);
    tops.iter()
        .position(over)
        .map_or(Pointed::Elsewhere, Pointed::Row)
}

/// A row of the list as it was told when the list was last seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Told {
    pub id: i64,
    /// Whether the row is surely this one (`Match::Kept`), or only likely.
    pub sure: bool,
    pub fight: Fight,
    pub battle: Option<i64>,
}

/// The row a record was opened from: the rows the list showed last (`None` for a row not
/// told), what the pointer or press ring showed then, the fight the record shows and the
/// battle's number.
///
/// When a press ring was seen (`Pointed::Pressed`):
/// - If the pressed row tells the record's fight, it is that row.
/// - If the pressed row is untold (`None`), return `None` so another row is not mislinked.
/// - If the pressed row tells another fight (stale or mismatched press), fall back to the
///   cursor row (`over`) if it tells the fight (stopping with `None` if `over` is untold and
///   no row already holds this `battle`), then to the row holding this `battle`, then to a
///   unique unlinked matching row only when every visible row is told.
///
/// Without a press ring: of the rows that tell the record's fight, take the one under the
/// pointer (stopping if the pointer is over an untold row and no row holds this `battle`),
/// else the row holding this `battle`, else the first unlinked matching row.
pub fn opened(rows: &[Option<Told>], pointed: Pointed, fight: Fight, battle: i64) -> Option<i64> {
    let told = rows
        .iter()
        .enumerate()
        .filter_map(|(at, row)| Some((at, row.as_ref()?)));
    let like: Vec<(usize, &Told)> = told.filter(|(_, row)| row.fight == fight).collect();
    let own = like.iter().find(|(_, row)| row.battle == Some(battle));
    let cursor_at = |at: usize| match rows.get(at) {
        Some(Some(row)) if row.fight == fight => Some(Some(row.id)),
        Some(None) => Some(own.map(|(_, row)| row.id)),
        _ => None,
    };
    if let Pointed::Pressed { row: at, over } = pointed {
        match rows.get(at) {
            Some(Some(row)) if row.fight == fight => return Some(row.id),
            Some(None) => return None,
            _ => {}
        }
        if let Some(at) = over
            && let Some(resolved) = cursor_at(at)
        {
            return resolved;
        }
        if let Some((_, row)) = own {
            return Some(row.id);
        }
        if rows.iter().any(Option::is_none) {
            return None;
        }
        let free: Vec<&Told> = like
            .iter()
            .filter(|(_, row)| row.battle.is_none())
            .map(|(_, row)| *row)
            .collect();
        return match free[..] {
            [only] => Some(only.id),
            _ => None,
        };
    }
    if let Pointed::Row(at) = pointed
        && let Some(resolved) = cursor_at(at)
    {
        return resolved;
    }
    let free = like.iter().find(|(_, row)| row.battle.is_none());
    own.or(free).map(|(_, row)| row.id)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{
        Band, ChainRow, Fight, Listed, Match, Pointed, Shows, Sighting, Told, UnlinkedBattle, Up,
        VisibleRow, align, align_with_battles, match_unlinked_battles, moved, narrowed, opened,
        pointed, shifts, still, tighten_chain, unlike,
    };

    /// A fight against the player `opponent`: a defense won.
    fn fight(opponent: i64) -> Fight {
        Fight {
            attacked: false,
            won: true,
            opponent: Some(opponent),
        }
    }

    /// A row that tells a minute ending at `at`.
    fn seen(opponent: i64, at: i64) -> Option<Sighting> {
        Some(Sighting {
            fight: fight(opponent),
            range: (at - 60, at),
        })
    }

    /// The rows kept, numbered from 100 on: runs of rows seen side by side, each from its
    /// top, a row an opponent and the end of its minute.
    fn kept(runs: &[&[(i64, i64)]]) -> Vec<Listed> {
        let mut rows: Vec<Listed> = Vec::new();
        for run in runs {
            for (at, (opponent, time)) in run.iter().enumerate() {
                let id = 100 + rows.len() as i64;
                rows.push(Listed {
                    id,
                    above: (at > 0).then_some(id - 1),
                    fight: fight(*opponent),
                    range: (time - 60, *time),
                    battle: None,
                });
            }
        }
        rows
    }

    /// The rows in sight told with none carried from a frame ago.
    fn fresh(kept: &[Listed], seen: &[Option<Sighting>]) -> Vec<Match> {
        align(kept, seen, &vec![None; seen.len()])
    }

    use Match::{Kept, Likely, New, Unsure};

    #[test]
    fn rows_never_seen_are_new() {
        assert_eq!(fresh(&[], &[seen(1, 9000), seen(2, 8000)]), [New, New]);
    }

    #[test]
    fn rows_side_by_side_are_the_rows_kept_side_by_side() {
        let kept = kept(&[&[(1, 9000), (2, 8000), (3, 7000)]]);
        assert_eq!(
            fresh(&kept, &[seen(1, 9000), seen(2, 8000), seen(3, 7000)]),
            [Kept(0), Kept(1), Kept(2)]
        );
        // The list scrolled: the rows further down.
        assert_eq!(
            fresh(&kept, &[seen(2, 8000), seen(3, 7000)]),
            [Kept(1), Kept(2)]
        );
        // A battle since: one more row on top.
        assert_eq!(
            fresh(&kept, &[seen(4, 9900), seen(1, 9000), seen(2, 8000)]),
            [New, Kept(0), Kept(1)]
        );
        // Rows under the last kept.
        assert_eq!(
            fresh(&kept, &[seen(2, 8000), seen(3, 7000), seen(4, 6000)]),
            [Kept(1), Kept(2), New]
        );
    }

    #[test]
    fn named_open_boundary_row_confirms_beside_new_rows_while_ambiguous_stays_likely() {
        // Two newer battles above the open top edge of a named chain: confirmed so the chain
        // connects instead of staying permanently severed.
        let kept = kept(&[&[(1, 9000), (2, 8000)]]);
        let rows = [seen(4, 9900), seen(5, 9800), seen(1, 9000)];
        assert_eq!(fresh(&kept, &rows), [New, New, Kept(0)]);
        let two = self::kept(&[&[(1, 9000), (2, 8000)], &[(4, 9900), (5, 9800)]]);
        assert_eq!(
            align(&two, &rows, &[Some(102), Some(103), None]),
            [Kept(2), Kept(3), Kept(0)]
        );
        // An anonymous boundary row stays `Likely` when unbacked (cannot distinguish players).
        let mut anon_kept = self::kept(&[&[(1, 9000), (2, 8000)]]);
        anon_kept[0].fight.opponent = None;
        let anon_row = Some(Sighting {
            fight: Fight {
                opponent: None,
                ..fight(1)
            },
            range: (8940, 9000),
        });
        assert_eq!(
            fresh(&anon_kept, &[seen(4, 9900), seen(5, 9800), anon_row]),
            [New, New, Likely(0)]
        );
    }

    #[test]
    fn a_row_told_a_frame_ago_is_that_row() {
        let kept = kept(&[&[(1, 9000), (2, 8000), (3, 7000)]]);
        // Open named bottom edge above older new rows confirms directly and when carried.
        let rows = [seen(3, 7000), seen(4, 6000), seen(5, 5000)];
        assert_eq!(fresh(&kept, &rows), [Kept(2), New, New]);
        assert_eq!(
            align(&kept, &rows, &[Some(102), None, None]),
            [Kept(2), New, New]
        );
        // An anonymous bottom edge stays `Likely` until carried from a prior frame.
        let mut anon_kept = self::kept(&[&[(1, 9000), (2, 8000), (3, 7000)]]);
        anon_kept[2].fight.opponent = None;
        let anon_rows = [
            Some(Sighting {
                fight: Fight {
                    opponent: None,
                    ..fight(3)
                },
                range: (6940, 7000),
            }),
            seen(4, 6000),
            seen(5, 5000),
        ];
        assert_eq!(fresh(&anon_kept, &anon_rows), [Likely(2), New, New]);
        assert_eq!(
            align(&anon_kept, &anon_rows, &[Some(102), None, None]),
            [Kept(2), New, New]
        );
        // A row told a frame ago that tells another fight now is not told anew: the list
        // does not change under Rio's eyes, so the reading is off (a press draws a ring
        // over the row pressed).
        assert_eq!(
            align(&kept, &rows, &[Some(100), None, None]),
            [Unsure(None), New, New]
        );
    }

    #[test]
    fn a_row_kept_alone_is_told_by_itself() {
        // No row was ever seen beside it: there is nothing beside it to go by.
        let one = kept(&[&[(1, 9000)]]);
        assert_eq!(fresh(&one, &[seen(1, 9000)]), [Kept(0)]);
        assert_eq!(fresh(&one, &[seen(2, 9000)]), [New], "another opponent");
        assert_eq!(fresh(&one, &[seen(1, 5000)]), [New], "another time");
        assert_eq!(
            fresh(&one, &[seen(1, 9100)]),
            [Kept(0)],
            "a minute that turned as the row was read"
        );
        let lost = Some(Sighting {
            fight: Fight {
                won: false,
                ..fight(1)
            },
            range: (8940, 9000),
        });
        assert_eq!(fresh(&one, &[lost]), [New], "another winner");
        // The opponent beaten again within the minute: the newer battle stands on top.
        assert_eq!(fresh(&one, &[seen(1, 9000), seen(1, 9000)]), [New, Kept(0)]);
        // Two kept alone that tell the same: the one kept first stands on top.
        let two = kept(&[&[(1, 9000)], &[(1, 9000)]]);
        assert_eq!(
            fresh(&two, &[seen(1, 9000), seen(1, 9000)]),
            [Kept(0), Kept(1)]
        );
    }

    #[test]
    fn a_row_is_not_taken_for_one_of_another_day_whose_neighbours_differ() {
        // Seen on 2026-11-18: the user fought the players 22 and 18 on two days running.
        // The rows "4日前" were kept; the list, open for half an hour, then showed the rows
        // "3日前", whose times reach those of the rows a day older.
        let older: Vec<Listed> = [22, 18, 23]
            .into_iter()
            .enumerate()
            .map(|(at, opponent)| Listed {
                id: 100 + at as i64,
                above: (at > 0).then(|| 99 + at as i64),
                fight: fight(opponent),
                range: (500_000 - 86400, 500_016),
                battle: None,
            })
            .collect();
        let day = |opponent| {
            Some(Sighting {
                fight: fight(opponent),
                range: (500_000, 588_200),
            })
        };
        let newer = [day(17), day(18), day(30)];
        assert_eq!(fresh(&older, &newer), [New, New, New]);
        // Kept alone, the older row would be taken for the newer: of two kept alone, the
        // one whose time fits better is.
        let alone = [
            Listed {
                above: None,
                ..older[1]
            },
            Listed {
                id: 200,
                above: None,
                fight: fight(18),
                range: (500_000, 588_200),
                battle: Some(7),
            },
        ];
        assert_eq!(fresh(&alone, &newer[1..2]), [Kept(1)]);
    }

    #[test]
    fn two_rows_that_tell_the_same_are_told_by_the_rows_beside_them() {
        // The same opponent beaten twice within the minute, then another.
        let twins = kept(&[&[(1, 9000), (1, 9000), (2, 8000)]]);
        assert_eq!(
            fresh(&twins, &[seen(1, 9000), seen(2, 8000)]),
            [Kept(1), Kept(2)],
            "the one just above the row below"
        );
        assert_eq!(
            fresh(&twins, &[seen(1, 9000), seen(1, 9000)]),
            [Kept(0), Kept(1)],
            "both in sight"
        );
        assert_eq!(
            fresh(&twins, &[seen(1, 9000)]),
            [Unsure(Some(false))],
            "alone in sight, it may be either: neither was read"
        );
        let twins = kept(&[&[(2, 9900), (1, 9000), (1, 9000)]]);
        assert_eq!(
            fresh(&twins, &[seen(2, 9900), seen(1, 9000)]),
            [Kept(0), Kept(1)],
            "the one just under the row above"
        );
    }

    #[test]
    fn a_row_that_may_be_either_of_two_is_read_where_both_are() {
        let mut twins = kept(&[&[(1, 9000), (1, 9000), (2, 8000)]]);
        twins[0].battle = Some(7);
        assert_eq!(fresh(&twins, &[seen(1, 9000)]), [Unsure(None)]);
        twins[1].battle = Some(8);
        assert_eq!(fresh(&twins, &[seen(1, 9000)]), [Unsure(Some(true))]);
    }

    #[test]
    fn a_new_row_like_one_kept_stands_above_it() {
        // The opponent beaten again: the row kept is the older of the two.
        let kept = kept(&[&[(1, 9000), (2, 8000)]]);
        assert_eq!(
            fresh(&kept, &[seen(1, 9000), seen(1, 9000), seen(2, 8000)]),
            [New, Kept(0), Kept(1)]
        );
    }

    #[test]
    fn a_row_that_did_not_read_is_not_told() {
        let kept = kept(&[&[(1, 9000), (2, 8000), (3, 7000)]]);
        assert_eq!(
            fresh(&kept, &[seen(1, 9000), seen(2, 8000), None]),
            [Kept(0), Kept(1), Unsure(None)]
        );
        // The rows on either side of it tell each other.
        assert_eq!(
            fresh(&kept, &[seen(1, 9000), None, seen(3, 7000)]),
            [Kept(0), Unsure(None), Kept(2)]
        );
    }

    #[test]
    fn rows_side_by_side_are_two_kept_only_where_the_rows_beyond_them_fit_too() {
        // The rows of the players 5, 6 and 7 were kept; the list shows 5, 6 and 8 with a
        // different fight result or non-overlapping time: genuinely other rows.
        let kept = kept(&[&[(5, 9000), (6, 8990), (7, 8980)]]);
        let lost_8 = Some(Sighting {
            fight: Fight {
                won: false,
                ..fight(8)
            },
            range: (8920, 8980),
        });
        assert_eq!(
            fresh(&kept, &[seen(5, 9000), seen(6, 8990), lost_8]),
            [New, New, New],
            "different result on third row is not a plate flicker"
        );
        assert_eq!(
            fresh(&kept, &[seen(5, 9000), seen(6, 8990), seen(8, 8500)]),
            [New, New, New],
            "non-overlapping time on third row is not a plate flicker"
        );
        // When only the opponent plate differs at the same (attacked, won, time), treat it
        // as a 1-row plate flicker so the 2 intact rows are not duplicated into Match::New.
        assert_eq!(
            fresh(&kept, &[seen(5, 9000), seen(6, 8990), seen(8, 8980)]),
            [Likely(0), Likely(1), Unsure(None)]
        );
    }

    #[test]
    fn one_flickered_row_in_three_does_not_duplicate_intact_rows() {
        let mut rows = kept(&[&[(11, 9000), (45, 9000), (10, 9000)]]);
        rows[0].battle = Some(308);
        rows[1].battle = Some(307);
        rows[2].battle = Some(306);

        // Top row flickers to an unregistered (-1) or split plate.
        assert_eq!(
            fresh(&rows, &[seen(-1, 9000), seen(45, 9000), seen(10, 9000)]),
            [Unsure(None), Likely(1), Likely(2)],
            "top row flicker preserves middle and bottom rows"
        );
        // Middle row flickers.
        assert_eq!(
            fresh(&rows, &[seen(11, 9000), seen(-1, 9000), seen(10, 9000)]),
            [Likely(0), Unsure(None), Likely(2)],
            "middle row flicker preserves top and bottom rows"
        );
        // Bottom row flickers.
        assert_eq!(
            fresh(&rows, &[seen(11, 9000), seen(45, 9000), seen(-1, 9000)]),
            [Likely(0), Likely(1), Unsure(None)],
            "bottom row flicker preserves top and middle rows"
        );
        // Two of three rows flickering is rejected (no false match on 1 row alone).
        assert_eq!(
            fresh(&rows, &[seen(-1, 9000), seen(-2, 9000), seen(10, 9000)]),
            [New, New, New],
            "two flickering rows do not trigger 1-row partial fallback"
        );
        // Carried intact rows prevent an adjacent flickered row from becoming Match::New.
        assert_eq!(
            align(
                &rows,
                &[seen(11, 9000), seen(45, 9000), seen(-1, 9000)],
                &[Some(100), Some(101), None],
            ),
            [Kept(0), Kept(1), Unsure(None)],
            "carried rows block adjacent plate flicker from creating New row"
        );
    }

    #[test]
    fn broken_chain_with_duplicate_runs_prefers_read_rows_and_bridges_via_twice() {
        // Reproduces the exact duplicate/split DB topology:
        // Run A: 100(11,r) -> 101(45,r) -> 102(10,r) -> 103(20,u)   (103 is unread dup of 105)
        // Run B: 104(999,u)-> 105(20,r) -> 106(11,r)                (104 is flicker of 102)
        // Run C: 107(888,u)-> 108(45,u) -> 109(10,u)                (unread duplicate run)
        let mut rows = kept(&[
            &[(11, 9000), (45, 9000), (10, 9000), (20, 9000)],
            &[(999, 9000), (20, 9000), (11, 9000)],
            &[(888, 9000), (45, 9000), (10, 9000)],
        ]);
        rows[0].battle = Some(308);
        rows[1].battle = Some(307);
        rows[2].battle = Some(306);
        rows[5].battle = Some(305);
        rows[6].battle = Some(304);

        // Viewing [10, 20, 11] must resolve to the read rows [102r, 105r, 106r], never
        // the unread duplicates 109u or 103u.
        assert_eq!(
            fresh(&rows, &[seen(10, 9000), seen(20, 9000), seen(11, 9000)]),
            [Kept(2), Kept(5), Kept(6)]
        );
        // Even with a flicker on the top row of [11, 45, 10], duplicate runs resolve to
        // the read run (101r, 102r) rather than the unread duplicate run (108u, 109u).
        assert_eq!(
            fresh(&rows, &[seen(-1, 9000), seen(45, 9000), seen(10, 9000)]),
            [Unsure(None), Likely(1), Likely(2)]
        );
    }

    #[test]
    fn rows_the_rows_kept_tell_are_not_told_otherwise_by_what_was_carried() {
        // Seen on 2026-11-18: the player 3 beaten three times, between two other rows.
        let kept = kept(&[&[(6, 9100), (3, 9000), (3, 9000), (3, 9000), (7, 8000)]]);
        let rows = [seen(3, 9000), seen(3, 9000), seen(3, 9000)];
        assert_eq!(fresh(&kept, &rows), [Kept(1), Kept(2), Kept(3)]);
        assert_eq!(
            align(&kept, &rows, &[Some(102), Some(103), None]),
            [Kept(1), Kept(2), Kept(3)],
            "carried one off, the third would be a fourth such row"
        );
        // Two of the three may be either two: there, what was carried tells.
        assert_eq!(
            fresh(&kept, &rows[..2]),
            [Unsure(Some(false)), Unsure(Some(false))]
        );
        assert_eq!(
            align(&kept, &rows[..2], &[Some(102), Some(103)]),
            [Kept(2), Kept(3)]
        );
    }

    #[test]
    fn rows_carried_one_off_are_the_rows_the_run_tells() {
        // Seen on 2026-11-18: three rows that tell the same (the player 14 thrice), then
        // another, which stands in a run of its own (the two runs were never seen to meet).
        let kept = kept(&[
            &[(10, 9100), (14, 9000), (14, 9000), (14, 9000)],
            &[(15, 8000), (12, 7000)],
        ]);
        let rows = [seen(14, 9000), seen(14, 9000), seen(15, 8000)];
        // The second and the third of the three, carried as the first and the second: the
        // other row would stand under the second, where the third is kept; once shifted to
        // `[2, 3]`, the named open top edge of the next run confirms as `Kept(4)`.
        assert_eq!(
            align(&kept, &rows, &[Some(101), Some(102), None]),
            [Kept(2), Kept(3), Kept(4)]
        );
        // Carried as they are, they stay.
        assert_eq!(
            align(&kept, &rows, &[Some(102), Some(103), None]),
            [Kept(2), Kept(3), Kept(4)]
        );
        // A row never seen under one of the three: rather under the last of them, where no
        // row is kept, than under the first.
        let rows = [seen(14, 9000), seen(16, 8500)];
        assert_eq!(align(&kept, &rows, &[Some(101), None]), [Kept(3), New]);
        // Where no move along the run fits, the list shows what was not kept: a row never
        // seen under the row above the three, and they give way.
        let rows = [seen(10, 9100), seen(16, 8500)];
        assert_eq!(align(&kept, &rows, &[Some(100), None]), [Kept(0), New]);
    }

    #[test]
    fn of_rows_kept_alone_at_any_time_the_latest_is_the_row() {
        // A list that was up before Rio looked tells no earliest time: a row of three days
        // ago is like the rows kept of that player then and before. It is the latest.
        let alone = kept(&[&[(14, 5000)], &[(14, 9000)], &[(14, 1000)]]);
        let open = Some(Sighting {
            fight: fight(14),
            range: (i64::MIN / 2, 9000),
        });
        assert_eq!(fresh(&alone, &[open]), [Kept(1)]);
    }

    #[test]
    fn a_row_kept_twice_is_the_one_of_the_run_with_more_records() {
        // Seen on 2026-11-18: rows told one off were kept anew, and two runs tell the same
        // rows at the same time.
        let mut twice = kept(&[
            &[(4, 9000), (5, 8000), (6, 7000)],
            &[(4, 9000), (5, 8000), (6, 7000), (3, 6000)],
        ]);
        twice[5].battle = Some(6);
        let rows = [seen(4, 9000), seen(5, 8000), seen(6, 7000)];
        assert_eq!(fresh(&twice, &rows), [Kept(3), Kept(4), Kept(5)]);
        assert_eq!(fresh(&twice, &rows[..1]), [Likely(3)], "alone in sight too");
        // Rows that tell the same at another time are other rows: either may be in sight.
        let other = kept(&[&[(4, 9000), (5, 8000)], &[(4, 9050), (5, 8050)]]);
        assert_eq!(
            fresh(&other, &[seen(4, 9020), seen(5, 8020)]),
            [Unsure(Some(false)), Unsure(Some(false))]
        );
    }

    #[test]
    fn two_runs_meet_at_an_open_named_boundary_or_when_carried() {
        let kept = kept(&[&[(1, 9000), (2, 8000)], &[(3, 7000), (4, 6000)]]);
        let rows = [seen(2, 8000), seen(3, 7000), seen(4, 6000)];
        assert_eq!(fresh(&kept, &rows), [Kept(1), Kept(2), Kept(3)]);
        assert_eq!(
            align(&kept, &rows, &[Some(101), None, None]),
            [Kept(1), Kept(2), Kept(3)]
        );
        // Anonymous boundary stays `Likely` when fresh, and confirms once carried.
        let mut anon_kept = self::kept(&[&[(1, 9000), (2, 8000)], &[(3, 7000), (4, 6000)]]);
        anon_kept[1].fight.opponent = None;
        let anon_rows = [
            Some(Sighting {
                fight: Fight {
                    opponent: None,
                    ..fight(2)
                },
                range: (7940, 8000),
            }),
            seen(3, 7000),
            seen(4, 6000),
        ];
        assert_eq!(fresh(&anon_kept, &anon_rows), [Likely(1), Kept(2), Kept(3)]);
        assert_eq!(
            align(&anon_kept, &anon_rows, &[Some(101), None, None]),
            [Kept(1), Kept(2), Kept(3)]
        );
    }

    #[test]
    fn a_row_is_not_the_row_kept_under_another_where_it_tells_another_fight() {
        // The rows 1, 2, 3 were kept side by side, wrongly: the list shows 4 under 1.
        let kept = kept(&[&[(1, 9000), (2, 8000), (3, 7000)]]);
        let rows = [seen(1, 9000), seen(4, 8500)];
        assert_eq!(align(&kept, &rows, &[Some(100), None]), [Kept(0), New]);
        // With nothing carried, what was kept counts: the row above is not the row kept.
        assert_eq!(fresh(&kept, &rows), [New, New]);
    }

    #[test]
    fn a_row_is_not_a_row_kept_that_stands_elsewhere_in_the_run_of_a_row_told() {
        // The players 5 and 6 fought a day ago and two days ago, in the same order. The rows
        // of two days ago were kept under the row of player 7; the list moves up to the
        // rows of a day ago, which stand above that row.
        let kept = kept(&[&[(7, 9000), (5, 8990), (6, 8980)]]);
        let rows = [seen(5, 9050), seen(6, 9040), seen(7, 9000)];
        assert_eq!(
            align(&kept, &rows, &[None, None, Some(100)]),
            [New, New, Kept(0)]
        );
    }

    #[test]
    fn the_list_moves_by_the_rows_two_frames_share() {
        let same = |a: &u8, b: &u8| a == b;
        let rows = |rows: &[u8]| rows.iter().map(|row| Some(*row)).collect::<Vec<_>>();
        let moves = |before: &[u8], now: &[u8]| shifts(&rows(before), &rows(now), same);
        assert_eq!(moves(&[1, 2, 3], &[1, 2, 3]), [0]);
        assert_eq!(moves(&[1, 2, 3], &[2, 3, 4]), [1]);
        assert_eq!(moves(&[2, 3, 4], &[1, 2, 3]), [-1]);
        assert_eq!(moves(&[1, 2, 3], &[2, 3]), [1], "a row left full sight");
        assert_eq!(moves(&[2, 3], &[2, 3, 4]), [0], "a row came into it");
        assert!(
            moves(&[1, 2, 3], &[3, 4, 5]).is_empty(),
            "one row is too little"
        );
        assert!(moves(&[1, 2, 3], &[4, 5, 6]).is_empty());
        assert_eq!(moves(&[1], &[1]), [0], "a list of one row");
        assert!(moves(&[], &[1]).is_empty());
        // Twins: the rows beside them tell how far.
        assert_eq!(moves(&[7, 7, 3], &[7, 3, 4]), [1]);
        // Rows that tell the same and no other in sight do not tell how far. Seen on
        // 2026-11-18: two of three such rows, then all three, were taken for no move, and
        // the rows were told one off.
        assert_eq!(moves(&[7, 7, 7], &[7, 7, 7]), [0, 1, -1]);
        assert_eq!(moves(&[7, 7], &[7, 7, 7]), [0, -1]);
        // A row that did not read in one of the frames is no row against it.
        assert_eq!(
            shifts(&[Some(1), None, Some(3)], &rows(&[1, 2, 3]), same),
            [0]
        );
        assert_eq!(shifts(&[Some(1), None], &rows(&[1, 2]), same), [0]);
    }

    /// The picture of a list scrolled `down` lines: a row is 175 lines, 165 as bright as
    /// its number says and 10 white ones.
    fn picture(rows: &[u8], down: usize) -> Vec<Band> {
        let line = |at: usize| match at % 175 {
            165.. => [255; 12],
            _ => [rows[at / 175]; 12],
        };
        (down..down + 662).map(line).collect()
    }

    #[test]
    fn of_the_moves_the_rows_allow_the_pictures_tell_the_one() {
        // Three rows that tell the same (70) between others. The list showed the second and
        // the third in full, and moved 100 lines down the screen: all three show now. By
        // the rows, it moved 100 lines down or 75 up.
        let rows = [10, 70, 70, 70, 20, 30, 40];
        let (before, now) = (picture(&rows, 250), picture(&rows, 150));
        assert_eq!(unlike(&before, &now, 100.0), Some(0.0));
        assert!(unlike(&before, &now, -75.0).is_some_and(|unlike| unlike > 5.0));
        assert_eq!(unlike(&before, &now, 600.0), None, "too little shared");
        assert_eq!(moved(&[(0, -75.0), (-1, 100.0)], &before, &now), Some(-1));
        // Among rows that all tell the same, the pictures tell no more than the rows.
        let rows = [70; 7];
        let (before, now) = (picture(&rows, 250), picture(&rows, 150));
        assert_eq!(moved(&[(0, -75.0), (-1, 100.0)], &before, &now), None);
        // One move allowed is the move; none is none.
        assert_eq!(moved(&[(1, 30.0)], &[], &[]), Some(1));
        assert_eq!(moved(&[], &before, &now), None);
    }

    #[test]
    fn single_row_overlap_moves_require_picture_confirmation() {
        let same = |a: &u8, b: &u8| a == b;
        let rows = |rows: &[u8]| rows.iter().map(|row| Some(*row)).collect::<Vec<_>>();
        // 3 rows scrolling by 2 rows shares only 1 full row: `shifts` returns empty,
        // `shifts_one` finds +2.
        assert!(super::shifts(&rows(&[1, 2, 3]), &rows(&[3, 4, 5]), same).is_empty());
        assert_eq!(
            super::shifts_one(&rows(&[1, 2, 3]), &rows(&[3, 4, 5]), same),
            [2]
        );
        // 2 rows scrolling by 1 row also shares only 1 full row.
        assert!(super::shifts(&rows(&[1, 2]), &rows(&[2, 3]), same).is_empty());
        assert_eq!(super::shifts_one(&rows(&[1, 2]), &rows(&[2, 3]), same), [1]);

        let list = [10, 40, 80, 120, 160, 200, 240];
        let before = picture(&list, 0);
        let fast_scrolled = picture(&list, 350);
        // Physical displacement (-350 px) matches picture -> confirmed.
        assert_eq!(
            super::moved_one(&[(2, -350.0)], &before, &fast_scrolled),
            Some(2)
        );
        // Wrong displacement or missing picture -> rejected.
        assert_eq!(
            super::moved_one(&[(2, -175.0)], &before, &fast_scrolled),
            None
        );
        assert_eq!(super::moved_one(&[(2, -350.0)], &[], &[]), None);
        // Dimmed screen (brightness halved) -> rejected even at matching offset.
        let dimmed: Vec<Band> = fast_scrolled
            .iter()
            .map(|band| band.map(|v| v / 2))
            .collect();
        assert_eq!(super::moved_one(&[(2, -350.0)], &before, &dimmed), None);
        // Monotone identical rows with ambiguous candidates -> rejected.
        let same_rows = [70; 7];
        let (flat_before, flat_now) = (picture(&same_rows, 0), picture(&same_rows, 350));
        assert_eq!(
            super::moved_one(&[(2, -350.0), (-2, 350.0)], &flat_before, &flat_now),
            None
        );
    }

    #[test]
    fn the_list_stands_still_where_its_rows_keep_their_tops() {
        let same = |a: &u8, b: &u8| a == b;
        let tops = [398.0, 572.0, 747.0];
        let rows = [Some(1), Some(2), Some(3)];
        let stood =
            |tops_now: &[f32], now: &[Option<u8>]| still((&tops[..], tops_now), &rows, now, same);
        assert!(
            stood(&[398.4, 572.3, 747.0], &[Some(1), None, Some(3)]),
            "the row pressed does not read"
        );
        assert!(
            stood(&tops, &[Some(1), Some(9), Some(3)]),
            "or reads otherwise"
        );
        assert!(
            !stood(&tops, &[Some(1), Some(9), Some(8)]),
            "two rows differ"
        );
        assert!(
            !stood(&[393.0, 567.0, 742.0], &[Some(1), None, Some(3)]),
            "it moved"
        );
        assert!(!stood(&tops[..2], &rows[..2]), "fewer rows");
        assert!(!stood(&tops, &[None, None, None]), "no row to go by");
        // Two rows in sight, the one pressed.
        assert!(still(
            (&tops[..2], &tops[..2]),
            &rows[..2],
            &[Some(1), Some(7)],
            same
        ));
    }

    #[test]
    fn a_time_told_again_narrows_the_range() {
        assert_eq!(narrowed((1000, 4600), (2000, 5600)), (2000, 4600));
        assert_eq!(narrowed((1000, 4600), (0, 9000)), (1000, 4600));
        assert_eq!(
            narrowed((1000, 2000), (2030, 3000)),
            (1000, 2000),
            "ranges that miss each other narrow nothing"
        );
    }

    /// What the frames from `from` to `to` (milliseconds after `start`, one every half second)
    /// tell when they all show the same: the last of them. The clock runs with them, from
    /// 1000 seconds.
    fn frames(up: &mut Up, shows: Shows, start: Instant, from: u64, to: u64) -> Option<i64> {
        let mut told = None;
        for millis in (from..=to).step_by(500) {
            let clock = 1000 + (millis / 1000) as i64;
            told = up.see(shows, start + Duration::from_millis(millis), clock);
        }
        told
    }

    #[test]
    fn the_list_is_up_since_it_came_under_rios_eyes() {
        let start = Instant::now();
        let mut up = Up::default();
        frames(&mut up, Shows::Other, start, 0, 0);
        assert_eq!(
            frames(&mut up, Shows::List, start, 100, 100),
            Some(1000),
            "seen to come up"
        );
        assert_eq!(
            frames(&mut up, Shows::List, start, 600, 60_000),
            Some(1000),
            "left open"
        );
        // A record opened over it, read for a while, and closed again.
        frames(&mut up, Shows::Other, start, 60_100, 60_100);
        assert_eq!(
            frames(&mut up, Shows::Record, start, 60_400, 90_000),
            Some(1000)
        );
        frames(&mut up, Shows::Other, start, 90_100, 90_100);
        assert_eq!(
            frames(&mut up, Shows::List, start, 90_500, 90_500),
            Some(1000),
            "the same list"
        );
        // Closed, and opened again later.
        frames(&mut up, Shows::Other, start, 91_000, 95_000);
        assert_eq!(
            frames(&mut up, Shows::List, start, 95_100, 95_100),
            Some(1095),
            "another list"
        );
    }

    #[test]
    fn a_list_up_before_rio_looked_has_no_time() {
        let start = Instant::now();
        let mut up = Up::default();
        assert_eq!(
            frames(&mut up, Shows::List, start, 0, 5000),
            None,
            "from the first frame, and while it stays"
        );
        // Rio paused for a minute over the list: it may have been opened anew meanwhile.
        let mut up = Up::default();
        frames(&mut up, Shows::Other, start, 0, 0);
        assert_eq!(frames(&mut up, Shows::List, start, 100, 100), Some(1000));
        assert_eq!(frames(&mut up, Shows::List, start, 60_000, 60_000), None);
        // A record already open as Rio looked, and the list behind it.
        let mut up = Up::default();
        frames(&mut up, Shows::Other, start, 0, 0);
        assert_eq!(frames(&mut up, Shows::Record, start, 100, 5000), None);
        frames(&mut up, Shows::Other, start, 5100, 5100);
        assert_eq!(frames(&mut up, Shows::List, start, 5400, 5400), None);
    }

    #[test]
    fn the_pointer_is_over_a_row_or_not() {
        let tops = [398.0, 573.0, 747.0];
        let over = |at| pointed(at, &tops, 165.0, (463.0, 1907.0));
        assert_eq!(over(Some((1750.0, 480.0))), Pointed::Row(0), "a button");
        assert_eq!(over(Some((600.0, 700.0))), Pointed::Row(1));
        assert_eq!(over(Some((1750.0, 980.0))), Pointed::Elsewhere, "a row cut");
        assert_eq!(
            over(Some((1750.0, 568.0))),
            Pointed::Elsewhere,
            "between two"
        );
        assert_eq!(
            over(Some((300.0, 480.0))),
            Pointed::Elsewhere,
            "beside the list"
        );
        assert_eq!(over(None), Pointed::Unknown, "off the game");
    }
    fn told(id: i64, opponent: i64, battle: Option<i64>) -> Option<Told> {
        Some(Told {
            id,
            sure: true,
            fight: fight(opponent),
            battle,
        })
    }

    #[test]
    fn a_record_is_the_row_that_tells_its_fight() {
        let rows = [told(11, 1, None), told(12, 2, None), None];
        assert_eq!(opened(&rows, Pointed::Row(1), fight(2), 7), Some(12));
        assert_eq!(opened(&rows, Pointed::Unknown, fight(2), 7), Some(12));
        // A touch moves no pointer: where the pointer lies says nothing against the row.
        assert_eq!(opened(&rows, Pointed::Row(0), fight(2), 7), Some(12));
        assert_eq!(opened(&rows, Pointed::Elsewhere, fight(2), 7), Some(12));
        assert_eq!(
            opened(&rows, Pointed::Unknown, fight(3), 7),
            None,
            "no such row"
        );
        // A row that has another record is the record's only from under the pointer: the
        // record may be of a row cut by the list's edge that tells the same.
        let read = [told(11, 1, Some(5))];
        assert_eq!(opened(&read, Pointed::Unknown, fight(1), 7), None);
        assert_eq!(opened(&read, Pointed::Row(0), fight(1), 7), Some(11));
        assert_eq!(opened(&read, Pointed::Unknown, fight(1), 5), Some(11));
    }

    #[test]
    fn a_record_is_the_row_the_press_lay_on() {
        let twins = [told(11, 1, None), told(12, 1, None), None];
        assert_eq!(
            opened(
                &twins,
                Pointed::Pressed {
                    row: 1,
                    over: Some(0)
                },
                fight(1),
                7
            ),
            Some(12)
        );
        assert_eq!(
            opened(
                &twins,
                Pointed::Pressed {
                    row: 2,
                    over: Some(0)
                },
                fight(1),
                7
            ),
            None,
            "a row not told: no other row is the record's"
        );
        assert_eq!(
            opened(&twins, Pointed::Pressed { row: 0, over: None }, fight(2), 7),
            None,
            "the row tells another fight and no row matches"
        );
    }

    #[test]
    fn mismatched_press_falls_back_to_cursor_or_unique_match_without_mislinking() {
        // Stale press on row 0 (fight 1) while opening fight 2:
        // 1. Cursor on row 1 (fight 2) recovers row 12 even when an untold `?` row exists.
        let with_unknown = [told(11, 1, None), told(12, 2, None), None];
        assert_eq!(
            opened(
                &with_unknown,
                Pointed::Pressed {
                    row: 0,
                    over: Some(1)
                },
                fight(2),
                7
            ),
            Some(12),
            "cursor on matching row recovers from mismatched press"
        );
        // 2. Without cursor on row 1, presence of `?` blocks unique fallback to avoid mislinking.
        assert_eq!(
            opened(
                &with_unknown,
                Pointed::Pressed { row: 0, over: None },
                fight(2),
                7
            ),
            None,
            "unknown row prevents unassisted unique fallback"
        );
        // 3. Cursor directly over `?` stops fallback without mislinking.
        assert_eq!(
            opened(
                &with_unknown,
                Pointed::Pressed {
                    row: 0,
                    over: Some(2)
                },
                fight(2),
                7
            ),
            None,
            "cursor on unknown row must not mislink to another row"
        );
        // 4. All rows known and a unique unlinked match exists -> safe fallback without cursor.
        let all_known = [told(11, 1, None), told(12, 2, None)];
        assert_eq!(
            opened(
                &all_known,
                Pointed::Pressed { row: 0, over: None },
                fight(2),
                7
            ),
            Some(12),
            "unique unlinked match recovers when no unknown rows exist"
        );
        // 5. Multiple unlinked rows with the same opponent: cursor resolves, absence stays None.
        let twins = [told(11, 1, None), told(12, 2, None), told(13, 2, None)];
        assert_eq!(
            opened(&twins, Pointed::Pressed { row: 0, over: None }, fight(2), 7),
            None,
            "ambiguous twins must not mislink without cursor"
        );
        assert_eq!(
            opened(
                &twins,
                Pointed::Pressed {
                    row: 0,
                    over: Some(2)
                },
                fight(2),
                7
            ),
            Some(13),
            "cursor disambiguates twins on mismatched press"
        );
        // 6. One twin already linked to battle 7, the other free: opening battle 7 finds own,
        // opening new battle 8 uniquely finds the remaining free row.
        let one_linked = [told(11, 1, None), told(12, 2, Some(7)), told(13, 2, None)];
        assert_eq!(
            opened(
                &one_linked,
                Pointed::Pressed { row: 0, over: None },
                fight(2),
                7
            ),
            Some(12),
            "already-linked battle recovers via own match"
        );
        assert_eq!(
            opened(
                &one_linked,
                Pointed::Pressed { row: 0, over: None },
                fight(2),
                8
            ),
            Some(13),
            "only remaining unlinked row recovers uniquely when all rows are known"
        );
        // 7. Single matching row already linked to another battle: never overwrite without cursor.
        let linked_other = [told(11, 1, None), told(12, 2, Some(7))];
        assert_eq!(
            opened(
                &linked_other,
                Pointed::Pressed { row: 0, over: None },
                fight(2),
                8
            ),
            None,
            "do not overwrite another battle without cursor"
        );
        // 8. Without press ring, cursor directly over an untold `?` row must not mislink a
        // new battle to another row (while an already-linked battle still finds its own row).
        assert_eq!(
            opened(&with_unknown, Pointed::Row(2), fight(2), 7),
            None,
            "cursor on unknown row must not mislink without press ring"
        );
        let with_unknown_owned = [told(11, 1, None), told(12, 2, Some(7)), None];
        assert_eq!(
            opened(&with_unknown_owned, Pointed::Row(2), fight(2), 7),
            Some(12),
            "already-linked battle still resolves via own"
        );
    }

    #[test]
    fn of_rows_that_tell_the_same_the_pointer_tells_the_one() {
        let twins = [told(11, 1, None), told(12, 1, None)];
        assert_eq!(opened(&twins, Pointed::Row(1), fight(1), 7), Some(12));
        // Without the pointer: the record's own row if it has one, or else the first row
        // without a record, so that both have theirs once both were opened.
        assert_eq!(opened(&twins, Pointed::Unknown, fight(1), 7), Some(11));
        let one_read = [told(11, 1, Some(7)), told(12, 1, None)];
        assert_eq!(opened(&one_read, Pointed::Unknown, fight(1), 7), Some(11));
        assert_eq!(opened(&one_read, Pointed::Unknown, fight(1), 8), Some(12));
        let both_read = [told(11, 1, Some(7)), told(12, 1, Some(8))];
        assert_eq!(opened(&both_read, Pointed::Unknown, fight(1), 9), None);
        // The pointer says the record is the other row's after all.
        assert_eq!(opened(&one_read, Pointed::Row(1), fight(1), 7), Some(12));
    }

    #[test]
    fn boundary_promotion_refuses_ambiguous_unbounded_sliver_and_competing_battle_cases() {
        // 1. Consecutive same-opponent fight right above the boundary stays `Likely`.
        let chain = kept(&[&[(1, 9000), (2, 8000)]]);
        assert_eq!(
            fresh(&chain, &[seen(4, 9900), seen(1, 9000), seen(1, 9000)]),
            [New, New, Likely(0)],
            "competing visible row against the same opponent blocks boundary promotion"
        );
        // 2. Existing chain with consecutive same-opponent top rows blocks promotion.
        let twins_top = kept(&[&[(1, 9000), (1, 9000), (2, 8000)]]);
        assert_eq!(
            fresh(&twins_top, &[seen(4, 9900), seen(5, 9800), seen(1, 9000)]),
            [New, New, Likely(0)],
            "competing kept row of the same fight blocks boundary promotion"
        );
        // 3. Unbounded `since = None` sighting (`range.0 <= 0`) blocks promotion.
        let unbounded = Some(Sighting {
            fight: fight(1),
            range: (-120, 9000),
        });
        assert_eq!(
            fresh(&chain, &[seen(4, 9900), seen(5, 9800), unbounded]),
            [New, New, Likely(0)],
            "since = None unbounded sighting must not promote boundary"
        );
        // 4. Cross-day sliver overlap (16s out of 86400s) blocks promotion.
        let older_day = vec![
            Listed {
                id: 100,
                above: None,
                fight: fight(22),
                range: (500_000 - 86_400, 500_016),
                battle: None,
            },
            Listed {
                id: 101,
                above: Some(100),
                fight: fight(18),
                range: (500_000 - 86_400, 500_016),
                battle: None,
            },
        ];
        let day_row = |opp| {
            Some(Sighting {
                fight: fight(opp),
                range: (500_000, 588_200),
            })
        };
        assert_eq!(
            fresh(&older_day, &[day_row(18), day_row(30), day_row(31)]),
            [Likely(1), New, New],
            "16s cross-day sliver must not promote yesterday's bottom edge"
        );
        // 5. Competing unlinked battle when `kept[0]` already owns a battle blocks promotion.
        let mut linked_chain = kept(&[&[(1, 9000), (2, 8000)]]);
        linked_chain[0].battle = Some(77);
        let competing = [UnlinkedBattle {
            id: 88,
            fight: fight(1),
            seen_at: 8990,
        }];
        assert_eq!(
            align_with_battles(
                &linked_chain,
                &[seen(4, 9900), seen(5, 9800), seen(1, 9000)],
                &[None; 3],
                &competing,
            ),
            [New, New, Likely(0)],
            "unlinked battle competing with already-linked boundary row blocks promotion"
        );
        // 6. When `kept[0]` is NOT linked yet, an unlinked battle is its own candidate, not a
        // competitor blocking boundary confirmation.
        let unlinked_chain = kept(&[&[(1, 9000), (2, 8000)]]);
        assert_eq!(
            align_with_battles(
                &unlinked_chain,
                &[seen(4, 9900), seen(5, 9800), seen(1, 9000)],
                &[None; 3],
                &competing,
            ),
            [New, New, Kept(0)],
            "unlinked battle for unlinked boundary row allows confirmation"
        );
    }

    #[test]
    fn match_unlinked_battles_links_unique_pairs_and_holds_ambiguous_or_out_of_order_ones() {
        let vis = |id: Option<i64>, sure: bool, opp: Option<i64>, range: (i64, i64)| VisibleRow {
            id,
            sure,
            fight: Some(Fight {
                attacked: true,
                won: true,
                opponent: opp,
            }),
            range: Some(range),
            battle: None,
        };
        let ub = |id: i64, opp: Option<i64>, seen_at: i64| UnlinkedBattle {
            id,
            fight: Fight {
                attacked: true,
                won: true,
                opponent: opp,
            },
            seen_at,
        };

        // 1. Unique 1-to-1 match across distinct opponents (and unique anonymous).
        let visible = [
            vis(Some(10), true, Some(1), (9940, 10_000)),
            vis(Some(11), true, None, (9740, 9800)),
        ];
        let unlinked = [ub(101, Some(1), 10_010), ub(102, None, 9780)];
        assert_eq!(
            match_unlinked_battles(&visible, &[], &unlinked),
            vec![(0, 101), (1, 102)]
        );

        // 2. Surrounding row ordering disambiguates two unlinked battles of the same opponent
        // when narrow neighbors bracket row 1 (`[4000, 5960]`) and exclude `6100` & `3500`.
        let bracketed = [
            vis(Some(20), true, Some(9), (5900, 5960)),
            vis(Some(21), true, Some(1), (2800, 6400)),
            vis(Some(22), true, Some(8), (4000, 4060)),
        ];
        let candidates = [
            ub(201, Some(1), 6100), // newer than row 0 -> out of order
            ub(202, Some(1), 5000), // fits strictly between row 0 and row 2
            ub(203, Some(1), 3500), // older than row 2 -> out of order
        ];
        assert_eq!(
            match_unlinked_battles(&bracketed, &[], &candidates),
            vec![(1, 202)],
            "surrounding row bounds eliminate out-of-order battles"
        );

        // 3. Close consecutive fights against the same opponent: 2 battles fit 1 row -> held.
        let one_row = [vis(Some(30), true, Some(1), (9940, 10_000))];
        let two_close = [ub(301, Some(1), 9960), ub(302, Some(1), 9990)];
        assert!(match_unlinked_battles(&one_row, &[], &two_close).is_empty());

        // 4. Two unlinked rows against the same opponent (or two anonymous rows) with 1 battle
        // -> bijective check holds both unlinked.
        let two_rows = [
            vis(Some(40), true, Some(1), (9940, 10_000)),
            vis(Some(41), true, Some(1), (9900, 9960)),
        ];
        assert!(match_unlinked_battles(&two_rows, &[], &[ub(401, Some(1), 9950)]).is_empty());
        let two_anon = [
            vis(Some(42), true, None, (9940, 10_000)),
            vis(Some(43), true, None, (9900, 9960)),
        ];
        assert!(match_unlinked_battles(&two_anon, &[], &[ub(402, None, 9950)]).is_empty());

        // 5. Unbounded `since = None` (`range.0 <= 0`) never auto-links and blocks competing rows.
        let unbounded = [vis(Some(50), true, Some(1), (-120, 10_000))];
        assert!(match_unlinked_battles(&unbounded, &[], &[ub(501, Some(1), 9980)]).is_empty());

        // 6. Off-screen unlinked kept row competing for the same battle blocks auto-link,
        // whereas a `twice` duplicate in another run does not.
        let visible_single = [vis(Some(60), true, Some(1), (9940, 10_000))];
        let offscreen_competing = vec![
            Listed {
                id: 60,
                above: None,
                fight: Fight {
                    attacked: true,
                    won: true,
                    opponent: Some(1),
                },
                range: (9940, 10_000),
                battle: None,
            },
            Listed {
                id: 61,
                above: Some(60), // same run -> distinct battle, NOT a `twice` duplicate
                fight: Fight {
                    attacked: true,
                    won: true,
                    opponent: Some(1),
                },
                range: (9920, 9980),
                battle: None,
            },
        ];
        assert!(
            match_unlinked_battles(
                &visible_single,
                &offscreen_competing,
                &[ub(601, Some(1), 9960)],
            )
            .is_empty(),
            "off-screen unlinked row in same run blocks ambiguous auto-link"
        );
        let mut dup_run = offscreen_competing;
        dup_run[1].above = None; // separate run, overlapping range -> `twice` duplicate
        assert_eq!(
            match_unlinked_battles(&visible_single, &dup_run, &[ub(601, Some(1), 9960)]),
            vec![(0, 601)],
            "broken duplicate row in another run does not block primary row"
        );
    }

    #[test]
    fn tighten_chain_propagates_monotonicity_and_seen_at_bounds() {
        let row = |earliest: i64, latest: i64, seen_at: Option<i64>| ChainRow {
            range: (earliest, latest),
            seen_at,
        };

        // Empty chain and single unlinked row are no-ops.
        assert!(tighten_chain(&[]).is_empty());
        assert_eq!(
            tighten_chain(&[row(10_000, 13_600, None)]),
            vec![(10_000, 13_600)]
        );

        // Single linked row caps `latest <= seen_at` when `earliest <= seen_at < latest`,
        // and leaves ranges untouched when `seen_at >= latest`.
        assert_eq!(
            tighten_chain(&[row(10_000, 13_600, Some(10_200))]),
            vec![(10_000, 10_200)]
        );
        assert_eq!(
            tighten_chain(&[row(10_000, 13_600, Some(20_000))]),
            vec![(10_000, 13_600)]
        );

        // Multi-hop mutual tightening:
        // R0 (top, linked with early seen_at) + R1, R2 (wide "1 day ago") + R3 (narrow older row).
        // `seen_at` propagates downward and R3.earliest propagates upward across every hop.
        let chain = [
            row(9_000, 12_600, Some(10_300)),
            row(1_000, 87_400, None),
            row(1_000, 87_400, None),
            row(10_000, 10_060, None),
        ];
        assert_eq!(
            tighten_chain(&chain),
            vec![
                (10_000, 10_300),
                (10_000, 10_300),
                (10_000, 10_300),
                (10_000, 10_060),
            ]
        );

        // Middle linked row's `seen_at` tightens itself and lower rows, but never upper rows.
        let mid_linked = [
            row(10_000, 15_000, None),
            row(10_000, 15_000, Some(11_000)),
            row(9_000, 15_000, None),
        ];
        assert_eq!(
            tighten_chain(&mid_linked),
            vec![(10_000, 15_000), (10_000, 11_000), (9_000, 11_000)]
        );
    }

    #[test]
    fn tighten_chain_falls_back_non_destructively_on_skew_inversions_and_unbounded_rows() {
        let row = |earliest: i64, latest: i64, seen_at: Option<i64>| ChainRow {
            range: (earliest, latest),
            seen_at,
        };

        // Clock skew: `seen_at < earliest` or `seen_at <= 0` must never invert the row.
        assert_eq!(
            tighten_chain(&[row(10_000, 10_060, Some(9_980))]),
            vec![(10_000, 10_060)]
        );
        assert_eq!(
            tighten_chain(&[row(10_000, 10_060, Some(0))]),
            vec![(10_000, 10_060)]
        );

        // Adjacent SLACK / clock-skew inversion: neither row inverts and both keep valid ranges.
        let skewed_pair = [row(10_000, 10_050, None), row(10_060, 10_120, None)];
        assert_eq!(
            tighten_chain(&skewed_pair),
            vec![(10_000, 10_050), (10_060, 10_120)]
        );

        // Local contradiction does not prevent valid neighbors below it from tightening.
        let with_local_skew = [
            row(2_000, 2_060, None),
            row(2_070, 2_130, None),
            row(100, 10_000, None),
            row(1_500, 1_560, None),
        ];
        assert_eq!(
            tighten_chain(&with_local_skew),
            vec![
                (2_000, 2_060),
                (2_070, 2_130),
                (1_500, 2_130),
                (1_500, 1_560),
            ]
        );

        // Unbounded `earliest <= 0`: negative lower bounds do not propagate upward,
        // while positive lower bounds below do propagate upward and `seen_at` caps `latest`.
        let unbounded_only = [
            row(-3_600, 5_000, Some(4_000)),
            row(-7_200, 6_000, None),
            row(-1_000, 3_000, None),
        ];
        assert_eq!(
            tighten_chain(&unbounded_only),
            vec![(-3_600, 4_000), (-7_200, 4_000), (-1_000, 3_000)]
        );
        let unbounded_above_bounded = [
            row(-3_600, 5_000, None),
            row(-7_200, 6_000, None),
            row(2_000, 2_060, None),
        ];
        assert_eq!(
            tighten_chain(&unbounded_above_bounded),
            vec![(2_000, 5_000), (2_000, 5_000), (2_000, 2_060)]
        );

        // Already-inverted input row is untouched and never poisons valid neighbors.
        let corrupted = [
            row(5_000, 6_000, None),
            row(4_500, 4_000, Some(4_200)),
            row(1_000, 3_000, None),
        ];
        assert_eq!(
            tighten_chain(&corrupted),
            vec![(5_000, 6_000), (4_500, 4_000), (1_000, 3_000)]
        );
    }
}
