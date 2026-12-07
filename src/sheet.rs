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

use crate::{
    Squad, Student,
    search::{self, Filter},
    source,
};

/// Default public tactical-challenge video summary spreadsheet URL.
pub const DEFAULT_URL: &str = "https://docs.google.com/spreadsheets/d/1viqIQlDYsPHUw8ctQbTg23YceWQh_SgTEobl0gG406g/edit?gid=815227856#gid=815227856";

/// Public repository URL of `taikoi2t`, whose nickname rules and `正式名,略称` CSV dictionary
/// design were referenced.
pub const TAIKOI2T_URL: &str = "https://github.com/d371ed/taikoi2t";

/// Rio's built-in default nickname dictionary CSV (`正式名,略称`), authored from SchaleDB and
/// standard Blue Archive PvP player nicknames (such as `クロコ`).
pub const DEFAULT_ALIASES_CSV: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/data/default_aliases.csv"
));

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
                if let Some((base, costume)) = split_costume(&student.name) {
                    if let Some(prefix) = costume.chars().next() {
                        insert_auto(format!("{prefix}{base}"), student.id);
                    }
                    insert_auto(format!("{costume}{base}"), student.id);
                    let short = match costume {
                        "バニーガール" => Some("バニー"),
                        "応援団" | "チアリーダー" => Some("チア"),
                        "キャンプ" => Some("キャン"),
                        "ライディング" => Some("ライ"),
                        _ => None,
                    };
                    if let Some(short) = short {
                        insert_auto(format!("{short}{base}"), student.id);
                    }
                }
            }
        }

        let mut aliases: HashMap<String, i64> = candidates
            .into_iter()
            .filter_map(|(key, id)| id.map(|id| (key, id)))
            .collect();

        // Exact `taikoi2t` exceptions and disambiguated style labels:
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
                aliases.insert("ホシノ（臨戦・防御）".to_owned(), style0.id);
            }
            if let Some(style1) = list.get(1) {
                aliases.insert("攻ホシノ".to_owned(), style1.id);
                aliases.insert("ホシノ（臨戦・攻撃）".to_owned(), style1.id);
            }
        }

        // 3. シュン（水着）: StyleId 0 (lower ID, 10143) = 水シュン,
        //                    StyleId 1 (higher ID, 10144) = 水シュエリン.
        if let Some(list) = by_formal.get("シュン（水着）") {
            if let Some(style0) = list.first() {
                aliases.insert("水シュン".to_owned(), style0.id);
                aliases.insert("シュン（水着・通常）".to_owned(), style0.id);
            }
            if let Some(style1) = list.get(1) {
                aliases.insert("水シュエリン".to_owned(), style1.id);
                aliases.insert("シュン（水着・水シュエリン）".to_owned(), style1.id);
            }
        }

        let mut resolver = Self { aliases, squads };
        resolver.apply_alias_csv(DEFAULT_ALIASES_CSV);
        resolver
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
            .map_err(|e| format!("略称辞書 CSV を読めませんでした ({}): {e}", path.display()))?;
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

/// Unambiguous canonical key written to CSV column 1 for `student`.
pub fn canonical_student_key(student: &Student) -> String {
    match student.id {
        10098 => "防ホシノ".to_owned(),
        10099 => "攻ホシノ".to_owned(),
        10143 => "水シュン".to_owned(),
        10144 => "水シュエリン".to_owned(),
        _ => student.name.clone(),
    }
}

/// Human-readable student label shown in UI lists and chips, disambiguating style variants.
pub fn student_display_label(student: &Student) -> String {
    match student.id {
        10098 => "ホシノ（臨戦・防御）".to_owned(),
        10099 => "ホシノ（臨戦・攻撃）".to_owned(),
        10143 => "シュン（水着・通常）".to_owned(),
        10144 => "シュン（水着・水シュエリン）".to_owned(),
        _ => student.name.clone(),
    }
}

/// One user-defined nickname entry stored in Rio's local `aliases.csv`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomAlias {
    /// Resolved SchaleDB student ID.
    pub student_id: i64,
    /// Unambiguous canonical key written to CSV column 1 (e.g. `"シロコ＊テラー"`, `"防ホシノ"`).
    pub canonical_target: String,
    /// Human-readable student label shown in the UI.
    pub student_label: String,
    /// Nickname token used in spreadsheets (e.g. `"クロコ"`).
    pub alias: String,
}

