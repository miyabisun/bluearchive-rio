//! Similar-defense lookup and attack formation inference based on striker attack range,
//! cover usage, opening-movement behavior codes, specials overlap, and attack/armor matchups.
//!
//! Pure functions over `Student` metadata and aggregated battle records from own battles,
//! manual registrations, and imported spreadsheets (`DefensePoolEntry`).

use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    fmt,
};

use crate::{Armor, Attack, Role, Student, opponent::Front, sheet::SheetBiasPolicy, store::Tried};

/// Minimum similarity score (0..=99) required for a defense to act as an inference source.
pub const MIN_SIMILARITY: u8 = 55;

/// Maximum number of inferred attack candidates kept before UI filtering (`view::offered_inferred`).
pub const MAX_INFERRED: usize = 15;

/// Special opening-movement behavior codes matching the public spreadsheet's `読んで` convention.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpecialBehavior {
    /// 10011 (Shun) / 10144 (Shun Swimsuit StyleId=1): opening cost recovery & sniping stance.
    Shun,
    /// 10086 (Hina Dress): unique opening stance.
    DressHina,
    /// 10013 (Tsurugi): high movement speed disrupting opening formation.
    Tsurugi,
    /// 13000 (Akane): fast opening advance.
    Akane,
    /// 13014 (Renge Swimsuit) / 10146 (Makoto Swimsuit): opening NS stop + cover at range 750.
    SnareCover,
}

impl SpecialBehavior {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shun => "S",
            Self::DressHina => "H",
            Self::Tsurugi => "K",
            Self::Akane => "A",
            Self::SnareCover => "7sc",
        }
    }

    /// Underlying range band (`range / 100`) of this special behavior.
    pub fn range_band(self) -> u32 {
        match self {
            Self::Shun | Self::DressHina | Self::SnareCover => 7,
            Self::Tsurugi => 4,
            Self::Akane => 5,
        }
    }

    /// Whether this special behavior takes cover.
    pub fn uses_cover(self) -> bool {
        match self {
            Self::Shun | Self::Akane | Self::SnareCover => true,
            Self::DressHina | Self::Tsurugi => false,
        }
    }
}

/// Striker behavior code: range band (`range / 100`) + cover flag, or a special opening code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BehaviorCode {
    Special(SpecialBehavior),
    Standard { band: u32, cover: bool },
}

impl BehaviorCode {
    /// Derives the behavior code of a striker from its ID, attack range, and cover flag.
    pub fn of(student: &Student) -> Self {
        match student.id {
            10011 | 10144 => Self::Special(SpecialBehavior::Shun),
            10086 => Self::Special(SpecialBehavior::DressHina),
            10013 => Self::Special(SpecialBehavior::Tsurugi),
            13000 => Self::Special(SpecialBehavior::Akane),
            13014 | 10146 => Self::Special(SpecialBehavior::SnareCover),
            _ => Self::Standard {
                band: student.range / 100,
                cover: student.cover,
            },
        }
    }

    pub fn range_band(self) -> u32 {
        match self {
            Self::Special(special) => special.range_band(),
            Self::Standard { band, .. } => band,
        }
    }

    pub fn uses_cover(self) -> bool {
        match self {
            Self::Special(special) => special.uses_cover(),
            Self::Standard { cover, .. } => cover,
        }
    }

    /// Whether this behavior strongly disrupts normal opening formation movement.
    pub fn is_disruptive_special(self) -> bool {
        matches!(
            self,
            Self::Special(
                SpecialBehavior::Shun
                    | SpecialBehavior::DressHina
                    | SpecialBehavior::Tsurugi
                    | SpecialBehavior::Akane
            )
        )
    }

    /// Compact string representation (e.g. `"3c"`, `"6"`, `"7sc"`, `"S"`).
    pub fn code(self) -> String {
        self.to_string()
    }
}

impl fmt::Display for BehaviorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Special(special) => f.write_str(special.as_str()),
            Self::Standard { band, cover } => {
                write!(f, "{band}{}", if cover { "c" } else { "" })
            }
        }
    }
}

/// Opening movement & positioning signature for strikers D1..D4 (e.g. `3c / 6 / 6c / 7c`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FormationSignature {
    pub codes: [BehaviorCode; 4],
}

impl FormationSignature {
    /// Formats the signature as `"D1 / D2 / D3 / D4"`.
    pub fn format(&self) -> String {
        self.to_string()
    }
}

impl fmt::Display for FormationSignature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} / {} / {} / {}",
            self.codes[0], self.codes[1], self.codes[2], self.codes[3]
        )
    }
}

/// Fast ID lookup table over a slice of `Student` records.
pub struct StudentIndex<'a> {
    by_id: HashMap<i64, &'a Student>,
}

impl<'a> StudentIndex<'a> {
    pub fn from_students(students: &'a [Student]) -> Self {
        let by_id = students.iter().map(|s| (s.id, s)).collect();
        Self { by_id }
    }

    pub fn get(&self, id: i64) -> Option<&'a Student> {
        self.by_id.get(&id).copied()
    }

    /// Computes the D1..D4 formation signature if all four striker IDs are known.
    pub fn signature(&self, strikers: [i64; 4]) -> Option<FormationSignature> {
        Some(FormationSignature {
            codes: [
                BehaviorCode::of(self.get(strikers[0])?),
                BehaviorCode::of(self.get(strikers[1])?),
                BehaviorCode::of(self.get(strikers[2])?),
                BehaviorCode::of(self.get(strikers[3])?),
            ],
        })
    }
}

