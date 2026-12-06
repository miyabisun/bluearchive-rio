//! Public tactical-challenge spreadsheet import: normalizes Google Sheets URLs to CSV export
//! endpoints, parses RFC 4180 CSV, resolves student nicknames to SchaleDB IDs (following the
//! `taikoi2t` naming conventions without bundling its unlicensed CSV), and validates 6v6 rows.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fmt::Write as _,
    io::Read as _,
    path::Path,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Squad, Student, source};

/// Default public tactical-challenge video summary spreadsheet URL.
pub const DEFAULT_URL: &str = "https://docs.google.com/spreadsheets/d/1viqIQlDYsPHUw8ctQbTg23YceWQh_SgTEobl0gG406g/edit?gid=815227856#gid=815227856";

/// Maximum CSV download size accepted (16 MiB).
const MAX_CSV_BYTES: u64 = 16 * 1024 * 1024;

/// Minimum seconds between automatic startup syncs for the same URL (6 hours).
pub const AUTO_SYNC_INTERVAL_SECS: i64 = 6 * 3600;

/// HTTP timeout for fetching the spreadsheet CSV.
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);

/// How spreadsheet rows flagged `統計 = FALSE` (win-only submission bias) are handled in
/// counsel and win-rate estimation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SheetBiasPolicy {
    /// Exclude `統計 = FALSE` rows from win-rate statistics, but still show them as
    /// reference-only candidates with an explicit bias label.
    #[default]
    ReferenceOnly,
    /// Include `統計 = FALSE` rows in win-rate estimation at reduced weight (1/4 vs user's 1,
    /// compared to 1/2 for `統計 = TRUE`), while keeping the bias label visible.
    Weighted,
    /// Hide `統計 = FALSE` rows completely from defense and attack candidates.
    Exclude,
}

impl SheetBiasPolicy {
    /// Settings choices in display order.
    pub const ALL: [(Self, &'static str); 3] = [
        (Self::ReferenceOnly, "集計から除外（参考表示のみ）"),
        (Self::Weighted, "重みを下げて集計に含める"),
        (Self::Exclude, "表示しない"),
    ];

    /// Compact representation for lock-free sharing across threads (`AtomicU8`).
    pub fn to_u8(self) -> u8 {
        match self {
            Self::ReferenceOnly => 0,
            Self::Weighted => 1,
            Self::Exclude => 2,
        }
    }

    pub fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Weighted,
            2 => Self::Exclude,
            _ => Self::ReferenceOnly,
        }
    }
}

/// Normalizes a public Google Sheets URL (or direct CSV `http`/`https` URL) into the URL to
/// download CSV from. Rejects non-web schemes and malformed URLs.
pub fn export_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if !source::of_web(trimmed) {
        return Err(
            "URL は http:// または https:// で始まる有効なアドレスを指定してください。".to_owned(),
        );
    }
    let after_scheme = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or_default();
    let (host, rest) = match after_scheme.find(['/', '?', '#']) {
        Some(pos) => (&after_scheme[..pos], &after_scheme[pos..]),
        None => (after_scheme, ""),
    };
    if !host.eq_ignore_ascii_case("docs.google.com") {
        return Ok(trimmed.to_owned());
    }
    let (path_and_query, fragment) = match rest.split_once('#') {
        Some((pq, frag)) => (pq, Some(frag)),
        None => (rest, None),
    };
    let (path, query) = match path_and_query.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (path_and_query, None),
    };

    // Match `/spreadsheets/d/<ID>/...` or `/spreadsheets/u/<N>/d/<ID>/...`, excluding
    // `/spreadsheets/d/e/<PUBLISHED_ID>/...` published links (which are kept as-is).
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.first().copied() != Some("spreadsheets") {
        return Ok(trimmed.to_owned());
    }
    let d_pos = match segments.get(1..4) {
        Some(["d", ..]) => Some(1),
        Some(["u", user_idx, "d"]) if user_idx.bytes().all(|b| b.is_ascii_digit()) => Some(3),
        _ => None,
    };
    let Some(d_pos) = d_pos else {
        return Ok(trimmed.to_owned());
    };
    let Some(&sheet_id) = segments.get(d_pos + 1) else {
        return Err("Google スプレッドシートの ID が URL から取得できません。".to_owned());
    };
    if sheet_id == "e" {
        // Published web link (`/spreadsheets/d/e/<PUB_ID>/pub?...`): pass through unchanged.
        return Ok(trimmed.to_owned());
    }
    if sheet_id.is_empty()
        || !sheet_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("Google スプレッドシートの ID が不正です。".to_owned());
    }

    let gid = query
        .and_then(extract_gid)
        .or_else(|| fragment.and_then(extract_gid));
    let mut normalized =
        format!("https://docs.google.com/spreadsheets/d/{sheet_id}/export?format=csv");
    if let Some(gid) = gid {
        let _ = write!(normalized, "&gid={gid}");
    }
    Ok(normalized)
}