impl CustomAlias {
    /// Builds a `CustomAlias` for `student` and trimmed `alias`.
    pub fn of(student: &Student, alias: &str) -> Self {
        Self {
            student_id: student.id,
            canonical_target: canonical_student_key(student),
            student_label: student_display_label(student),
            alias: trim_cell(alias).to_owned(),
        }
    }
}

fn escape_csv_field(field: &str) -> String {
    if field.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_owned()
    }
}

/// Parses Rio's local `aliases.csv` text into ordered, deduplicated `CustomAlias` entries.
pub fn parse_custom_aliases(csv_text: &str, students: &[Student]) -> Vec<CustomAlias> {
    let by_id: HashMap<i64, &Student> = students.iter().map(|s| (s.id, s)).collect();
    let mut resolver = StudentResolver::from_students(students);
    let mut entries: Vec<CustomAlias> = Vec::new();
    for row in parse_csv(csv_text) {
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
            .filter(|id| by_id.contains_key(id))
            .or_else(|| resolver.resolve(target));
        let Some(id) = resolved_id else {
            continue;
        };
        let Some(&student) = by_id.get(&id) else {
            continue;
        };
        resolver.aliases.insert(alias.to_owned(), id);
        upsert_custom_alias(&mut entries, alias, student);
    }
    entries
}

/// Formats `entries` as a `taikoi2t`-compatible 2-column UTF-8 CSV (`正式名,略称`).
pub fn format_custom_aliases(entries: &[CustomAlias]) -> String {
    let mut out =
        String::from("# Rio 略称辞書（1列目: 生徒名またはID, 2列目: スプレッドシート上の略称）\n");
    for entry in entries {
        out.push_str(&escape_csv_field(&entry.canonical_target));
        out.push(',');
        out.push_str(&escape_csv_field(&entry.alias));
        out.push('\n');
    }
    out
}

/// Loads Rio's local `aliases.csv` if present, returning an empty list when absent or unreadable.
pub fn load_custom_aliases(path: &Path, students: &[Student]) -> Vec<CustomAlias> {
    std::fs::read_to_string(path)
        .map(|text| parse_custom_aliases(&text, students))
        .unwrap_or_default()
}

/// Atomically writes `entries` to `path` (or removes `path` when `entries` is empty).
pub fn save_custom_aliases(path: &Path, entries: &[CustomAlias]) -> Result<(), String> {
    let fail =
        |e: std::io::Error| format!("略称辞書を保存できませんでした ({}): {e}", path.display());
    if entries.is_empty() {
        if path.exists() {
            std::fs::remove_file(path).map_err(fail)?;
        }
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(fail)?;
    }
    let part = path.with_extension("part");
    std::fs::write(&part, format_custom_aliases(entries)).map_err(fail)?;
    std::fs::rename(&part, path).map_err(fail)
}

/// Inserts or updates a custom nickname entry in place.
pub fn upsert_custom_alias(entries: &mut Vec<CustomAlias>, alias: &str, student: &Student) {
    let item = CustomAlias::of(student, alias);
    if item.alias.is_empty() {
        return;
    }
    if let Some(existing) = entries.iter_mut().find(|e| e.alias == item.alias) {
        *existing = item;
    } else {
        entries.push(item);
    }
}

/// Removes the custom nickname matching `alias`, returning whether an entry was removed.
pub fn remove_custom_alias(entries: &mut Vec<CustomAlias>, alias: &str) -> bool {
    let trimmed = trim_cell(alias);
    let before = entries.len();
    entries.retain(|e| e.alias != trimmed);
    entries.len() < before
}

/// Origin of a row in Rio's merged 2D nickname dictionary table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AliasRowKind {
    /// Built-in default row from `data/default_aliases.csv` (rendered on a Blue background).
    Default,
    /// User-added row in `<data_dir>/aliases.csv` (rendered on a Green background).
    Added,
    /// User row in `<data_dir>/aliases.csv` overriding a default alias (rendered on a Green background).
    Override,
}