impl StudentIndex<'static> {
    /// Builds an index from the compiled-in SchaleDB snapshot.
    pub fn snapshot() -> Self {
        Self::from_students(crate::cached_students())
    }
}

/// Returns the behavior code of `student` (convenience wrapper over `BehaviorCode::of`).
pub fn behavior_code(student: &Student) -> BehaviorCode {
    BehaviorCode::of(student)
}

/// Damage multiplier in percent (50 = 0.5x resist, 100 = 1.0x normal, 150 = 1.5x effective,
/// 200 = 2.0x weak) for Blue Archive attack and armor types.
pub fn type_multiplier(attack: Attack, armor: Armor) -> u32 {
    match (attack, armor) {
        (Attack::Explosion, Armor::LightArmor)
        | (Attack::Pierce, Armor::HeavyArmor)
        | (Attack::Mystic, Armor::Unarmed)
        | (Attack::Sonic, Armor::ElasticArmor) => 200,
        (Attack::Sonic, Armor::Unarmed) => 150,
        (Attack::Explosion, Armor::Unarmed | Armor::ElasticArmor)
        | (Attack::Pierce, Armor::LightArmor)
        | (Attack::Mystic, Armor::HeavyArmor | Armor::CompositeArmor)
        | (Attack::Sonic, Armor::HeavyArmor | Armor::CompositeArmor) => 50,
        _ => 100,
    }
}

/// Aggregated winning attacks recorded against a single normalized 6-student defense across
/// own battles, manual registrations, and imported spreadsheet records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefensePoolEntry {
    /// D1..D4 strikers, followed by SP1..SP2 sorted ascending by ID.
    pub defense: [i64; 6],
    /// Attacks with at least one recorded win (or manual registration) against `defense`.
    pub attacks: Vec<Tried>,
}

/// How closely a source defense matched the target defense's striker signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureMatch {
    /// All four striker slots share identical behavior codes (`D1..D4`).
    Exact,
    /// Partial striker behavior-code match (`matched` in `0..=3`).
    Partial { matched: u8 },
    /// Only the opponent's visible front (D1 + specials) was available.
    FrontOnly { d1_same_code: bool },
}

/// Overall armor-type matchup assessment of an inferred attack against the target defense.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArmorFit {
    /// Attackers exploit target armor weaknesses well.
    Favorable,
    /// Balanced / neutral armor matchup.
    Neutral,
    /// Attackers hit resisted armor types on the target defense.
    Unfavorable,
}

/// Structured evidence explaining why an attack was inferred from a similar defense.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InferenceBasis {
    /// The similar 6-student defense the attack succeeded against (D1..D4, SP1, SP2).
    pub source_defense: [i64; 6],
    /// Formatted D1..D4 formation signature of `source_defense` (e.g. `"3c / 6 / 6c / 7c"`).
    pub signature: String,
    /// Similarity score (`0..=99`) between target and `source_defense`.
    pub similarity: u8,
    /// How the striker formation signatures matched.
    pub signature_match: SignatureMatch,
    /// Exact striker student matches in the same slot (`0..=4`).
    pub same_strikers: u8,
    /// Exact special student matches (`0..=2`).
    pub same_specials: u8,
    /// Armor matchup assessment against the target defense.
    pub armor_fit: ArmorFit,
    /// Short Japanese summary tokens explaining match, diff, and matchup fit.
    pub reasons: Vec<String>,
}

/// An attack formation inferred from winning records against a similar defense.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InferredAttack {
    /// Performance of this attack against `basis.source_defense`.
    pub tried: Tried,
    /// Combined inference score (`0..=99`), highest first.
    pub score: u8,
    /// Structured evidence for this recommendation.
    pub basis: InferenceBasis,
}

/// Similarity breakdown for one candidate defense against the target.
#[derive(Debug, Clone)]
struct DefenseMatch {
    similarity: u8,
    signature: FormationSignature,
    signature_match: SignatureMatch,
    same_strikers: u8,
    same_specials: u8,
    same_armor_on_swaps: bool,
    same_role_on_swaps: bool,
    sp_role_similar: bool,
    d1_same_id: bool,
}

/// Similarity of a single striker slot (`0..=100`).
pub fn striker_slot_similarity(target: &Student, candidate: &Student) -> i32 {
    if target.id == candidate.id {
        return 100;
    }
    let t_code = BehaviorCode::of(target);
    let c_code = BehaviorCode::of(candidate);

    let behavior_score = if t_code == c_code {
        if matches!(t_code, BehaviorCode::Special(_)) {
            65
        } else {
            60
        }
    } else if matches!(
        (t_code, c_code),
        (
            BehaviorCode::Special(SpecialBehavior::SnareCover),
            BehaviorCode::Standard {
                band: 7,
                cover: true
            }
        ) | (
            BehaviorCode::Standard {
                band: 7,
                cover: true
            },
            BehaviorCode::Special(SpecialBehavior::SnareCover)
        )
    ) {
        // Range 750 with cover; differs only by the opening NS stop.
        44
    } else if t_code.is_disruptive_special() || c_code.is_disruptive_special() {
        // Opening-disrupting specials (S/H/K/A) alter positioning substantially when unmatched.
        let band_diff = t_code.range_band().abs_diff(c_code.range_band());
        let cover_same = t_code.uses_cover() == c_code.uses_cover();
        match (band_diff, cover_same) {
            (0, true) => 15,
            (0, false) | (1, true) => 10,
            _ => 5,
        }
    } else {
        let band_diff = t_code.range_band().abs_diff(c_code.range_band());
        let cover_same = t_code.uses_cover() == c_code.uses_cover();
        match (band_diff, cover_same) {
            (0, true) => 60,
            (0, false) => 38,
            (1, true) => 36,
            (1, false) => 20,
            (2, true) => 16,
            (2, false) => 8,
            _ => 0,
        }
    };

    let mut attr_score = 0;
    if target.role == candidate.role {
        attr_score += 16;
    }
    if target.armor == candidate.armor {
        attr_score += 13;
    }
    if target.attack == candidate.attack {
        attr_score += 6;
    }

    (behavior_score + attr_score).min(95)
}