fn extract_gid(params: &str) -> Option<&str> {
    for part in params.split('&') {
        if let Some(value) = part.strip_prefix("gid=")
            && !value.is_empty()
            && value.bytes().all(|b| b.is_ascii_digit())
        {
            return Some(value);
        }
    }
    None
}

/// Downloads the CSV text from `url` after normalizing it via `export_url`.
pub fn fetch_csv(url: &str) -> Result<String, String> {
    let target = export_url(url)?;
    let agent = ureq::AgentBuilder::new().timeout(FETCH_TIMEOUT).build();
    let response = agent
        .get(&target)
        .set("User-Agent", "bluearchive-rio")
        .call()
        .map_err(|e| format!("スプレッドシートを取得できませんでした: {e}"))?;
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(MAX_CSV_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("スプレッドシートの読み込みに失敗しました: {e}"))?;
    if bytes.len() as u64 > MAX_CSV_BYTES {
        return Err("スプレッドシートのサイズが上限（16MB）を超えています。".to_owned());
    }
    String::from_utf8(bytes)
        .map_err(|_| "スプレッドシートが UTF-8 の CSV ではありません。".to_owned())
}

/// Parses RFC 4180 CSV text (supporting UTF-8 BOM, quoted fields with embedded commas,
/// newlines, and `""` escaped quotes).
pub fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut chars = text.chars().peekable();
    let mut in_quotes = false;
    let mut at_field_start = true;

    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            '"' if at_field_start => {
                in_quotes = true;
                at_field_start = false;
            }
            ',' => {
                row.push(std::mem::take(&mut field));
                at_field_start = true;
            }
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
                at_field_start = true;
            }
            '\n' => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
                at_field_start = true;
            }
            _ => {
                field.push(c);
                at_field_start = false;
            }
        }
    }
    if !field.is_empty() || !row.is_empty() || !at_field_start {
        row.push(field);
        rows.push(row);
    }
    rows
}

/// Resolves student formal names and `taikoi2t`-style nicknames into SchaleDB student IDs.
pub struct StudentResolver {
    /// Exact alias/name -> student ID.
    aliases: HashMap<String, i64>,
    /// Student ID -> squad (`Main` or `Support`) for team slot validation.
    squads: HashMap<i64, Squad>,
}

impl StudentResolver {
    /// Builds the default resolver directly from the SchaleDB snapshot (`students.json`)
    /// using the `taikoi2t` prefix rule plus exact exceptions for style variants.
    pub fn from_students(students: &[Student]) -> Self {
        let mut squads = HashMap::with_capacity(students.len());
        let mut by_formal: HashMap<&str, Vec<&Student>> = HashMap::new();
        for student in students {
            squads.insert(student.id, student.squad);
            by_formal
                .entry(student.name.as_str())
                .or_default()
                .push(student);
        }
        for list in by_formal.values_mut() {
            list.sort_by_key(|s| s.id);
        }

        // Track candidate auto-generated aliases; any collision across different IDs becomes
        // ambiguous (`None`) so we never guess.
        let mut candidates: HashMap<String, Option<i64>> = HashMap::new();
        let mut insert_auto = |key: String, id: i64| {
            candidates
                .entry(key)
                .and_modify(|slot| {
                    if *slot != Some(id) {
                        *slot = None;
                    }
                })
                .or_insert(Some(id));
        };

        for student in students {
            // Formal name (only unambiguous when a single student has it).
            if by_formal
                .get(student.name.as_str())
                .is_some_and(|list| list.len() == 1)
            {
                insert_auto(student.name.clone(), student.id);
                if let Some((base, costume)) = split_costume(&student.name)
                    && let Some(prefix) = costume.chars().next()
                {
                    insert_auto(format!("{prefix}{base}"), student.id);
                }
            }
        }

        let mut aliases: HashMap<String, i64> = candidates
            .into_iter()
            .filter_map(|(key, id)| id.map(|id| (key, id)))
            .collect();

        // Exact `taikoi2t` exceptions:
        // 1. シロコ＊テラー -> シロコ＊
        if let Some(list) = by_formal.get("シロコ＊テラー")
            && let [student] = list.as_slice()
        {
            aliases.insert("シロコ＊".to_owned(), student.id);
            aliases.insert("シロコ*".to_owned(), student.id);
        }

        // 2. ホシノ（臨戦）: StyleId 0 (lower ID, Tanker, 10098) = 防ホシノ,
        //                    StyleId 1 (higher ID, DamageDealer, 10099) = 攻ホシノ.
        if let Some(list) = by_formal.get("ホシノ（臨戦）") {
            if let Some(style0) = list.first() {
                aliases.insert("防ホシノ".to_owned(), style0.id);
            }
            if let Some(style1) = list.get(1) {
                aliases.insert("攻ホシノ".to_owned(), style1.id);
            }
        }

        // 3. シュン（水着）: StyleId 0 (lower ID, 10143) = 水シュン,
        //                    StyleId 1 (higher ID, 10144) = 水シュエリン.
        if let Some(list) = by_formal.get("シュン（水着）") {
            if let Some(style0) = list.first() {
                aliases.insert("水シュン".to_owned(), style0.id);
            }
            if let Some(style1) = list.get(1) {
                aliases.insert("水シュエリン".to_owned(), style1.id);
            }
        }

        Self { aliases, squads }
    }