impl AliasRowKind {
    /// Short badge label shown in the first column of the 2D dictionary table.
    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "既定",
            Self::Added => "追加",
            Self::Override => "上書き",
        }
    }

    /// Whether this row belongs to the user's custom dictionary (`aliases.csv`).
    pub fn is_custom(self) -> bool {
        matches!(self, Self::Added | Self::Override)
    }
}

/// Filter mode for the 2D nickname dictionary table.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AliasTableFilter {
    #[default]
    All,
    Added,
    Default,
}

/// What saving the current row draft in the 2D dictionary editor will perform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AliasEditAction {
    /// Appends a new user row (`追加`).
    Add,
    /// Updates an existing user row (`更新`).
    Update,
    /// Overrides a built-in default row with a different target student (`上書き`).
    OverrideDefault,
}

impl AliasEditAction {
    pub fn button_label(self) -> &'static str {
        match self {
            Self::Add => "追加",
            Self::Update => "更新",
            Self::OverrideDefault => "上書き",
        }
    }
}

/// One row of the merged 2D nickname dictionary table shown in the `外部編成` tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedAliasRow {
    pub alias: String,
    pub student_id: i64,
    pub student_label: String,
    pub canonical_target: String,
    pub kind: AliasRowKind,
}

/// Returns Rio's built-in default nickname entries (`data/default_aliases.csv` plus any
/// unambiguous 1-character prefix for newly added costumed students in `students`).
pub fn default_alias_entries(students: &[Student]) -> Vec<CustomAlias> {
    let mut entries = parse_custom_aliases(DEFAULT_ALIASES_CSV, students);
    let mut known_aliases: HashSet<String> = entries.iter().map(|e| e.alias.clone()).collect();

    let mut by_formal: HashMap<&str, usize> = HashMap::new();
    for s in students {
        *by_formal.entry(s.name.as_str()).or_default() += 1;
    }
    let mut short_cands: HashMap<String, Option<&Student>> = HashMap::new();
    for s in students {
        if by_formal.get(s.name.as_str()) == Some(&1)
            && let Some((base, costume)) = split_costume(&s.name)
            && let Some(prefix) = costume.chars().next()
        {
            let key = format!("{prefix}{base}");
            if !by_formal.contains_key(key.as_str()) {
                short_cands
                    .entry(key)
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(s));
            }
        }
    }
    let mut extra: Vec<CustomAlias> = short_cands
        .into_iter()
        .filter_map(|(alias, student)| {
            let s = student?;
            (!known_aliases.contains(&alias)).then(|| {
                known_aliases.insert(alias.clone());
                CustomAlias::of(s, &alias)
            })
        })
        .collect();
    extra.sort_by(|a, b| {
        a.student_label
            .cmp(&b.student_label)
            .then_with(|| a.alias.cmp(&b.alias))
    });
    entries.extend(extra);
    entries
}

/// Merges built-in default rows (Blue) and user custom rows (Green) into a single 2D table,
/// placing user rows first (most recently added/edited at the top) and deduplicating by `alias`.
pub fn merge_alias_table(defaults: &[CustomAlias], custom: &[CustomAlias]) -> Vec<MergedAliasRow> {
    let default_by_alias: HashMap<&str, i64> = defaults
        .iter()
        .map(|e| (e.alias.as_str(), e.student_id))
        .collect();
    let mut seen_aliases: HashSet<&str> = HashSet::with_capacity(custom.len());
    let mut rows = Vec::with_capacity(defaults.len() + custom.len());

    for entry in custom.iter().rev() {
        seen_aliases.insert(entry.alias.as_str());
        let kind = match default_by_alias.get(entry.alias.as_str()) {
            Some(&def_id) if def_id != entry.student_id => AliasRowKind::Override,
            _ => AliasRowKind::Added,
        };
        rows.push(MergedAliasRow {
            alias: entry.alias.clone(),
            student_id: entry.student_id,
            student_label: entry.student_label.clone(),
            canonical_target: entry.canonical_target.clone(),
            kind,
        });
    }

    for entry in defaults {
        if seen_aliases.contains(entry.alias.as_str()) {
            continue;
        }
        rows.push(MergedAliasRow {
            alias: entry.alias.clone(),
            student_id: entry.student_id,
            student_label: entry.student_label.clone(),
            canonical_target: entry.canonical_target.clone(),
            kind: AliasRowKind::Default,
        });
    }
    rows
}