/// Similarity of the two special slots (`0..=100`), plus `(exact_matches, has_role_similarity)`.
fn specials_similarity(
    target_sp: [i64; 2],
    cand_sp: [i64; 2],
    students: &StudentIndex<'_>,
) -> Option<(i32, u8, bool)> {
    let mut t = target_sp;
    let mut c = cand_sp;
    t.sort_unstable();
    c.sort_unstable();
    let ts = [students.get(t[0])?, students.get(t[1])?];
    let cs = [students.get(c[0])?, students.get(c[1])?];

    if t == c {
        return Some((100, 2, true));
    }

    let pair_attr = |a: &Student, b: &Student| -> (i32, bool) {
        let role_same = a.role == b.role;
        let score = if role_same { 18 } else { 0 } + if a.attack == b.attack { 10 } else { 0 };
        (score, role_same)
    };

    // Check 1-special overlap.
    for (ti, &tid) in t.iter().enumerate() {
        if let Some(ci) = c.iter().position(|&cid| cid == tid) {
            let (extra, role_same) = pair_attr(ts[1 - ti], cs[1 - ci]);
            return Some(((60 + extra).min(92), 1, role_same));
        }
    }

    // Zero exact matches: pick the best pairing by role and attack type.
    let (s00, r00) = pair_attr(ts[0], cs[0]);
    let (s11, r11) = pair_attr(ts[1], cs[1]);
    let (s01, r01) = pair_attr(ts[0], cs[1]);
    let (s10, r10) = pair_attr(ts[1], cs[0]);
    let direct = s00 + s11;
    let crossed = s01 + s10;
    let (best, role_similar) = if direct >= crossed {
        (direct, r00 || r11)
    } else {
        (crossed, r01 || r10)
    };
    Some(((best * 44 / 56).min(44), 0, role_similar))
}

/// Evaluates how similar `cand_defense` is to a full 6-student `target_defense`.
/// Returns `None` for exact defense matches, unknown student IDs, or dissimilar defenses.
fn match_full_defense(
    target_defense: [i64; 6],
    cand_defense: [i64; 6],
    students: &StudentIndex<'_>,
) -> Option<DefenseMatch> {
    let mut target = target_defense;
    let mut cand = cand_defense;
    target[4..].sort_unstable();
    cand[4..].sort_unstable();
    if target == cand {
        return None;
    }

    let t_strikers = [
        students.get(target[0])?,
        students.get(target[1])?,
        students.get(target[2])?,
        students.get(target[3])?,
    ];
    let c_strikers = [
        students.get(cand[0])?,
        students.get(cand[1])?,
        students.get(cand[2])?,
        students.get(cand[3])?,
    ];

    let t_sig = FormationSignature {
        codes: t_strikers.map(BehaviorCode::of),
    };
    let c_sig = FormationSignature {
        codes: c_strikers.map(BehaviorCode::of),
    };

    let mut slot_scores = [0i32; 4];
    let mut same_strikers = 0u8;
    let mut same_codes = 0u8;
    let mut disruptive_mismatches = 0i32;
    let mut swapped_slots = 0u8;
    let mut swapped_same_armor = 0u8;
    let mut swapped_same_role = 0u8;

    for i in 0..4 {
        slot_scores[i] = striker_slot_similarity(t_strikers[i], c_strikers[i]);
        if t_strikers[i].id == c_strikers[i].id {
            same_strikers += 1;
        } else {
            swapped_slots += 1;
            if t_strikers[i].armor == c_strikers[i].armor {
                swapped_same_armor += 1;
            }
            if t_strikers[i].role == c_strikers[i].role {
                swapped_same_role += 1;
            }
        }
        if t_sig.codes[i] == c_sig.codes[i] {
            same_codes += 1;
        } else if t_sig.codes[i].is_disruptive_special() || c_sig.codes[i].is_disruptive_special() {
            disruptive_mismatches += 1;
        }
    }

    // D1 anchors the opening line, so give it slightly higher weight (28 / 24 / 24 / 24).
    let base_strikers =
        (slot_scores[0] * 28 + slot_scores[1] * 24 + slot_scores[2] * 24 + slot_scores[3] * 24)
            / 100;
    let sig_bonus = match same_codes {
        4 => 18,
        3 => 8,
        _ => 0,
    };
    let id_bonus = match same_strikers {
        4 => 14,
        3 => 10,
        2 => 4,
        _ => 0,
    };
    let striker_score =
        (base_strikers + sig_bonus + id_bonus - disruptive_mismatches * 12).clamp(0, 100);

    let (sp_score, same_specials, sp_role_similar) =
        specials_similarity([target[4], target[5]], [cand[4], cand[5]], students)?;

    let similarity = ((striker_score * 75 + sp_score * 25) / 100).clamp(0, 99) as u8;
    if similarity < MIN_SIMILARITY {
        return None;
    }

    let signature_match = if same_codes == 4 {
        SignatureMatch::Exact
    } else {
        SignatureMatch::Partial {
            matched: same_codes,
        }
    };

    Some(DefenseMatch {
        similarity,
        signature: c_sig,
        signature_match,
        same_strikers,
        same_specials,
        same_armor_on_swaps: swapped_slots > 0 && swapped_same_armor == swapped_slots,
        same_role_on_swaps: swapped_slots > 0 && swapped_same_role == swapped_slots,
        sp_role_similar,
        d1_same_id: target[0] == cand[0],
    })
}