    /// Loads additional or overriding `正式名,略称` entries from CSV text.
    /// The first column may be a formal name, an existing unambiguous alias, or a SchaleDB ID.
    pub fn apply_alias_csv(&mut self, csv_text: &str) {
        let rows = parse_csv(csv_text);
        for row in rows {
            if row.len() < 2 {
                continue;
            }
            let target = trim_cell(&row[0]);
            let alias = trim_cell(&row[1]);
            if target.is_empty()
                || alias.is_empty()
                || target.starts_with('#')
                || target == "正式名"
                || target.eq_ignore_ascii_case("name")
            {
                continue;
            }
            let resolved_id = target
                .parse::<i64>()
                .ok()
                .filter(|id| self.squads.contains_key(id))
                .or_else(|| self.resolve(target));
            if let Some(id) = resolved_id {
                self.aliases.insert(alias.to_owned(), id);
            }
        }
    }

    /// Loads additional or overriding `正式名,略称` entries from a local CSV file.
    pub fn apply_alias_file(&mut self, path: &Path) -> Result<(), String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("俗称辞書 CSV を読めませんでした ({}): {e}", path.display()))?;
        self.apply_alias_csv(&text);
        Ok(())
    }

    /// Resolves a student name or nickname to a SchaleDB student ID.
    pub fn resolve(&self, raw: &str) -> Option<i64> {
        let trimmed = trim_cell(raw);
        if trimmed.is_empty() {
            return None;
        }
        if let Some(&id) = self.aliases.get(trimmed) {
            return Some(id);
        }
        // Also accept ASCII parentheses for formal names (e.g. `シロコ(水着)`).
        if trimmed.contains('(') || trimmed.contains(')') {
            let normalized = trimmed.replace('(', "（").replace(')', "）");
            if let Some(&id) = self.aliases.get(&normalized) {
                return Some(id);
            }
        }
        None
    }

    /// Returns the squad of a known student ID.
    pub fn squad(&self, id: i64) -> Option<Squad> {
        self.squads.get(&id).copied()
    }
}

fn split_costume(name: &str) -> Option<(&str, &str)> {
    let (base, rest) = name.split_once('（')?;
    let costume = rest.strip_suffix('）')?;
    (!base.is_empty() && !costume.is_empty()).then_some((base, costume))
}

fn trim_cell(cell: &str) -> &str {
    cell.trim_matches(|c: char| c.is_whitespace() || c == '\u{3000}')
}

fn is_empty_slot(cell: &str) -> bool {
    matches!(cell, "" | "-" | "ー" | "―" | "－" | "?" | "？")
}

/// Column indices resolved from the spreadsheet header row.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SheetColumns {
    attack: [usize; 6],
    defense: [usize; 6],
    wins: Vec<usize>,
    video: Option<usize>,
    note: Option<usize>,
    version: Option<usize>,
    stats: Option<usize>,
}