/// Filters `rows` by `AliasTableFilter` and an optional search `query` (matching nickname,
/// formal student name, disambiguated label, or reading in hiragana/katakana).
pub fn filter_alias_rows<'a>(
    rows: &'a [MergedAliasRow],
    filter: AliasTableFilter,
    query: &str,
    students: &[Student],
) -> Vec<&'a MergedAliasRow> {
    let tokens: Vec<String> = trim_cell(query)
        .split(|c: char| c.is_whitespace() || c == '\u{3000}')
        .map(fold_alias_search)
        .filter(|t| !t.is_empty())
        .collect();
    let readings: HashMap<i64, String> = if tokens.is_empty() {
        HashMap::new()
    } else {
        students
            .iter()
            .map(|s| {
                (
                    s.id,
                    fold_alias_search(s.reading.as_deref().unwrap_or_default()),
                )
            })
            .collect()
    };

    rows.iter()
        .filter(|row| match filter {
            AliasTableFilter::All => true,
            AliasTableFilter::Added => row.kind.is_custom(),
            AliasTableFilter::Default => row.kind == AliasRowKind::Default,
        })
        .filter(|row| {
            if tokens.is_empty() {
                return true;
            }
            let reading = readings
                .get(&row.student_id)
                .map(String::as_str)
                .unwrap_or("");
            let combined = format!(
                "{} {} {} {}",
                fold_alias_search(&row.alias),
                fold_alias_search(&row.student_label),
                fold_alias_search(&row.canonical_target),
                reading
            );
            tokens.iter().all(|tok| combined.contains(tok.as_str()))
        })
        .collect()
}