/// Evaluates how similar `cand_defense` is to an opponent's visible `Front` (D1 + specials)
/// when no exact-front defense exists.
fn match_front_defense(
    front: Front,
    cand_defense: [i64; 6],
    students: &StudentIndex<'_>,
) -> Option<DefenseMatch> {
    let mut front_sp = front.specials;
    front_sp.sort_unstable();
    let mut cand = cand_defense;
    cand[4..].sort_unstable();
    if cand[0] == front.first && [cand[4], cand[5]] == front_sp {
        return None;
    }

    let target_d1 = students.get(front.first)?;
    let cand_d1 = students.get(cand[0])?;
    let c_sig = students.signature([cand[0], cand[1], cand[2], cand[3]])?;

    let d1_sim = striker_slot_similarity(target_d1, cand_d1);
    let (sp_sim, same_specials, sp_role_similar) =
        specials_similarity(front_sp, [cand[4], cand[5]], students)?;

    if d1_sim < 45 && sp_sim < 60 {
        return None;
    }

    let similarity = ((d1_sim * 55 + sp_sim * 45) / 100).clamp(0, 99) as u8;
    if similarity < MIN_SIMILARITY {
        return None;
    }

    let d1_same_id = target_d1.id == cand_d1.id;
    let d1_same_code = BehaviorCode::of(target_d1) == BehaviorCode::of(cand_d1);

    Some(DefenseMatch {
        similarity,
        signature: c_sig,
        signature_match: SignatureMatch::FrontOnly { d1_same_code },
        same_strikers: u8::from(d1_same_id),
        same_specials,
        same_armor_on_swaps: !d1_same_id && target_d1.armor == cand_d1.armor,
        same_role_on_swaps: !d1_same_id && target_d1.role == cand_d1.role,
        sp_role_similar,
        d1_same_id,
    })
}

/// Average damage multiplier (50..=200) of an attack team against a single defender's armor,
/// weighting offensive roles (`DamageDealer`, `Vehicle`) twice as heavily as support/tank roles.
fn attack_vs_armor_avg(attack: [i64; 6], armor: Armor, students: &StudentIndex<'_>) -> Option<i32> {
    let mut weighted_sum = 0i32;
    let mut total_weight = 0i32;
    for id in attack {
        let Some(student) = students.get(id) else {
            continue;
        };
        let weight = match student.role {
            Role::DamageDealer | Role::Vehicle => 2,
            Role::Tanker | Role::Supporter | Role::Healer => 1,
        };
        weighted_sum += type_multiplier(student.attack, armor) as i32 * weight;
        total_weight += weight;
    }
    (total_weight > 0).then(|| weighted_sum / total_weight)
}

/// Evaluates how well `attack` matches `target_defense` compared with `source_defense`.
/// Returns `(score_adjustment in -18..=+18, ArmorFit)`.
fn armor_matchup_full(
    attack: [i64; 6],
    target_defense: [i64; 6],
    source_defense: [i64; 6],
    students: &StudentIndex<'_>,
) -> (i32, ArmorFit) {
    let mut target_sum = 0i32;
    let mut target_count = 0i32;
    let mut delta_sum = 0i32;
    let mut swap_count = 0i32;

    for slot in 0..4 {
        let Some(t_student) = students.get(target_defense[slot]) else {
            continue;
        };
        let Some(t_avg) = attack_vs_armor_avg(attack, t_student.armor, students) else {
            continue;
        };
        target_sum += t_avg;
        target_count += 1;

        if target_defense[slot] != source_defense[slot]
            && let Some(s_student) = students.get(source_defense[slot])
            && let Some(s_avg) = attack_vs_armor_avg(attack, s_student.armor, students)
        {
            delta_sum += t_avg - s_avg;
            swap_count += 1;
        }
    }

    if target_count == 0 {
        return (0, ArmorFit::Neutral);
    }

    let overall_avg = target_sum / target_count;
    let overall_adj = ((overall_avg - 100) * 14 / 100).clamp(-10, 12);
    let swap_adj = if swap_count > 0 {
        let avg_delta = delta_sum / swap_count;
        (avg_delta * 10 / 100).clamp(-10, 8)
    } else {
        0
    };
    let adj = (overall_adj + swap_adj).clamp(-18, 18);

    let fit = if adj >= 4 || overall_avg >= 122 {
        ArmorFit::Favorable
    } else if adj <= -4 || overall_avg <= 82 {
        ArmorFit::Unfavorable
    } else {
        ArmorFit::Neutral
    };
    (adj, fit)
}