fn find_contiguous(header: &[String], expected: &[&str; 6]) -> Option<[usize; 6]> {
    if header.len() < 6 {
        return None;
    }
    for start in 0..=header.len() - 6 {
        if (0..6).all(|offset| trim_cell(&header[start + offset]) == expected[offset]) {
            return Some([start, start + 1, start + 2, start + 3, start + 4, start + 5]);
        }
    }
    None
}

fn locate_header(rows: &[Vec<String>]) -> Option<(usize, SheetColumns)> {
    const ATTACK_HEADERS: [&str; 6] = ["A1", "A2", "A3", "A4", "A5", "A6"];
    const DEFENSE_HEADERS: [&str; 6] = ["D1", "D2", "D3", "D4", "D5", "D6"];

    for (row_idx, row) in rows.iter().enumerate() {
        let Some(attack) = find_contiguous(row, &ATTACK_HEADERS) else {
            continue;
        };
        let Some(defense) = find_contiguous(row, &DEFENSE_HEADERS) else {
            continue;
        };
        let wins: Vec<usize> = row
            .iter()
            .enumerate()
            .filter_map(|(idx, col)| (trim_cell(col) == "A勝利").then_some(idx))
            .collect();
        if wins.is_empty() {
            continue;
        }
        let find_col = |name: &str| row.iter().position(|col| trim_cell(col) == name);
        return Some((
            row_idx,
            SheetColumns {
                attack,
                defense,
                wins,
                video: find_col("動画"),
                note: find_col("備考"),
                version: find_col("推定バージョン"),
                stats: find_col("統計"),
            },
        ));
    }
    None
}

fn cell_at(row: &[String], idx: usize) -> &str {
    row.get(idx).map(|s| trim_cell(s)).unwrap_or("")
}

fn parse_win(row: &[String], cols: &[usize]) -> Option<bool> {
    // Prefer explicit TRUE/FALSE values across duplicate `A勝利` columns before checkmarks.
    for &col in cols {
        let val = cell_at(row, col);
        if val.eq_ignore_ascii_case("true") {
            return Some(true);
        }
        if val.eq_ignore_ascii_case("false") {
            return Some(false);
        }
    }
    for &col in cols {
        match cell_at(row, col) {
            "✅" | "○" | "〇" | "1" => return Some(true),
            "❌" | "×" | "0" => return Some(false),
            _ => {}
        }
    }
    None
}

fn parse_stats(row: &[String], col: Option<usize>) -> bool {
    let Some(col) = col else {
        return true;
    };
    let val = cell_at(row, col);
    val.eq_ignore_ascii_case("true") || matches!(val, "1" | "✅")
}

/// A validated battle parsed from a spreadsheet row, ready to insert into `sheet_battles`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SheetBattle {
    /// Attacker team: A1..A4 strikers, then A5..A6 specials sorted ascending by ID.
    pub attack: [i64; 6],
    /// Defender team: D1..D4 strikers, then D5..D6 specials sorted ascending by ID.
    pub defense: [i64; 6],
    pub attacker_won: bool,
    pub video_url: Option<String>,
    pub note: Option<String>,
    pub version: Option<String>,
    /// Whether the row is included in unbiased statistics (`統計 = TRUE`).
    pub stats: bool,
    /// Stable SHA-256 hex digest for deduplication.
    pub fingerprint: String,
}

/// Outcome of parsing a spreadsheet CSV.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseResult {
    /// Unique validated battles from the CSV (in sheet order).
    pub battles: Vec<SheetBattle>,
    /// Rows that duplicated an earlier row within the same CSV.
    pub duplicates: u32,
    /// Data rows skipped due to empty slots, unresolved aliases, wrong squads, duplicates
    /// within a team, or missing outcome.
    pub skipped: u32,
    /// Distinct unresolved student tokens encountered while parsing, sorted.
    pub unresolved: Vec<String>,
}

fn compute_fingerprint(
    attack: &[i64; 6],
    defense: &[i64; 6],
    attacker_won: bool,
    video_url: Option<&str>,
    note: Option<&str>,
    version: Option<&str>,
    stats: bool,
) -> String {
    let mut hasher = Sha256::new();
    for id in attack.iter().chain(defense.iter()) {
        hasher.update(id.to_le_bytes());
    }
    hasher.update([u8::from(attacker_won), u8::from(stats)]);
    for field in [video_url, note, version] {
        let text = field.unwrap_or("");
        hasher.update((text.len() as u64).to_le_bytes());
        hasher.update(text.as_bytes());
    }
    hasher
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        })
}