/// Validates a 2D table row draft (`alias_raw`, `target_raw`) for adding, updating an existing
/// custom row (`editing_original`), or overriding a built-in default row.
pub fn validate_alias_edit<'a>(
    alias_raw: &str,
    target_raw: &str,
    editing_original: Option<&str>,
    students: &'a [Student],
    defaults: &[CustomAlias],
    custom: &[CustomAlias],
) -> Result<(&'a Student, AliasEditAction), &'static str> {
    let student = validate_alias_draft(alias_raw, target_raw, students, custom)?;
    let alias = trim_cell(alias_raw);
    let alias_norm = alias.replace('(', "（").replace(')', "）");
    let orig = editing_original.map(trim_cell).filter(|s| !s.is_empty());

    // Guard against registering any student's formal name as an alias (either redundant self-alias
    // or swapped input columns that would corrupt formal student names during sheet import).
    let matches_own_formal =
        alias_norm == student.name || alias_norm == student_display_label(student);
    if matches_own_formal {
        return Err("正式名称そのものは自動で認識されるため、略称として登録する必要はありません。");
    }
    if students.iter().any(|s| {
        s.id != student.id && (s.name == alias_norm || student_display_label(s) == alias_norm)
    }) {
        return Err(
            "別の生徒の正式名称は略称にできません（入力欄の左右が逆になっていないか確認してください）。",
        );
    }

    let builtin = StudentResolver::from_students(students);
    let builtin_resolved = builtin.resolve(alias);

    if let Some(orig_alias) = orig {
        if alias == orig_alias {
            if custom
                .iter()
                .any(|e| e.alias == orig_alias && e.student_id == student.id)
            {
                return Err("変更がありません。略称または生徒を変更してください。");
            }
            return Ok((student, AliasEditAction::Update));
        }
        if custom.iter().any(|e| e.alias == alias) {
            return Err("その略称はすでに追加されています。表の「編集」から変更してください。");
        }
        if builtin_resolved == Some(student.id) {
            return Err("その表記はすでに既定の辞書で自動変換されるため、登録不要です。");
        }
        return Ok((student, AliasEditAction::Update));
    }

    if custom.iter().any(|e| e.alias == alias) {
        return Err("その略称はすでに追加されています。表の「編集」から変更してください。");
    }
    if let Some(def) = defaults.iter().find(|e| e.alias == alias) {
        if def.student_id == student.id {
            return Err("その略称はすでに既定の辞書（青背景の行）に登録されています。");
        }
        return Ok((student, AliasEditAction::OverrideDefault));
    }
    if let Some(builtin_id) = builtin_resolved {
        if builtin_id == student.id {
            return Err("その表記はすでに既定の辞書で自動変換されるため、登録不要です。");
        }
        return Ok((student, AliasEditAction::OverrideDefault));
    }
    Ok((student, AliasEditAction::Add))
}

/// Applies an add or rename-aware update to `custom`, placing updated/added items at the end
/// so `merge_alias_table` displays them at the top of the Green section.
pub fn apply_alias_edit(
    entries: &mut Vec<CustomAlias>,
    editing_original: Option<&str>,
    alias: &str,
    student: &Student,
) {
    if let Some(orig) = editing_original.map(trim_cell).filter(|s| !s.is_empty()) {
        entries.retain(|e| e.alias != orig);
    }
    let trimmed = trim_cell(alias);
    if trimmed.is_empty() {
        return;
    }
    entries.retain(|e| e.alias != trimmed);
    entries.push(CustomAlias::of(student, trimmed));
}

/// Imports external `正式名,略称` CSV rows into `custom`, skipping rows already identical to
/// `defaults` or `custom`. Returns `(valid_rows_parsed, newly_added_or_updated)`.
pub fn import_alias_csv_into_custom(
    csv_text: &str,
    students: &[Student],
    defaults: &[CustomAlias],
    custom: &mut Vec<CustomAlias>,
) -> (usize, usize) {
    let parsed = parse_custom_aliases(csv_text, students);
    let valid_count = parsed.len();
    let default_map: HashMap<&str, i64> = defaults
        .iter()
        .map(|e| (e.alias.as_str(), e.student_id))
        .collect();
    let by_id: HashMap<i64, &Student> = students.iter().map(|s| (s.id, s)).collect();
    let mut changed = 0usize;

    for item in parsed {
        let Some(&student) = by_id.get(&item.student_id) else {
            continue;
        };
        let existing_custom = custom.iter().find(|e| e.alias == item.alias);
        if let Some(cur) = existing_custom {
            if cur.student_id == item.student_id {
                continue;
            }
            apply_alias_edit(custom, None, &item.alias, student);
            changed += 1;
            continue;
        }
        if default_map.get(item.alias.as_str()) == Some(&item.student_id) {
            continue;
        }
        apply_alias_edit(custom, None, &item.alias, student);
        changed += 1;
    }
    (valid_count, changed)
}

/// Validates an in-app custom alias draft, returning the resolved `Student` or a human-readable
/// explanation for why the `追加` button is disabled. Resolves `target_raw` strictly against
/// built-in `StudentResolver::from_students` so user aliases can never poison formal-name lookup.
pub fn validate_alias_draft<'a>(
    alias_raw: &str,
    target_raw: &str,
    students: &'a [Student],
    _custom: &[CustomAlias],
) -> Result<&'a Student, &'static str> {
    let alias = trim_cell(alias_raw);
    let target = trim_cell(target_raw);
    if alias.is_empty() && target.is_empty() {
        return Err("追加したい略称と、対応する生徒名を入力すると登録できます。");
    }
    if alias.is_empty() {
        return Err("スプレッドシートで使われている略称を入力してください。");
    }
    if alias.starts_with('#') {
        return Err("「#」で始まる文字列はコメント扱いのため略称にできません。");
    }
    if target.is_empty() {
        return Err("対応する生徒名を入力するか、候補から選んでください。");
    }
    let normalized = target.replace('(', "（").replace(')', "）");
    if normalized == "ホシノ（臨戦）" || target == "臨ホシノ" {
        return Err(
            "「ホシノ（臨戦）」は 2 種類あるため、「ホシノ（臨戦・防御）」または「ホシノ（臨戦・攻撃）」を選んでください。",
        );
    }
    if normalized == "シュン（水着）" {
        return Err(
            "「シュン（水着）」は 2 種類あるため、「シュン（水着・通常）」または「シュン（水着・水シュエリン）」を選んでください。",
        );
    }
    let resolver = StudentResolver::from_students(students);
    let resolved_id = target
        .parse::<i64>()
        .ok()
        .or_else(|| resolver.resolve(target));
    let Some(id) = resolved_id else {
        return Err("一致する生徒が見つかりません。正式名を入力するか検索語を変えてください。");
    };
    students
        .iter()
        .find(|s| s.id == id)
        .ok_or("一致する生徒が見つかりません。正式名を入力するか検索語を変えてください。")
}