/// Evaluates how well `attack` matches an opponent's visible D1 defender.
fn armor_matchup_front(
    attack: [i64; 6],
    target_d1: i64,
    source_d1: i64,
    students: &StudentIndex<'_>,
) -> (i32, ArmorFit) {
    let Some(t_student) = students.get(target_d1) else {
        return (0, ArmorFit::Neutral);
    };
    let Some(t_avg) = attack_vs_armor_avg(attack, t_student.armor, students) else {
        return (0, ArmorFit::Neutral);
    };
    let swap_delta = if target_d1 != source_d1
        && let Some(s_student) = students.get(source_d1)
        && let Some(s_avg) = attack_vs_armor_avg(attack, s_student.armor, students)
    {
        ((t_avg - s_avg) * 8 / 100).clamp(-8, 6)
    } else {
        0
    };
    let overall_adj = ((t_avg - 100) * 12 / 100).clamp(-10, 12);
    let adj = (overall_adj + swap_delta).clamp(-16, 16);
    let fit = if adj >= 4 || t_avg >= 125 {
        ArmorFit::Favorable
    } else if adj <= -4 || t_avg <= 80 {
        ArmorFit::Unfavorable
    } else {
        ArmorFit::Neutral
    };
    (adj, fit)
}

/// Weighted `(wins, battles)` in quarter-battle units, matching `store::ranked_with`:
/// own battles = 4, manual reported = 2, sheet stats = 2, sheet biased = 1 under `Weighted` or 0.
fn weighted_quarters(tried: &Tried, bias: SheetBiasPolicy) -> (u64, u64) {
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

/// Whether `tried` has any eligible winning evidence under `bias`.
fn has_winning_evidence(tried: &Tried, bias: SheetBiasPolicy) -> bool {
    if tried.wins > 0 || tried.registered {
        return true;
    }
    match &tried.sheet {
        Some(sheet) => match bias {
            SheetBiasPolicy::Exclude => sheet.stats_wins > 0,
            SheetBiasPolicy::ReferenceOnly | SheetBiasPolicy::Weighted => sheet.total_wins() > 0,
        },
        None => false,
    }
}

/// Confidence-adjusted win-rate score (`0..=100`) consistent with `store::ranked_with`.
fn win_rate_score(tried: &Tried, bias: SheetBiasPolicy) -> i32 {
    let (wins, battles) = weighted_quarters(tried, bias);
    if battles > 0 {
        // Prior of 0.5 battles (2 quarters: 1 win / 2 quarters = 50%) tempers 1-battle noise
        // while keeping high-volume high-win-rate attacks ahead.
        let shrunk = (wins * 100 + 100) / (battles + 2);
        return shrunk.min(100) as i32;
    }
    if tried.registered {
        65
    } else {
        // Reference-only biased spreadsheet record under `SheetBiasPolicy::ReferenceOnly`.
        45
    }
}

fn build_reasons(matched: &DefenseMatch, armor_fit: ArmorFit) -> Vec<String> {
    let mut reasons = Vec::new();
    match matched.signature_match {
        SignatureMatch::Exact => reasons.push("隊列一致".to_owned()),
        SignatureMatch::Partial { matched: count } => {
            if matched.same_strikers == 3 {
                reasons.push("ST 1枠違い".to_owned());
            } else {
                reasons.push(format!("隊列 {count}/4一致"));
            }
        }
        SignatureMatch::FrontOnly { d1_same_code } => {
            if matched.d1_same_id {
                reasons.push("D1 一致".to_owned());
            } else if d1_same_code {
                reasons.push("D1 挙動一致".to_owned());
            } else {
                reasons.push("D1 射程近接".to_owned());
            }
        }
    }

    match matched.same_specials {
        2 => reasons.push("SP 2一致".to_owned()),
        1 => reasons.push("SP 1一致".to_owned()),
        _ if matched.sp_role_similar => reasons.push("SP ロール類似".to_owned()),
        _ => {}
    }

    if matched.same_armor_on_swaps {
        reasons.push("同装甲".to_owned());
    } else if matched.same_role_on_swaps {
        reasons.push("同ロール".to_owned());
    }

    match armor_fit {
        ArmorFit::Favorable => reasons.push("相性有利".to_owned()),
        ArmorFit::Unfavorable => reasons.push("相性注意".to_owned()),
        ArmorFit::Neutral => {}
    }

    reasons
}

/// Candidate kept per distinct attack during deduplication across similar defenses.
struct BestCandidate {
    inferred: InferredAttack,
    supporting_defenses: u32,
}

fn compare_inferred(a: &InferredAttack, b: &InferredAttack, bias: SheetBiasPolicy) -> Ordering {
    let (aw, ab) = weighted_quarters(&a.tried, bias);
    let (bw, bb) = weighted_quarters(&b.tried, bias);
    b.score
        .cmp(&a.score)
        .then(b.basis.similarity.cmp(&a.basis.similarity))
        .then((bw * ab).cmp(&(aw * bb)))
        .then(bb.cmp(&ab))
        .then(b.tried.registered.cmp(&a.tried.registered))
        .then(a.tried.attack.cmp(&b.tried.attack))
}

fn collect_inferred<M, F>(
    exclude_attacks: &[[i64; 6]],
    pool: &[DefensePoolEntry],
    bias: SheetBiasPolicy,
    match_defense: M,
    matchup: F,
) -> Vec<InferredAttack>
where
    M: Fn([i64; 6]) -> Option<DefenseMatch>,
    F: Fn([i64; 6], [i64; 6]) -> (i32, ArmorFit),
{
    let excluded: HashSet<[i64; 6]> = exclude_attacks
        .iter()
        .map(|team| {
            let mut normalized = *team;
            normalized[4..].sort_unstable();
            normalized
        })
        .collect();

    let mut by_attack: HashMap<[i64; 6], BestCandidate> = HashMap::new();

    for entry in pool {
        let mut source_defense = entry.defense;
        source_defense[4..].sort_unstable();
        let Some(matched) = match_defense(source_defense) else {
            continue;
        };

        for tried in &entry.attacks {
            if !has_winning_evidence(tried, bias) {
                continue;
            }
            let mut normalized_attack = tried.attack;
            normalized_attack[4..].sort_unstable();
            if excluded.contains(&normalized_attack) {
                continue;
            }

            let win_score = win_rate_score(tried, bias);
            let (armor_adj, armor_fit) = matchup(normalized_attack, source_defense);
            let combined = ((i32::from(matched.similarity) * 55 + win_score * 45) / 100 + armor_adj)
                .clamp(0, 99) as u8;

            let mut sanitized_tried = tried.clone();
            sanitized_tried.attack = normalized_attack;
            if bias == SheetBiasPolicy::Exclude
                && let Some(sheet) = &mut sanitized_tried.sheet
            {
                sheet.biased_battles = 0;
                sheet.biased_wins = 0;
                if sheet.stats_battles == 0 {
                    sanitized_tried.sheet = None;
                }
            }

            let candidate = InferredAttack {
                tried: sanitized_tried,
                score: combined,
                basis: InferenceBasis {
                    source_defense,
                    signature: matched.signature.format(),
                    similarity: matched.similarity,
                    signature_match: matched.signature_match,
                    same_strikers: matched.same_strikers,
                    same_specials: matched.same_specials,
                    armor_fit,
                    reasons: build_reasons(&matched, armor_fit),
                },
            };

            match by_attack.get_mut(&normalized_attack) {
                Some(existing) => {
                    existing.supporting_defenses = existing.supporting_defenses.saturating_add(1);
                    if compare_inferred(&candidate, &existing.inferred, bias) == Ordering::Less {
                        existing.inferred = candidate;
                    }
                }
                None => {
                    by_attack.insert(
                        normalized_attack,
                        BestCandidate {
                            inferred: candidate,
                            supporting_defenses: 1,
                        },
                    );
                }
            }
        }
    }

    let mut results: Vec<InferredAttack> = by_attack
        .into_values()
        .map(|mut best| {
            // Multiple similar defenses supporting the same attack increase confidence slightly.
            let extra = ((best.supporting_defenses.saturating_sub(1)) * 2).min(6) as u8;
            best.inferred.score = best.inferred.score.saturating_add(extra).min(99);
            best.inferred
        })
        .collect();
    results.sort_by(|a, b| compare_inferred(a, b, bias));
    results.truncate(MAX_INFERRED);
    results
}

/// Infers attack candidates for a full 6-student `target_defense` from similar defenses in `pool`,
/// excluding attacks already present in `exclude_attacks`.
pub fn infer_for_defense(
    target_defense: [i64; 6],
    exclude_attacks: &[[i64; 6]],
    pool: &[DefensePoolEntry],
    bias: SheetBiasPolicy,
    students: &StudentIndex<'_>,
) -> Vec<InferredAttack> {
    collect_inferred(
        exclude_attacks,
        pool,
        bias,
        |cand| match_full_defense(target_defense, cand, students),
        |attack, source| armor_matchup_full(attack, target_defense, source, students),
    )
}

/// Infers attack candidates when no exact-front defense exists, using the visible `Front`
/// (D1 + specials) against similar defenses in `pool`.
pub fn infer_for_front(
    front: Front,
    pool: &[DefensePoolEntry],
    bias: SheetBiasPolicy,
    students: &StudentIndex<'_>,
) -> Vec<InferredAttack> {
    collect_inferred(
        &[],
        pool,
        bias,
        |cand| match_front_defense(front, cand, students),
        |attack, source| armor_matchup_front(attack, front.first, source[0], students),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{source::Reported, store::SheetRecord};

    fn tried(attack: [i64; 6], wins: u32, battles: u32) -> Tried {
        Tried {
            attack,
            wins,
            battles,
            registered: false,
            reported: None,
            sheet: None,
        }
    }

    #[test]
    fn behavior_codes_match_spreadsheet_convention() {
        let index = StudentIndex::snapshot();
        // Special opening-movement codes from the `読んで` specification.
        assert_eq!(behavior_code(index.get(10011).unwrap()).code(), "S"); // シュン
        assert_eq!(behavior_code(index.get(10144).unwrap()).code(), "S"); // 水シュエリン
        assert_eq!(behavior_code(index.get(10086).unwrap()).code(), "H"); // ヒナ（ドレス）
        assert_eq!(behavior_code(index.get(10013).unwrap()).code(), "K"); // ツルギ
        assert_eq!(behavior_code(index.get(13000).unwrap()).code(), "A"); // アカネ
        assert_eq!(behavior_code(index.get(13014).unwrap()).code(), "7sc"); // レンゲ（水着）
        assert_eq!(behavior_code(index.get(10146).unwrap()).code(), "7sc"); // マコト（水着）

        // Standard strikers: range / 100 + optional "c".
        assert_eq!(behavior_code(index.get(13010).unwrap()).code(), "3c"); // ユウカ (350, cover)
        assert_eq!(behavior_code(index.get(10005).unwrap()).code(), "3"); // ホシノ (350, no cover)
        assert_eq!(behavior_code(index.get(10006).unwrap()).code(), "6c"); // イオリ (650, cover)
        assert_eq!(behavior_code(index.get(10002).unwrap()).code(), "7c"); // ハルナ (750, cover)
    }

    #[test]
    fn formation_signature_formats_strikers_with_slashes() {
        let index = StudentIndex::snapshot();
        // Find a 650 non-cover striker to produce exact `3c / 6 / 6c / 7c`.
        let range6_nocover = crate::cached_students()
            .iter()
            .find(|s| {
                s.squad == crate::Squad::Main
                    && s.range / 100 == 6
                    && !s.cover
                    && !matches!(s.id, 10011 | 10144 | 10086 | 10013 | 13000 | 13014 | 10146)
            })
            .expect("snapshot has a range-600 non-cover striker");
        let sig = index
            .signature([13010, range6_nocover.id, 10006, 10002])
            .expect("all 4 strikers exist");
        assert_eq!(sig.format(), "3c / 6 / 6c / 7c");
    }

    #[test]
    fn armor_type_multipliers_cover_all_five_armor_types() {
        use {Armor::*, Attack::*};
        assert_eq!(type_multiplier(Explosion, LightArmor), 200);
        assert_eq!(type_multiplier(Explosion, HeavyArmor), 100);
        assert_eq!(type_multiplier(Explosion, Unarmed), 50);
        assert_eq!(type_multiplier(Explosion, ElasticArmor), 50);
        assert_eq!(type_multiplier(Explosion, CompositeArmor), 100);

        assert_eq!(type_multiplier(Pierce, HeavyArmor), 200);
        assert_eq!(type_multiplier(Pierce, LightArmor), 50);
        assert_eq!(type_multiplier(Pierce, CompositeArmor), 100);

        assert_eq!(type_multiplier(Mystic, Unarmed), 200);
        assert_eq!(type_multiplier(Mystic, HeavyArmor), 50);
        assert_eq!(type_multiplier(Mystic, CompositeArmor), 50);

        assert_eq!(type_multiplier(Sonic, ElasticArmor), 200);
        assert_eq!(type_multiplier(Sonic, Unarmed), 150);
        assert_eq!(type_multiplier(Sonic, HeavyArmor), 50);
        assert_eq!(type_multiplier(Sonic, CompositeArmor), 50);
    }

    #[test]
    fn exact_signature_match_outranks_partial_and_disruptive_special_mismatch() {
        let index = StudentIndex::snapshot();
        // Target: ユウカ(3c, Tanker, Heavy), マリナ(3, Tanker, Light), イオリ(6c, DD, Heavy), ハルナ(7c, DD, Heavy)
        // Specials: イロハ(20016), 水シロコ(20027)
        let target = [13010, 10037, 10006, 10002, 20016, 20027];

        // Exact signature swap: replace ハルナ(7c, DD, Heavy) with アル(7c, DD, Light) -> same signature!
        let exact_sig_defense = [13010, 10037, 10006, 10000, 20016, 20027];
        // Disruptive special mismatch: replace ハルナ(7c) with シュン(S)
        let shun_defense = [13010, 10037, 10006, 10011, 20016, 20027];
        // Completely unrelated defense: ツルギ(K), ヒナドレス(H), アカネ(A), シュン(S), アコ(20008), ヒマリ(20019)
        let unrelated_defense = [10013, 10086, 13000, 10011, 20008, 20019];

        let m_exact = match_full_defense(target, exact_sig_defense, &index).expect("matches");
        let m_shun = match_full_defense(target, shun_defense, &index).expect("matches");
        assert!(
            m_exact.similarity > m_shun.similarity,
            "exact signature ({}) should outrank disruptive special mismatch ({})",
            m_exact.similarity,
            m_shun.similarity
        );
        assert_eq!(m_exact.signature_match, SignatureMatch::Exact);
        assert!(
            match_full_defense(target, unrelated_defense, &index).is_none(),
            "unrelated defense must be filtered out"
        );
        assert!(
            match_full_defense(target, target, &index).is_none(),
            "exact same defense is excluded from similar lookup"
        );
    }

    #[test]
    fn infer_for_defense_respects_armor_fit_excludes_exact_attacks_and_combines_three_sources() {
        let index = StudentIndex::snapshot();
        // Target defense: heavy-armor front (ユウカ 13010, ホシノ 10005, イオリ 10006, ハルナ 10002 | イロハ 20016, 水シロコ 20027)
        let target = [13010, 10005, 10006, 10002, 20016, 20027];
        // Similar defense 1 (same signature, 1 striker swapped: ハルナ 10002 -> ネルバニー? no, アル 10000 is 7c)
        let similar1 = [13010, 10005, 10006, 10000, 20016, 20027];
        // Similar defense 2 (1 special swapped: 水シロコ 20027 -> ヒビキ 20001)
        let similar2 = [13010, 10005, 10006, 10002, 20001, 20016];

        // Pierce-heavy attack (2.0x vs HeavyArmor target) from own battles
        let pierce_attack = [10005, 10006, 10007, 10008, 20016, 20027];
        // Mystic-heavy attack (0.5x vs HeavyArmor target) from manual registration
        let mystic_attack = [10005, 10002, 10014, 10015, 20016, 20027];
        // Exact attack already known against `target` -> must be excluded from inferred list
        let already_exact = [10005, 10037, 10059, 10006, 20016, 20008];
        // Sheet-only biased attack
        let sheet_biased_attack = [10005, 10006, 10013, 10016, 20016, 20027];

        let pool = vec![
            DefensePoolEntry {
                defense: similar1,
                attacks: vec![
                    tried(pierce_attack, 3, 3),
                    Tried {
                        attack: mystic_attack,
                        wins: 0,
                        battles: 0,
                        registered: true,
                        reported: Reported::new(3, 3),
                        sheet: None,
                    },
                    tried(already_exact, 5, 5),
                ],
            },
            DefensePoolEntry {
                defense: similar2,
                attacks: vec![Tried {
                    attack: sheet_biased_attack,
                    wins: 0,
                    battles: 0,
                    registered: false,
                    reported: None,
                    sheet: Some(SheetRecord {
                        stats_battles: 0,
                        stats_wins: 0,
                        biased_battles: 4,
                        biased_wins: 4,
                        video_urls: vec!["https://youtu.be/demo".to_owned()],
                    }),
                }],
            },
        ];

        // Under ReferenceOnly: biased sheet attack appears but ranks below own/registered; exact attack excluded.
        let inferred_ref = infer_for_defense(
            target,
            &[already_exact],
            &pool,
            SheetBiasPolicy::ReferenceOnly,
            &index,
        );
        let attacks: Vec<[i64; 6]> = inferred_ref.iter().map(|i| i.tried.attack).collect();
        assert!(
            !attacks.contains(&already_exact),
            "exact attack must not duplicate"
        );
        assert_eq!(
            attacks[0], pierce_attack,
            "pierce attack with favorable armor fit vs heavy defense ranks first"
        );
        assert_eq!(inferred_ref[0].basis.armor_fit, ArmorFit::Favorable);
        assert_eq!(inferred_ref[0].basis.source_defense, similar1);
        assert_eq!(inferred_ref[0].basis.signature, "3c / 3 / 6c / 7c");
        assert!(
            inferred_ref[0]
                .basis
                .reasons
                .contains(&"隊列一致".to_owned())
        );
        assert!(
            inferred_ref[0]
                .basis
                .reasons
                .contains(&"相性有利".to_owned())
        );
        assert!(attacks.contains(&sheet_biased_attack));

        // Under Exclude: biased-only sheet attack is omitted completely.
        let inferred_exc = infer_for_defense(
            target,
            &[already_exact],
            &pool,
            SheetBiasPolicy::Exclude,
            &index,
        );
        assert!(
            !inferred_exc
                .iter()
                .any(|i| i.tried.attack == sheet_biased_attack),
            "biased-only sheet rows are excluded under SheetBiasPolicy::Exclude"
        );

        // Under Weighted: biased sheet attack scores higher than under ReferenceOnly.
        let inferred_weighted = infer_for_defense(
            target,
            &[already_exact],
            &pool,
            SheetBiasPolicy::Weighted,
            &index,
        );
        let score_ref = inferred_ref
            .iter()
            .find(|i| i.tried.attack == sheet_biased_attack)
            .unwrap()
            .score;
        let score_weighted = inferred_weighted
            .iter()
            .find(|i| i.tried.attack == sheet_biased_attack)
            .unwrap()
            .score;
        assert!(
            score_weighted > score_ref,
            "weighted policy ({score_weighted}) should score biased wins higher than reference-only ({score_ref})"
        );
    }

    #[test]
    fn infer_for_front_suggests_attacks_when_no_exact_front_exists() {
        let index = StudentIndex::snapshot();
        // Unseen opponent front: D1 ユウカ (3c, Tanker, Heavy), SP イロハ (20016) + 水シロコ (20027)
        let front = Front {
            first: 13010,
            specials: [20016, 20027],
        };
        // Pool has same D1 + 1 special matching (イロハ + ヒビキ), plus an unrelated D1 + 0 specials.
        let close_defense = [13010, 10005, 10006, 10002, 20001, 20016];
        let unrelated_defense = [10011, 10086, 10013, 13000, 20008, 20019];
        let good_attack = [10005, 10006, 10007, 10008, 20016, 20027];
        let unrelated_attack = [10000, 10001, 10002, 10003, 20008, 20019];

        let pool = vec![
            DefensePoolEntry {
                defense: close_defense,
                attacks: vec![tried(good_attack, 4, 5)],
            },
            DefensePoolEntry {
                defense: unrelated_defense,
                attacks: vec![tried(unrelated_attack, 10, 10)],
            },
        ];

        let inferred = infer_for_front(front, &pool, SheetBiasPolicy::default(), &index);
        assert_eq!(inferred.len(), 1);
        assert_eq!(inferred[0].tried.attack, good_attack);
        assert_eq!(inferred[0].basis.source_defense, close_defense);
        assert_eq!(inferred[0].basis.signature, "3c / 3 / 6c / 7c");
        assert!(inferred[0].basis.reasons.contains(&"D1 一致".to_owned()));
        assert!(inferred[0].basis.reasons.contains(&"SP 1一致".to_owned()));
    }
}