fn resolve_team(
    row: &[String],
    cols: [usize; 6],
    resolver: &StudentResolver,
    unresolved: &mut BTreeSet<String>,
) -> Option<[i64; 6]> {
    let mut team = [0i64; 6];
    let mut missing_or_bad = false;
    for (slot, &col) in cols.iter().enumerate() {
        let token = cell_at(row, col);
        if is_empty_slot(token) {
            missing_or_bad = true;
            continue;
        }
        match resolver.resolve(token) {
            Some(id) => {
                let want_squad = if slot < 4 {
                    Squad::Main
                } else {
                    Squad::Support
                };
                if resolver.squad(id) != Some(want_squad) {
                    missing_or_bad = true;
                } else {
                    team[slot] = id;
                }
            }
            None => {
                unresolved.insert(token.to_owned());
                missing_or_bad = true;
            }
        }
    }
    if missing_or_bad {
        return None;
    }
    // Reject duplicate students within the same team.
    for i in 0..6 {
        if team[i + 1..].contains(&team[i]) {
            return None;
        }
    }
    // Normalize specials to ascending ID order, matching `store::both`.
    team[4..].sort_unstable();
    Some(team)
}

/// Parses a spreadsheet CSV into validated, deduplicated `SheetBattle` rows plus a skip and
/// unresolved-alias report.
pub fn parse_sheet(csv_text: &str, resolver: &StudentResolver) -> Result<ParseResult, String> {
    let rows = parse_csv(csv_text);
    let Some((header_row, cols)) = locate_header(&rows) else {
        return Err(
            "スプレッドシートのヘッダ（A1〜A6・D1〜D6・A勝利）が見つかりません。".to_owned(),
        );
    };

    let mut battles = Vec::new();
    let mut seen_fingerprints = HashSet::new();
    let mut duplicates: u32 = 0;
    let mut skipped: u32 = 0;
    let mut unresolved: BTreeSet<String> = BTreeSet::new();

    for row in &rows[header_row + 1..] {
        // Ignore blank template rows where all 12 student cells are empty (Google Sheets
        // exports trailing rows with unchecked `FALSE` checkboxes).
        let any_student_cell = cols
            .attack
            .iter()
            .chain(cols.defense.iter())
            .any(|&col| !cell_at(row, col).is_empty());
        if !any_student_cell {
            continue;
        }

        let attacker_won = parse_win(row, &cols.wins);
        let attack = resolve_team(row, cols.attack, resolver, &mut unresolved);
        let defense = resolve_team(row, cols.defense, resolver, &mut unresolved);
        let (Some(attacker_won), Some(attack), Some(defense)) = (attacker_won, attack, defense)
        else {
            skipped = skipped.saturating_add(1);
            continue;
        };

        let video_url = cols
            .video
            .map(|c| cell_at(row, c))
            .filter(|url| source::of_web(url))
            .map(str::to_owned);
        let note = cols
            .note
            .map(|c| cell_at(row, c))
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let version = cols
            .version
            .map(|c| cell_at(row, c))
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let stats = parse_stats(row, cols.stats);

        let fingerprint = compute_fingerprint(
            &attack,
            &defense,
            attacker_won,
            video_url.as_deref(),
            note.as_deref(),
            version.as_deref(),
            stats,
        );
        if !seen_fingerprints.insert(fingerprint.clone()) {
            duplicates = duplicates.saturating_add(1);
            continue;
        }
        battles.push(SheetBattle {
            attack,
            defense,
            attacker_won,
            video_url,
            note,
            version,
            stats,
            fingerprint,
        });
    }

    Ok(ParseResult {
        battles,
        duplicates,
        skipped,
        unresolved: unresolved.into_iter().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolver() -> StudentResolver {
        StudentResolver::from_students(crate::cached_students())
    }

    #[test]
    fn google_sheets_urls_normalize_to_csv_export() {
        assert_eq!(
            export_url(DEFAULT_URL).unwrap(),
            "https://docs.google.com/spreadsheets/d/1viqIQlDYsPHUw8ctQbTg23YceWQh_SgTEobl0gG406g/export?format=csv&gid=815227856"
        );
        assert_eq!(
            export_url("https://docs.google.com/spreadsheets/d/abc_123-XYZ/edit#gid=42").unwrap(),
            "https://docs.google.com/spreadsheets/d/abc_123-XYZ/export?format=csv&gid=42"
        );
        assert_eq!(
            export_url("https://docs.google.com/spreadsheets/d/abc_123-XYZ/edit").unwrap(),
            "https://docs.google.com/spreadsheets/d/abc_123-XYZ/export?format=csv"
        );
        assert_eq!(
            export_url("https://docs.google.com/spreadsheets/u/0/d/abc_123-XYZ/edit?gid=7#gid=9")
                .unwrap(),
            "https://docs.google.com/spreadsheets/d/abc_123-XYZ/export?format=csv&gid=7"
        );
        // Published `/d/e/...` and direct CSV URLs pass through unchanged.
        let pub_url = "https://docs.google.com/spreadsheets/d/e/2PACX-1vTest/pub?output=csv";
        assert_eq!(export_url(pub_url).unwrap(), pub_url);
        let direct = "https://example.com/pvp/records.csv";
        assert_eq!(export_url(direct).unwrap(), direct);
        // Non-web schemes are rejected.
        assert!(export_url("file:///C:/sheet.csv").is_err());
        assert!(export_url("javascript:alert(1)").is_err());
        assert!(export_url("ftp://example.com/a.csv").is_err());
        assert!(export_url("   ").is_err());
    }

    #[test]
    fn rfc4180_csv_parser_handles_bom_quotes_commas_and_newlines() {
        let input =
            "\u{feff}col1,col2,col3\r\n\"a,b\",\"say \"\"hi\"\"\",\"line1\nline2\"\r\n1,2,3\r\n";
        let rows = parse_csv(input);
        assert_eq!(
            rows,
            vec![
                vec!["col1", "col2", "col3"],
                vec!["a,b", "say \"hi\"", "line1\nline2"],
                vec!["1", "2", "3"],
            ]
        );
        assert!(parse_csv("").is_empty());
        assert_eq!(parse_csv("a,,\n"), vec![vec!["a", "", ""]]);
    }

    #[test]
    fn resolver_covers_formal_names_costume_prefixes_and_exact_exceptions() {
        let r = resolver();
        // Formal names
        assert_eq!(r.resolve("ホシノ"), Some(10005));
        assert_eq!(r.resolve("ネル（バニーガール）"), Some(10026));
        assert_eq!(r.resolve("ネル(バニーガール)"), Some(10026));
        // Auto-generated costume prefix aliases
        assert_eq!(r.resolve("バネル"), Some(10026));
        assert_eq!(r.resolve("アジュリ"), Some(10114));
        assert_eq!(r.resolve("水シロコ"), Some(20027));
        assert_eq!(r.resolve("レヒフミ"), Some(10153));
        assert_eq!(r.resolve("ドミチル"), Some(20053));
        assert_eq!(r.resolve("臨アリス"), Some(10134));
        assert_eq!(r.resolve("マレイサ"), Some(20051));
        assert_eq!(r.resolve("体ユウカ"), Some(10053));
        // Exact exceptions
        assert_eq!(r.resolve("シロコ＊テラー"), Some(10100));
        assert_eq!(r.resolve("シロコ＊"), Some(10100));
        assert_eq!(r.resolve("防ホシノ"), Some(10098));
        assert_eq!(r.resolve("攻ホシノ"), Some(10099));
        assert_eq!(r.resolve("水シュン"), Some(10143));
        assert_eq!(r.resolve("水シュエリン"), Some(10144));
        // Ambiguous duplicate formal names do not guess
        assert_eq!(r.resolve("ホシノ（臨戦）"), None);
        assert_eq!(r.resolve("臨ホシノ"), None);
        assert_eq!(r.resolve("シュン（水着）"), None);
    }

    #[test]
    fn external_alias_csv_adds_and_overrides_entries() {
        let mut r = resolver();
        assert_eq!(r.resolve("クロコ"), None);
        let csv = "\u{feff}正式名,略称\n\
                   シロコ＊テラー,クロコ\n\
                   防ホシノ,タンクホシノ\n\
                   10099,アタッカーホシノ\n\
                   ホシノ（水着）,水おじ\n\
                   # comment,ignored\n\
                   イロハ,水シロコ\n";
        r.apply_alias_csv(csv);
        assert_eq!(r.resolve("クロコ"), Some(10100));
        assert_eq!(r.resolve("タンクホシノ"), Some(10098));
        assert_eq!(r.resolve("アタッカーホシノ"), Some(10099));
        assert_eq!(r.resolve("水おじ"), Some(10045));
        // Explicit override takes precedence over built-in auto alias
        assert_eq!(r.resolve("水シロコ"), Some(20016));
    }

    #[test]
    fn parse_sheet_resolves_real_header_normalizes_sp_skips_bad_rows_and_deduplicates() {
        let r = resolver();
        let header = "A1,A2,A3,A4,D1,D2,D3,D4,A勝利,A勝利,A1,A2,A3,A4,A5,A6,D1,D2,D3,D4,D5,D6,動画,備考,推定バージョン,(準備中),統計";
        // Row 1: valid win with stats=TRUE, specials in reverse ID order (20053 > 20027)
        let row1 = ",,,, ,,,,✅,TRUE,防ホシノ,シロコ＊,水シュン,バネル,ドミチル,水シロコ,攻ホシノ,水シュエリン,レヒフミ,アジュリ,マレイサ,ヒビキ,https://youtu.be/abc,メモ,v1,,TRUE";
        // Row 2: exact duplicate of row 1 -> counted as duplicate
        let row2 = row1;
        // Row 3: valid loss with stats=FALSE (win-only bias flag) and non-web video URL ignored
        let row3 = ",,,,,,,, ,FALSE,防ホシノ,シロコ＊,水シュン,バネル,水シロコ,ドミチル,攻ホシノ,水シュエリン,レヒフミ,アジュリ,ヒビキ,マレイサ,javascript:alert(1),\"備考,カンマ\",v1,,FALSE";
        // Row 4: empty slot '-' -> skipped, NOT listed in unresolved
        let row4 = ",,,,,,,,✅,TRUE,防ホシノ,-,水シュン,バネル,水シロコ,ドミチル,攻ホシノ,水シュエリン,レヒフミ,アジュリ,ヒビキ,マレイサ,https://youtu.be/x,,, ,TRUE";
        // Row 5: unresolved alias -> skipped and listed in unresolved
        let row5 = ",,,,,,,,✅,TRUE,謎の生徒,シロコ＊,水シュン,バネル,水シロコ,ドミチル,攻ホシノ,水シュエリン,レヒフミ,アジュリ,ヒビキ,マレイサ,https://youtu.be/y,,, ,TRUE";
        // Row 6: duplicate student in attacker team -> skipped
        let row6 = ",,,,,,,,✅,TRUE,防ホシノ,防ホシノ,水シュン,バネル,水シロコ,ドミチル,攻ホシノ,水シュエリン,レヒフミ,アジュリ,ヒビキ,マレイサ,https://youtu.be/z,,, ,TRUE";
        // Row 7: wrong squad (Special in Striker slot) -> skipped
        let row7 = ",,,,,,,,✅,TRUE,水シロコ,シロコ＊,水シュン,バネル,防ホシノ,ドミチル,攻ホシノ,水シュエリン,レヒフミ,アジュリ,ヒビキ,マレイサ,https://youtu.be/w,,, ,TRUE";
        // Row 8: blank template row (only checkboxes FALSE) -> ignored silently, not skipped
        let row8 = ",,,,,,,, ,FALSE,,,,,,,,,,,,,, , ,FALSE";

        let csv = [header, row1, row2, row3, row4, row5, row6, row7, row8].join("\n");
        let parsed = parse_sheet(&csv, &r).unwrap();

        assert_eq!(parsed.battles.len(), 2);
        assert_eq!(parsed.duplicates, 1);
        assert_eq!(parsed.skipped, 4);
        assert_eq!(parsed.unresolved, vec!["謎の生徒"]);

        let b0 = &parsed.battles[0];
        assert_eq!(b0.attack, [10098, 10100, 10143, 10026, 20027, 20053]);
        assert_eq!(b0.defense, [10099, 10144, 10153, 10114, 20000, 20051]);
        assert!(b0.attacker_won);
        assert!(b0.stats);
        assert_eq!(b0.video_url.as_deref(), Some("https://youtu.be/abc"));
        assert_eq!(b0.note.as_deref(), Some("メモ"));
        assert_eq!(b0.version.as_deref(), Some("v1"));

        let b1 = &parsed.battles[1];
        assert!(!b1.attacker_won);
        assert!(!b1.stats);
        assert_eq!(b1.video_url, None, "non-web URL is discarded");
        assert_eq!(b1.note.as_deref(), Some("備考,カンマ"));
    }
}