fn fold_alias_search(text: &str) -> String {
    text.chars()
        .filter(|c| {
            !c.is_whitespace()
                && !matches!(
                    *c,
                    '\u{3000}' | '＊' | '*' | '（' | '）' | '(' | ')' | '・' | '／' | '/'
                )
        })
        .map(|c| match c {
            'ぁ'..='ゖ' => char::from_u32(u32::from(c) + 0x60).unwrap_or(c),
            _ => c.to_ascii_lowercase(),
        })
        .collect()
}

/// Suggests up to `limit` matching students when the user types part of a student's name,
/// reading, or costume (in any order, with or without `＊`, parentheses, or spaces).
pub fn suggest_alias_targets<'a>(
    target_raw: &str,
    students: &'a [Student],
    limit: usize,
) -> Vec<&'a Student> {
    let query = trim_cell(target_raw);
    if query.is_empty() || limit == 0 {
        return Vec::new();
    }
    let tokens: Vec<String> = query
        .split(|c: char| c.is_whitespace() || c == '\u{3000}')
        .map(fold_alias_search)
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return Vec::new();
    }

    let mut matches: Vec<&'a Student> = search::found(students, query, &Filter::default());
    for student in students {
        if matches.iter().any(|s| s.id == student.id) {
            continue;
        }
        let mut haystacks = vec![
            fold_alias_search(&student.name),
            fold_alias_search(student.reading.as_deref().unwrap_or_default()),
            fold_alias_search(&student_display_label(student)),
            fold_alias_search(&canonical_student_key(student)),
        ];
        if let Some((base, costume)) = split_costume(&student.name) {
            haystacks.push(fold_alias_search(&format!("{costume}{base}")));
            if let Some(prefix) = costume.chars().next() {
                haystacks.push(fold_alias_search(&format!("{prefix}{base}")));
            }
        }
        let combined = haystacks.join(" ");
        if tokens.iter().all(|tok| combined.contains(tok.as_str())) {
            matches.push(student);
        }
    }
    matches.truncate(limit);
    matches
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
        // Full costume prefixes and disambiguated style labels resolve cleanly
        assert_eq!(r.resolve("水着シロコ"), Some(20027));
        assert_eq!(r.resolve("バニーガールネル"), Some(10026));
        assert_eq!(r.resolve("バニーネル"), Some(10026));
        assert_eq!(r.resolve("体操服ユウカ"), Some(10053));
        assert_eq!(r.resolve("ホシノ（臨戦・防御）"), Some(10098));
        assert_eq!(r.resolve("ホシノ（臨戦・攻撃）"), Some(10099));
        assert_eq!(r.resolve("シュン（水着・通常）"), Some(10143));
        assert_eq!(r.resolve("シュン（水着・水シュエリン）"), Some(10144));
    }

    #[test]
    fn custom_aliases_roundtrip_validate_suggest_and_remove_cleanly() {
        let students = crate::cached_students();
        let dir = std::env::temp_dir().join(format!("rio-aliases-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("aliases.csv");

        assert!(load_custom_aliases(&path, students).is_empty());

        // Validation rejects empty inputs, self-aliases, and ambiguous bare style names with guidance.
        assert!(validate_alias_draft("", "シロコ＊テラー", students, &[]).is_err());
        assert!(validate_alias_draft("クロコ", "", students, &[]).is_err());
        let ambig = validate_alias_draft("臨ホシ", "ホシノ（臨戦）", students, &[]).unwrap_err();
        assert!(ambig.contains("ホシノ（臨戦・防御）") && ambig.contains("ホシノ（臨戦・攻撃）"));

        // Valid target resolves by formal name, disambiguated style label, or existing nickname.
        let terror = validate_alias_draft("クロコ", "シロコ＊テラー", students, &[]).unwrap();
        assert_eq!(terror.id, 10100);
        let tank_hoshino =
            validate_alias_draft("タンクホシノ", "ホシノ（臨戦・防御）", students, &[]).unwrap();
        assert_eq!(tank_hoshino.id, 10098);

        let mut entries = Vec::new();
        upsert_custom_alias(&mut entries, "クロコ", terror);
        upsert_custom_alias(
            &mut entries,
            "水,おじ",
            validate_alias_draft("水,おじ", "ホシノ（水着）", students, &[]).unwrap(),
        );
        upsert_custom_alias(&mut entries, "タンクホシノ", tank_hoshino);
        save_custom_aliases(&path, &entries).unwrap();

        let reloaded = load_custom_aliases(&path, students);
        assert_eq!(reloaded.len(), 3);
        assert_eq!(reloaded[0].alias, "クロコ");
        assert_eq!(reloaded[0].student_id, 10100);
        assert_eq!(reloaded[1].alias, "水,おじ");
        assert_eq!(reloaded[1].student_id, 10045);
        assert_eq!(reloaded[2].canonical_target, "防ホシノ");
        assert_eq!(reloaded[2].student_label, "ホシノ（臨戦・防御）");

        // Suggestions surface matching students across omitted `＊`, hiragana, reversed costume, and spaces.
        for q in ["テラー", "シロコテラー", "しろこてらー"] {
            let hits = suggest_alias_targets(q, students, 6);
            assert!(
                hits.iter().any(|s| s.id == 10100),
                "query {q:?} must surface シロコ＊テラー"
            );
        }
        for q in ["臨戦", "ホシノ 臨戦", "臨戦ホシノ", "臨ホシノ", "臨ホシ"] {
            let hits = suggest_alias_targets(q, students, 6);
            assert!(
                hits.iter().any(|s| s.id == 10098) && hits.iter().any(|s| s.id == 10099),
                "query {q:?} must surface both ホシノ（臨戦） styles"
            );
        }
        for q in ["ホシノ 水着", "水着ホ"] {
            let hits = suggest_alias_targets(q, students, 6);
            assert!(
                hits.iter().any(|s| s.id == 10045),
                "query {q:?} must surface ホシノ（水着）"
            );
        }

        // Removing all entries deletes the file cleanly.
        assert!(remove_custom_alias(&mut entries, "クロコ"));
        assert!(remove_custom_alias(&mut entries, "水,おじ"));
        assert!(remove_custom_alias(&mut entries, "タンクホシノ"));
        save_custom_aliases(&path, &entries).unwrap();
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn external_alias_csv_adds_and_overrides_entries() {
        let mut r = resolver();
        // `クロコ` is now built into `data/default_aliases.csv` out of the box!
        assert_eq!(r.resolve("クロコ"), Some(10100));
        assert_eq!(r.resolve("チャリコ"), Some(10024));
        assert_eq!(r.resolve("カジコ"), Some(20027));
        assert_eq!(r.resolve("美琴"), Some(10079));
        assert_eq!(r.resolve("佐天"), Some(26011));
        assert_eq!(r.resolve("ミク"), Some(20007));
        assert_eq!(r.resolve("食蜂"), Some(10080));
        assert_eq!(r.resolve("水おじ"), None);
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
    fn merged_alias_table_distinguishes_default_added_and_override_rows_and_filters() {
        let students = crate::cached_students();
        let defaults = default_alias_entries(students);
        assert!(
            defaults
                .iter()
                .any(|e| e.alias == "クロコ" && e.student_id == 10100),
            "default_aliases.csv must contain クロコ -> シロコ＊テラー"
        );
        for (alias, expected_id) in [
            ("チャリコ", 10024),
            ("カジコ", 20027),
            ("美琴", 10079),
            ("佐天", 26011),
            ("ミク", 20007),
            ("食蜂", 10080),
        ] {
            assert!(
                defaults
                    .iter()
                    .any(|e| e.alias == alias && e.student_id == expected_id),
                "default_aliases.csv must contain {alias} -> {expected_id}"
            );
        }
        assert!(
            defaults
                .iter()
                .any(|e| e.alias == "バネル" && e.student_id == 10026)
        );

        // Adding a duplicate of an existing default row is rejected, while overriding to a
        // different student produces `OverrideDefault`.
        assert!(
            validate_alias_edit("クロコ", "シロコ＊テラー", None, students, &defaults, &[])
                .is_err()
        );
        let (iroha, act) =
            validate_alias_edit("水シロコ", "イロハ", None, students, &defaults, &[]).unwrap();
        assert_eq!(iroha.id, 20016);
        assert_eq!(act, AliasEditAction::OverrideDefault);

        let (mizu_hoshino, add_act) =
            validate_alias_edit("水おじ", "ホシノ（水着）", None, students, &defaults, &[])
                .unwrap();
        assert_eq!(add_act, AliasEditAction::Add);

        let mut custom = Vec::new();
        apply_alias_edit(&mut custom, None, "水シロコ", iroha);
        apply_alias_edit(&mut custom, None, "水おじ", mizu_hoshino);

        let merged = merge_alias_table(&defaults, &custom);
        // Most recent custom row stands first (Green `Added`), followed by overridden row (Green `Override`),
        // then non-overridden Blue `Default` rows, with zero duplicate `水シロコ`.
        assert_eq!(merged[0].alias, "水おじ");
        assert_eq!(merged[0].kind, AliasRowKind::Added);
        assert_eq!(merged[1].alias, "水シロコ");
        assert_eq!(merged[1].kind, AliasRowKind::Override);
        assert_eq!(
            merged.iter().filter(|r| r.alias == "水シロコ").count(),
            1,
            "overridden default alias must not appear twice"
        );

        let only_added = filter_alias_rows(&merged, AliasTableFilter::Added, "", students);
        assert_eq!(only_added.len(), 2);
        let only_default = filter_alias_rows(&merged, AliasTableFilter::Default, "", students);
        assert_eq!(only_default.len(), defaults.len() - 1);

        // Filtering by hiragana reading or nickname finds matching rows across both sections.
        let kuroko_hits = filter_alias_rows(&merged, AliasTableFilter::All, "くろこ", students);
        assert!(kuroko_hits.iter().any(|r| r.alias == "クロコ"));

        // Renaming an existing custom row via `editing_original` replaces the old alias cleanly.
        let (same_hoshino, upd_act) = validate_alias_edit(
            "水着おじ",
            "ホシノ（水着）",
            Some("水おじ"),
            students,
            &defaults,
            &custom,
        )
        .unwrap();
        assert_eq!(upd_act, AliasEditAction::Update);
        apply_alias_edit(&mut custom, Some("水おじ"), "水着おじ", same_hoshino);
        assert!(!custom.iter().any(|e| e.alias == "水おじ"));
        assert!(custom.iter().any(|e| e.alias == "水着おじ"));

        // Self-aliases and swapped formal-name aliases are rejected cleanly.
        assert!(validate_alias_edit("ホシノ", "ホシノ", None, students, &defaults, &[]).is_err());
        assert!(
            validate_alias_edit("イロハ", "ホシノ（水着）", None, students, &defaults, &[])
                .is_err()
        );
        // `チアヒビキ` resolves automatically via `"応援団" => "チア"`.
        assert_eq!(resolver().resolve("チアヒビキ"), Some(16010));

        // Importing external CSV skips rows already matching `defaults` or `custom`, and returns `(valid, changed)`.
        let (valid, imported) = import_alias_csv_into_custom(
            "正式名,略称\nシロコ＊テラー,クロコ\nホシノ（水着）,水着おじ\nシュン（幼女）,シュエリン\n",
            students,
            &defaults,
            &mut custom,
        );
        assert_eq!((valid, imported), (3, 1));
        assert_eq!(
            import_alias_csv_into_custom(
                "水おじ,ホシノ（水着）\n",
                students,
                &defaults,
                &mut custom
            ),
            (0, 0)
        );
        assert!(
            custom
                .iter()
                .any(|e| e.alias == "シュエリン" && e.student_id == 10025)
        );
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
