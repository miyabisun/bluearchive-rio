//! Bridge and MCP tool provider connecting the local HTTP MCP server to the running GPUI
//! `Rio` window entity.
//!
//! HTTP requests execute on worker threads and dispatch typed `UiCommand`s over an
//! event-driven `futures::channel::mpsc` channel to a `window.spawn` task on the GPUI UI
//! thread. There is zero idle polling and zero memory overhead when no MCP requests arrive.
//! When the window is closed or not yet attached, calls fail immediately with structured
//! `ui_unavailable` errors without hanging.

use std::{
    sync::{
        Arc, Mutex, PoisonError,
        mpsc::{self as sync_mpsc, RecvTimeoutError},
    },
    time::Duration,
};

use futures::{StreamExt as _, channel::mpsc};
use gpui::{App, Context, Window};
use serde_json::{Map, Value, json};

use crate::{
    Armor, Attack, Role, Squad, Student,
    http_mcp::{ToolOutput, ToolProvider},
    live::{front_json, ground_str, screen_json, status_label, student_json},
    mcp::{
        ValidationError, find_students_json, format_formation, formation_tool_schemas, parse_id,
        parse_page, parse_reported, resolve_student, resolve_team,
    },
    search::Filter,
    settings::ThemeChoice,
    source::{Reported, Source},
    store::{Amended, Who},
    tier::Tier,
    view::{self, UpdateState},
    watch::{Choice, Opponent, Status},
};

use super::{ExternalSub, HistorySub, Rio, Sub, Tab, theme::Theme};

/// Default timeout for waiting on a GPUI UI thread response. Kept below `http_mcp`'s
/// 5-second socket I/O timeout so callers always receive a structured JSON-RPC response.
pub const DEFAULT_UI_TIMEOUT: Duration = Duration::from_secs(4);

/// Target search box for `navigate`'s optional `search` parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchTarget {
    Add,
    Tiers,
}

impl SearchTarget {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "add" => Some(Self::Add),
            "tiers" => Some(Self::Tiers),
            _ => None,
        }
    }

    fn as_sub(self) -> Sub {
        match self {
            Self::Add => Sub::Add,
            Self::Tiers => Sub::Tiers,
        }
    }
}

/// Validated arguments for `navigate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigateArgs {
    pub tab: Option<Tab>,
    pub sub_tab: Option<Sub>,
    pub history_sub_tab: Option<HistorySub>,
    pub external_sub_tab: Option<ExternalSub>,
    pub settings_open: Option<bool>,
    pub search: Option<String>,
    pub search_target: Option<SearchTarget>,
}

/// Defense selection strategy for `select_choice`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefenseSpec {
    LikelyIndex(usize),
    Rest([i64; 3]),
}

/// Attack selection strategy for `select_choice`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttackSpec {
    None,
    Index(usize),
    Team([i64; 6]),
}

/// Validated arguments for `select_choice`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectChoiceArgs {
    pub defense: DefenseSpec,
    pub attack: AttackSpec,
}

/// Validated partial update arguments for `edit_formation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditFormationArgs {
    pub id: i64,
    pub attack: Option<[i64; 6]>,
    pub defense: Option<[i64; 6]>,
    pub reported: Option<Option<Reported>>,
    pub url: Option<Option<String>>,
}

/// Typed commands dispatched from HTTP MCP worker threads to the GPUI `Rio` entity.
#[derive(Debug, Clone)]
pub enum UiCommand {
    GetAppState,
    Navigate(NavigateArgs),
    SetPaused {
        paused: bool,
    },
    SetTheme {
        theme: ThemeChoice,
    },
    SelectChoice(SelectChoiceArgs),
    ClearChoice,
    ListFormations,
    RegisterFormation {
        attack: [i64; 6],
        defense: [i64; 6],
        source: Source,
    },
    EditFormation(EditFormationArgs),
    DeleteFormation {
        id: i64,
    },
    SetBarred {
        student_id: i64,
        student_name: String,
        barred: bool,
    },
    SetTier {
        student_id: i64,
        student_name: String,
        tier: Option<Tier>,
    },
}

struct UiRequest {
    command: UiCommand,
    reply: sync_mpsc::SyncSender<Result<Value, Value>>,
}

/// Receiver side attached to a live `Rio` entity via `Rio::attach_ui_bridge`.
pub struct UiCommandReceiver {
    rx: mpsc::UnboundedReceiver<UiRequest>,
}

/// Thread-safe handle used by HTTP MCP threads to inspect and control the live GPUI `Rio` window.
#[derive(Clone)]
pub struct UiBridge {
    sender: Arc<Mutex<Option<mpsc::UnboundedSender<UiRequest>>>>,
    timeout: Duration,
}

impl UiBridge {
    /// Creates a connected `(UiBridge, UiCommandReceiver)` pair with `DEFAULT_UI_TIMEOUT`.
    pub fn new() -> (Self, UiCommandReceiver) {
        let (tx, rx) = mpsc::unbounded();
        let bridge = Self {
            sender: Arc::new(Mutex::new(Some(tx))),
            timeout: DEFAULT_UI_TIMEOUT,
        };
        (bridge, UiCommandReceiver { rx })
    }

    /// Creates a bridge representing a closed or unstarted UI window.
    pub fn disconnected() -> Self {
        Self {
            sender: Arc::new(Mutex::new(None)),
            timeout: DEFAULT_UI_TIMEOUT,
        }
    }

    /// Overrides the response timeout (useful for deterministic unit tests).
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Marks the bridge closed so subsequent calls fail immediately with `ui_unavailable`.
    pub fn close(&self) {
        let mut guard = self.sender.lock().unwrap_or_else(PoisonError::into_inner);
        guard.take();
    }

    /// Enqueues `command` on the GPUI channel without blocking, returning the oneshot receiver
    /// for its result. Fails immediately with `ui_unavailable` if the UI is already closed.
    fn send_command(
        &self,
        command: UiCommand,
    ) -> Result<sync_mpsc::Receiver<Result<Value, Value>>, Value> {
        let (reply_tx, reply_rx) = sync_mpsc::sync_channel(1);
        let sent = {
            let mut guard = self.sender.lock().unwrap_or_else(PoisonError::into_inner);
            match guard.as_ref() {
                Some(tx) => {
                    if tx
                        .unbounded_send(UiRequest {
                            command,
                            reply: reply_tx,
                        })
                        .is_ok()
                    {
                        true
                    } else {
                        guard.take();
                        false
                    }
                }
                None => false,
            }
        };
        if sent {
            Ok(reply_rx)
        } else {
            Err(ui_unavailable_error())
        }
    }

    /// Waits up to `self.timeout` for a previously enqueued command's reply.
    fn recv_reply(
        &self,
        reply_rx: sync_mpsc::Receiver<Result<Value, Value>>,
    ) -> Result<Value, Value> {
        match reply_rx.recv_timeout(self.timeout) {
            Ok(outcome) => outcome,
            Err(RecvTimeoutError::Disconnected) => {
                self.close();
                Err(ui_unavailable_error())
            }
            Err(RecvTimeoutError::Timeout) => Err(error_json(
                "ui_timeout",
                "Rio の UI スレッドがタイムアウト時間内に応答しませんでした",
            )),
        }
    }

    /// Dispatches `command` to the GPUI UI thread and waits up to `self.timeout` for the reply.
    pub fn execute(&self, command: UiCommand) -> Result<Value, Value> {
        let reply_rx = self.send_command(command)?;
        self.recv_reply(reply_rx)
    }
}

fn error_json(code: &'static str, message: impl Into<String>) -> Value {
    json!({
        "error": code,
        "message": message.into(),
    })
}

fn ui_unavailable_error() -> Value {
    error_json(
        "ui_unavailable",
        "Rio のウィンドウが閉じているか、まだ起動していません",
    )
}

fn theme_to_str(choice: ThemeChoice) -> &'static str {
    match choice {
        ThemeChoice::Auto => "system",
        ThemeChoice::Light => "light",
        ThemeChoice::Dark => "dark",
    }
}

fn parse_theme(raw: &str) -> Option<ThemeChoice> {
    match raw {
        "system" | "auto" => Some(ThemeChoice::Auto),
        "light" => Some(ThemeChoice::Light),
        "dark" => Some(ThemeChoice::Dark),
        _ => None,
    }
}

fn parse_tab(raw: &str) -> Option<Tab> {
    match raw {
        "match" => Some(Tab::Match),
        "history" => Some(Tab::History),
        "register" => Some(Tab::Register),
        "external" => Some(Tab::External),
        _ => None,
    }
}

fn parse_sub(raw: &str) -> Option<Sub> {
    match raw {
        "add" => Some(Sub::Add),
        "edit" => Some(Sub::Edit),
        "tiers" => Some(Sub::Tiers),
        _ => None,
    }
}

fn parse_history_sub(raw: &str) -> Option<HistorySub> {
    match raw {
        "records" => Some(HistorySub::Records),
        "defense" => Some(HistorySub::Defense),
        "ranking" => Some(HistorySub::Ranking),
        _ => None,
    }
}

fn parse_external_sub(raw: &str) -> Option<ExternalSub> {
    match raw {
        "import" => Some(ExternalSub::Import),
        "dictionary" => Some(ExternalSub::Dictionary),
        _ => None,
    }
}

fn parse_tier_str(raw: &str) -> Option<Tier> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "S" => Some(Tier::S),
        "A" => Some(Tier::A),
        "B" => Some(Tier::B),
        "C" => Some(Tier::C),
        "D" => Some(Tier::D),
        _ => None,
    }
}

fn squad_str(squad: Squad) -> &'static str {
    match squad {
        Squad::Main => "striker",
        Squad::Support => "special",
    }
}

fn role_str(role: Role) -> &'static str {
    match role {
        Role::Tanker => "tanker",
        Role::DamageDealer => "damage_dealer",
        Role::Healer => "healer",
        Role::Supporter => "supporter",
        Role::Vehicle => "vehicle",
    }
}

fn attack_str(attack: Attack) -> &'static str {
    match attack {
        Attack::Explosion => "explosion",
        Attack::Pierce => "pierce",
        Attack::Mystic => "mystic",
        Attack::Sonic => "sonic",
    }
}

fn armor_str(armor: Armor) -> &'static str {
    match armor {
        Armor::LightArmor => "light",
        Armor::HeavyArmor => "heavy",
        Armor::CompositeArmor => "composite",
        Armor::Unarmed => "unarmed",
        Armor::ElasticArmor => "elastic",
    }
}

fn filter_json(query: &str, filter: &Filter) -> Value {
    json!({
        "query": query,
        "squads": filter.squads.iter().copied().map(squad_str).collect::<Vec<_>>(),
        "roles": filter.roles.iter().copied().map(role_str).collect::<Vec<_>>(),
        "attacks": filter.attacks.iter().copied().map(attack_str).collect::<Vec<_>>(),
        "armors": filter.armors.iter().copied().map(armor_str).collect::<Vec<_>>(),
    })
}

fn update_state_json(update: &UpdateState) -> Value {
    match update {
        UpdateState::Checking => json!({
            "kind": "checking",
            "text": view::update_text(update),
        }),
        UpdateState::Latest { current } => json!({
            "kind": "latest",
            "current": current,
            "text": view::update_text(update),
        }),
        UpdateState::Available { current, latest } => json!({
            "kind": "available",
            "current": current,
            "latest": latest,
            "text": view::update_text(update),
        }),
        UpdateState::Installing { latest } => json!({
            "kind": "installing",
            "latest": latest,
            "text": view::update_text(update),
        }),
        UpdateState::Failed { error } => json!({
            "kind": "failed",
            "error": error,
            "text": view::update_text(update),
        }),
    }
}

fn resolve_rest(roster: &[Student], raw: &Value) -> Result<[i64; 3], ValidationError> {
    let three = || {
        ValidationError::new(
            "invalid_rest",
            "rest は D2〜D4 のストライカー 3 人の配列で指定します",
        )
    };
    let items = raw.as_array().ok_or_else(three)?;
    if items.len() != 3 {
        return Err(three());
    }
    let mut rest = [0; 3];
    for (idx, item) in items.iter().enumerate() {
        let student = resolve_student(roster, item)?;
        if student.squad != Squad::Main {
            return Err(ValidationError::new(
                "invalid_squad_slot",
                format!(
                    "防衛の D{} に {} は入れられません（スペシャルの生徒です）",
                    idx + 2,
                    student.name
                ),
            ));
        }
        if rest[..idx].contains(&student.id) {
            return Err(ValidationError::new(
                "duplicate_student",
                format!("rest に {} が重複しています", student.name),
            ));
        }
        rest[idx] = student.id;
    }
    Ok(rest)
}

fn parse_usize_arg(raw: &Value, code: &'static str, name: &str) -> Result<usize, ValidationError> {
    raw.as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| ValidationError::new(code, format!("{name} は 0 以上の整数で指定します")))
}

fn parse_navigate_args(args: &Map<String, Value>) -> Result<NavigateArgs, ValidationError> {
    let tab = match args.get("tab") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(parse_tab(s).ok_or_else(|| {
            ValidationError::new(
                "invalid_tab",
                "tab は \"match\" / \"history\" / \"register\" / \"external\" のいずれかを指定してください",
            )
        })?),
        Some(_) => {
            return Err(ValidationError::new(
                "invalid_tab",
                "tab は文字列（\"match\" / \"history\" / \"register\" / \"external\"）で指定してください",
            ));
        }
    };

    let sub_tab = match args.get("sub_tab") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(parse_sub(s).ok_or_else(|| {
            ValidationError::new(
                "invalid_sub_tab",
                "sub_tab は \"add\" / \"edit\" / \"tiers\" のいずれかを指定してください",
            )
        })?),
        Some(_) => {
            return Err(ValidationError::new(
                "invalid_sub_tab",
                "sub_tab は文字列（\"add\" / \"edit\" / \"tiers\"）で指定してください",
            ));
        }
    };

    if let (Some(tab), Some(_)) = (tab, sub_tab)
        && tab != Tab::Register
    {
        return Err(ValidationError::new(
            "invalid_arguments",
            "sub_tab は \"register\" タブでのみ指定できます",
        ));
    }

    let history_sub_tab = match args.get("history_sub_tab") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(parse_history_sub(s).ok_or_else(|| {
            ValidationError::new(
                "invalid_history_sub_tab",
                "history_sub_tab は \"records\" / \"defense\" / \"ranking\" のいずれかを指定してください",
            )
        })?),
        Some(_) => {
            return Err(ValidationError::new(
                "invalid_history_sub_tab",
                "history_sub_tab は文字列（\"records\" / \"defense\" / \"ranking\"）で指定してください",
            ));
        }
    };

    if let (Some(tab), Some(_)) = (tab, history_sub_tab)
        && tab != Tab::History
    {
        return Err(ValidationError::new(
            "invalid_arguments",
            "history_sub_tab は \"history\" タブでのみ指定できます",
        ));
    }

    let external_sub_tab = match args.get("external_sub_tab") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(parse_external_sub(s).ok_or_else(|| {
            ValidationError::new(
                "invalid_external_sub_tab",
                "external_sub_tab は \"import\" / \"dictionary\" のいずれかを指定してください",
            )
        })?),
        Some(_) => {
            return Err(ValidationError::new(
                "invalid_external_sub_tab",
                "external_sub_tab は文字列（\"import\" / \"dictionary\"）で指定してください",
            ));
        }
    };

    if let (Some(tab), Some(_)) = (tab, external_sub_tab)
        && tab != Tab::External
    {
        return Err(ValidationError::new(
            "invalid_arguments",
            "external_sub_tab は \"external\" タブでのみ指定できます",
        ));
    }

    let sub_count = usize::from(sub_tab.is_some())
        + usize::from(history_sub_tab.is_some())
        + usize::from(external_sub_tab.is_some());
    if sub_count > 1 {
        return Err(ValidationError::new(
            "invalid_arguments",
            "sub_tab / history_sub_tab / external_sub_tab は同時に指定できません",
        ));
    }

    let settings_open = match args.get("settings_open") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(open)) => Some(*open),
        Some(_) => {
            return Err(ValidationError::new(
                "invalid_arguments",
                "settings_open は真偽値（true / false）で指定してください",
            ));
        }
    };

    let search = match args.get("search") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => {
            return Err(ValidationError::new(
                "invalid_arguments",
                "search は文字列で指定してください",
            ));
        }
    };

    let search_target = match args.get("search_target") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(SearchTarget::parse(s).ok_or_else(|| {
            ValidationError::new(
                "invalid_arguments",
                "search_target は \"add\" / \"tiers\" のいずれかを指定してください",
            )
        })?),
        Some(_) => {
            return Err(ValidationError::new(
                "invalid_arguments",
                "search_target は文字列（\"add\" / \"tiers\"）で指定してください",
            ));
        }
    };

    if tab.is_none()
        && sub_tab.is_none()
        && history_sub_tab.is_none()
        && external_sub_tab.is_none()
        && settings_open.is_none()
        && search.is_none()
    {
        return Err(ValidationError::new(
            "invalid_arguments",
            "tab / sub_tab / history_sub_tab / external_sub_tab / settings_open / search のいずれか 1 つ以上を指定してください",
        ));
    }

    Ok(NavigateArgs {
        tab,
        sub_tab,
        history_sub_tab,
        external_sub_tab,
        settings_open,
        search,
        search_target,
    })
}

fn parse_select_choice_args(
    roster: &[Student],
    args: &Map<String, Value>,
) -> Result<SelectChoiceArgs, ValidationError> {
    let has_likely_idx = args.get("likely_index").is_some_and(|v| !v.is_null());
    let has_rest = args.get("rest").is_some_and(|v| !v.is_null());
    let defense = match (has_likely_idx, has_rest) {
        (true, true) => {
            return Err(ValidationError::new(
                "invalid_arguments",
                "likely_index と rest は同時に指定できません",
            ));
        }
        (false, false) => {
            return Err(ValidationError::new(
                "invalid_arguments",
                "likely_index または rest のいずれかを指定してください",
            ));
        }
        (true, false) => {
            let idx = parse_usize_arg(
                &args["likely_index"],
                "invalid_likely_index",
                "likely_index",
            )?;
            DefenseSpec::LikelyIndex(idx)
        }
        (false, true) => DefenseSpec::Rest(resolve_rest(roster, &args["rest"])?),
    };

    let has_attack_idx = args.get("attack_index").is_some_and(|v| !v.is_null());
    let has_attack = args.get("attack").is_some_and(|v| !v.is_null());
    let attack = match (has_attack_idx, has_attack) {
        (true, true) => {
            return Err(ValidationError::new(
                "invalid_arguments",
                "attack_index と attack は同時に指定できません",
            ));
        }
        (false, false) => AttackSpec::None,
        (true, false) => {
            let idx = parse_usize_arg(
                &args["attack_index"],
                "invalid_attack_index",
                "attack_index",
            )?;
            AttackSpec::Index(idx)
        }
        (false, true) => {
            let team = resolve_team(roster, args, ("attack", "攻め", 'A'))?;
            AttackSpec::Team(team)
        }
    };

    Ok(SelectChoiceArgs { defense, attack })
}

fn parse_edit_formation_args(
    roster: &[Student],
    args: &Map<String, Value>,
) -> Result<EditFormationArgs, ValidationError> {
    let id = parse_id(args)?;
    let attack = if args.contains_key("attack") {
        Some(resolve_team(roster, args, ("attack", "攻め", 'A'))?)
    } else {
        None
    };
    let defense = if args.contains_key("defense") {
        Some(resolve_team(roster, args, ("defense", "防衛", 'D'))?)
    } else {
        None
    };
    let reported = parse_reported(args)?;
    let url = parse_page(args)?;
    Ok(EditFormationArgs {
        id,
        attack,
        defense,
        reported,
        url,
    })
}

fn choice_indices(
    opponent: &Opponent,
    barred: &[i64],
    choice: &Choice,
) -> (Option<usize>, Option<usize>) {
    let held = opponent.held.as_deref();
    let likely_idx = opponent
        .counsel
        .likely
        .iter()
        .position(|entry| entry.rest == choice.rest);
    let attack_idx = likely_idx.and_then(|idx| {
        let attack = choice.attack?;
        let likely = &opponent.counsel.likely[idx];
        view::offered(&likely.attacks, held, barred)
            .into_iter()
            .position(|(tried, _)| tried.attack == attack)
    });
    (likely_idx, attack_idx)
}

fn choice_json(opponent: Option<&Opponent>, barred: &[i64], choice: &Choice) -> Value {
    let [d2, d3, d4] = choice.rest;
    let [sp1, sp2] = choice.front.specials;
    let defense = [choice.front.first, d2, d3, d4, sp1, sp2];
    let (likely_index, attack_index) = opponent
        .map(|opp| choice_indices(opp, barred, choice))
        .unwrap_or((None, None));
    json!({
        "front": front_json(choice.front),
        "rest": choice.rest.into_iter().map(student_json).collect::<Vec<_>>(),
        "defense": defense.into_iter().map(student_json).collect::<Vec<_>>(),
        "attack": choice.attack.map(|team| team.into_iter().map(student_json).collect::<Vec<_>>()),
        "likely_index": likely_index,
        "attack_index": attack_index,
    })
}

fn match_state_json(opponent: Option<&Opponent>, barred: &[i64], chosen: Option<&Choice>) -> Value {
    let Some(opponent) = opponent else {
        return json!({
            "has_opponent": false,
            "opponent": Value::Null,
            "choice": Value::Null,
        });
    };
    let active_choice = chosen.filter(|choice| choice.of(opponent));
    let held = opponent.held.as_deref();
    let name_status = match Who::of(opponent.name.as_ref()) {
        Who::Named(_) => "named",
        Who::Hidden => "hidden",
        Who::Untold => "untold",
    };
    let likely: Vec<Value> = opponent
        .counsel
        .likely
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let [d2, d3, d4] = entry.rest;
            let [sp1, sp2] = opponent.front.specials;
            let whole = [opponent.front.first, d2, d3, d4, sp1, sp2];
            let picked = active_choice.filter(|choice| choice.rest == entry.rest);
            let attacks: Vec<Value> = view::offered(&entry.attacks, held, barred)
                .into_iter()
                .enumerate()
                .map(|(attack_index, (tried, aside))| {
                    let excluded: Vec<Value> = tried
                        .attack
                        .into_iter()
                        .filter_map(|id| {
                            let out = view::out(id, held, barred);
                            out.any().then(|| {
                                json!({
                                    "student": student_json(id),
                                    "not_held": out.not_held,
                                    "barred": out.barred,
                                    "reasons": view::reasons(out),
                                })
                            })
                        })
                        .collect();
                    let taken = picked.is_some_and(|choice| choice.attack == Some(tried.attack));
                    json!({
                        "index": attack_index,
                        "attack": tried.attack.into_iter().map(student_json).collect::<Vec<_>>(),
                        "wins": tried.wins,
                        "battles": tried.battles,
                        "registered": tried.registered,
                        "reported": tried.reported.map(|r| json!({
                            "battles": r.battles,
                            "wins": r.wins,
                        })),
                        "fared": view::fared(tried),
                        "set_aside": aside,
                        "selectable": !aside,
                        "selected": taken,
                        "excluded_students": excluded,
                    })
                })
                .collect();
            json!({
                "index": index,
                "rest": entry.rest.into_iter().map(student_json).collect::<Vec<_>>(),
                "defense": whole.into_iter().map(student_json).collect::<Vec<_>>(),
                "ground": ground_str(entry.ground),
                "ground_label": view::ground(entry.ground),
                "basis": view::basis(entry),
                "selected": picked.is_some(),
                "attacks": attacks,
            })
        })
        .collect();
    json!({
        "has_opponent": true,
        "opponent": {
            "front": front_json(opponent.front),
            "name_status": name_status,
            "held_loaded": opponent.held.is_some(),
            "likely": likely,
        },
        "choice": active_choice.map(|choice| choice_json(Some(opponent), barred, choice)),
    })
}

fn available_actions_json(
    has_opponent: bool,
    has_choice: bool,
    registered_count: usize,
    paused: bool,
) -> Value {
    let action = |tool: &str, enabled: bool, reason: Option<&str>, description: &str| {
        json!({
            "tool": tool,
            "enabled": enabled,
            "reason": reason,
            "description": description,
        })
    };
    json!([
        action(
            "navigate",
            true,
            None,
            "タブ・サブタブ・設定画面の開閉・検索語を切り替える",
        ),
        action(
            "set_paused",
            true,
            None,
            if paused {
                "画面読み取りを再開する（paused: false）"
            } else {
                "画面読み取りを一時停止する（paused: true）"
            },
        ),
        action(
            "select_choice",
            has_opponent,
            (!has_opponent).then_some("現在認識している対戦相手がいません"),
            "対戦相手の推定防衛と推奨攻め編成を選択してオーバーレイへ反映する",
        ),
        action(
            "clear_choice",
            has_choice,
            (!has_choice).then_some("現在選択中の防衛・攻め編成はありません"),
            "選択中の防衛・攻め編成を解除する",
        ),
        action("find_students", true, None, "生徒を名前の一部で検索する",),
        action(
            "list_formations",
            true,
            None,
            "登録済み編成の一覧を取得する",
        ),
        action(
            "register_formation",
            true,
            None,
            "攻めと防衛の編成を登録して実行中画面へ即時反映する",
        ),
        action(
            "edit_formation",
            registered_count > 0,
            (registered_count == 0).then_some("編集できる登録済み編成がありません"),
            "登録済み編成を編集して実行中画面へ即時反映する",
        ),
        action(
            "delete_formation",
            registered_count > 0,
            (registered_count == 0).then_some("削除できる登録済み編成がありません"),
            "登録済み編成を削除して実行中画面へ即時反映する",
        ),
        action("set_barred", true, None, "生徒の編成NGを設定または解除する",),
        action(
            "set_tier",
            true,
            None,
            "生徒のTier（S〜D）を設定または解除する",
        ),
        action(
            "set_theme",
            true,
            None,
            "ウィンドウのテーマ（system / light / dark）を切り替えて保存する",
        ),
    ])
}

impl Rio {
    /// Attaches a `UiCommandReceiver` to this `Rio` window so HTTP MCP tools execute safely
    /// on the GPUI UI thread and immediately re-render via `cx.notify()`.
    pub fn attach_ui_bridge(
        &mut self,
        receiver: UiCommandReceiver,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entity = cx.weak_entity();
        let mut rx = receiver.rx;
        let task = window.spawn(cx, async move |cx| {
            while let Some(request) = rx.next().await {
                let UiRequest { command, reply } = request;
                let outcome = entity.update_in(cx, |this, window, cx| {
                    this.handle_ui_command(command, window, cx)
                });
                match outcome {
                    Ok(result) => {
                        let _ = reply.send(result);
                    }
                    Err(_) => {
                        let _ = reply.send(Err(ui_unavailable_error()));
                        break;
                    }
                }
            }
        });
        self._ui_mcp = Some(task);
    }

    fn handle_ui_command(
        &mut self,
        command: UiCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value, Value> {
        match command {
            UiCommand::GetAppState => Ok(self.app_state_json(cx)),
            UiCommand::Navigate(args) => self.mcp_navigate(args, cx),
            UiCommand::SetPaused { paused } => Ok(self.mcp_set_paused(paused, cx)),
            UiCommand::SetTheme { theme } => self.mcp_set_theme(theme, window, cx),
            UiCommand::SelectChoice(args) => self.mcp_select_choice(args, cx),
            UiCommand::ClearChoice => Ok(self.mcp_clear_choice(cx)),
            UiCommand::ListFormations => self.mcp_list_formations(),
            UiCommand::RegisterFormation {
                attack,
                defense,
                source,
            } => self.mcp_register_formation(attack, defense, &source, cx),
            UiCommand::EditFormation(args) => self.mcp_edit_formation(args, cx),
            UiCommand::DeleteFormation { id } => self.mcp_delete_formation(id, cx),
            UiCommand::SetBarred {
                student_id,
                student_name,
                barred,
            } => self.mcp_set_barred(student_id, &student_name, barred, cx),
            UiCommand::SetTier {
                student_id,
                student_name,
                tier,
            } => self.mcp_set_tier(student_id, &student_name, tier, cx),
        }
    }

    fn page_json(&self) -> Value {
        let active_view = if self.settings_open {
            "settings".to_owned()
        } else {
            match self.tab {
                Tab::Match => "match".to_owned(),
                Tab::History => match self.history_sub {
                    HistorySub::Records => "history".to_owned(),
                    HistorySub::Defense => "history.defense".to_owned(),
                    HistorySub::Ranking => "history.ranking".to_owned(),
                },
                Tab::Register => format!("register.{}", self.sub.id()),
                Tab::External => format!("external.{}", self.external_sub.id()),
            }
        };
        json!({
            "tab": self.tab.id(),
            "sub_tab": self.sub.id(),
            "history_sub_tab": self.history_sub.id(),
            "external_sub_tab": self.external_sub.id(),
            "settings_open": self.settings_open,
            "active_view": active_view,
        })
    }

    fn search_state_json(&self, cx: &App) -> Value {
        let add_query = self.picking.query.read(cx).text();
        let tiers_query = self.ranking.query.read(cx).text();
        json!({
            "add": filter_json(add_query, &self.picking.filter),
            "tiers": filter_json(tiers_query, &self.ranking.filter),
        })
    }

    fn status_json(&self) -> Value {
        let (kind, detail) = status_label(&self.shown.status);
        let badge = view::status_view(&self.shown.status);
        let screen = match &self.shown.status {
            Status::Watching(screen) => screen_json(*screen),
            _ => screen_json(None),
        };
        json!({
            "kind": kind,
            "label": badge.label,
            "detail": detail,
            "paused": self.core.is_paused() || self.shown.status == Status::Paused,
            "screen": screen,
        })
    }

    fn compose_state_json(&self, cx: &App) -> Value {
        let [battles, wins, url] = self.told.typed(cx);
        let attack: Vec<Value> = (0..6)
            .map(|slot| self.draft.at(slot).map_or(Value::Null, student_json))
            .collect();
        let defense: Vec<Value> = (6..12)
            .map(|slot| self.draft.at(slot).map_or(Value::Null, student_json))
            .collect();
        json!({
            "editing_id": self.editing.as_ref().map(|editing| editing.id),
            "chosen_place": self.draft.chosen(),
            "attack": attack,
            "defense": defense,
            "battles": battles,
            "wins": wins,
            "url": url,
        })
    }

    fn app_state_json(&mut self, cx: &mut Context<Self>) -> Value {
        self.shown = self.core.snapshot_shared();
        let theme = Theme::get(cx);
        let effective_theme = if theme.dark { "dark" } else { "light" };
        let opponent = self.shown.opponent.as_ref();
        let chosen = self.core.chosen();
        let active_choice = match (opponent, chosen.as_ref()) {
            (Some(opp), Some(choice)) if choice.of(opp) => Some(choice),
            _ => None,
        };
        let registered_count = self
            .core
            .registered()
            .map_or_else(|_| self.registered.len(), |rows| rows.len());
        let paused = self.core.is_paused() || self.shown.status == Status::Paused;
        let barred_list: Vec<Value> = self
            .shown
            .barred
            .iter()
            .copied()
            .map(student_json)
            .collect();
        let tiers_list: Vec<Value> = self
            .shown
            .tiers
            .iter()
            .map(|&(id, tier)| {
                let mut entry = student_json(id);
                if let Some(obj) = entry.as_object_mut() {
                    obj.insert("tier".to_owned(), json!(tier.name()));
                }
                entry
            })
            .collect();
        json!({
            "window_open": true,
            "page": self.page_json(),
            "status": self.status_json(),
            "settings": {
                "theme": theme_to_str(self.settings.theme),
                "effective_theme": effective_theme,
                "overlay": self.settings.overlay,
                "database_path": self.core.places.database.display().to_string(),
                "settings_path": self.core.places.settings.display().to_string(),
            },
            "search": self.search_state_json(cx),
            "match": match_state_json(opponent, &self.shown.barred, active_choice),
            "counts": {
                "battles": self.shown.battles.len(),
                "registered_formations": registered_count,
                "barred_students": self.shown.barred.len(),
                "tiered_students": self.shown.tiers.len(),
            },
            "sorting": {
                "barred": barred_list,
                "tiers": tiers_list,
            },
            "compose": self.compose_state_json(cx),
            "ui_feedback": {
                "not_kept": self.not_kept,
                "toast": self.toast.as_ref().map(|s| s.as_ref()),
                "can_undo_delete": self.undo.is_some(),
                "menu_open": self.menu.is_some(),
                "update_state": self.update.as_ref().map(update_state_json),
            },
            "available_actions": available_actions_json(
                opponent.is_some(),
                active_choice.is_some(),
                registered_count,
                paused,
            ),
        })
    }

    fn mcp_navigate(&mut self, args: NavigateArgs, cx: &mut Context<Self>) -> Result<Value, Value> {
        let mut switched_page = false;
        if let Some(tab) = args.tab {
            self.tab = tab;
            switched_page = true;
        }
        if let Some(sub) = args.sub_tab {
            self.tab = Tab::Register;
            self.sub = sub;
            switched_page = true;
        }
        if let Some(hsub) = args.history_sub_tab {
            self.tab = Tab::History;
            self.history_sub = hsub;
            switched_page = true;
        }
        if let Some(esub) = args.external_sub_tab {
            self.tab = Tab::External;
            self.external_sub = esub;
            switched_page = true;
        }
        if let Some(open) = args.settings_open {
            self.settings_open = open;
            switched_page = true;
        } else if args.tab.is_some()
            || args.sub_tab.is_some()
            || args.history_sub_tab.is_some()
            || args.external_sub_tab.is_some()
        {
            self.settings_open = false;
        }

        if switched_page {
            self.menu = None;
            if !self.settings_open && self.tab == Tab::Register && self.sub == Sub::Edit {
                self.reload(cx);
            } else if !self.settings_open && self.tab == Tab::History {
                match self.history_sub {
                    HistorySub::Defense => self.reload_defense(cx),
                    HistorySub::Ranking => {
                        self.reload_ranking(cx);
                        self.reload_deduction(cx);
                    }
                    HistorySub::Records => self.reload_deduction(cx),
                }
            }
        }

        if let Some(query) = args.search {
            let target_sub = match args.search_target {
                Some(target) => target.as_sub(),
                None if self.sub == Sub::Tiers => Sub::Tiers,
                None => Sub::Add,
            };
            let input = self.finder(target_sub).query.clone();
            input.update(cx, |field, cx| field.set_text(&query, cx));
        }

        cx.notify();
        Ok(json!({
            "page": self.page_json(),
            "search": self.search_state_json(cx),
        }))
    }

    fn mcp_set_paused(&mut self, paused: bool, cx: &mut Context<Self>) -> Value {
        self.core.set_paused(paused);
        self.shown = self.core.snapshot_shared();
        cx.notify();
        json!({
            "paused": paused,
            "status": self.status_json(),
        })
    }

    fn mcp_set_theme(
        &mut self,
        theme: ThemeChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value, Value> {
        let previous = self.settings.theme;
        self.settings.theme = theme;
        if let Err(err) = self.settings.save(&self.core.places.settings) {
            self.settings.theme = previous;
            return Err(error_json(
                "save_failed",
                format!("テーマ設定を保存できません: {err}"),
            ));
        }
        self.apply_theme(window, cx);
        let effective = if Theme::get(cx).dark { "dark" } else { "light" };
        Ok(json!({
            "theme": theme_to_str(self.settings.theme),
            "effective_theme": effective,
        }))
    }

    fn mcp_select_choice(
        &mut self,
        args: SelectChoiceArgs,
        cx: &mut Context<Self>,
    ) -> Result<Value, Value> {
        self.shown = self.core.snapshot_shared();
        let Some(opponent) = self.shown.opponent.clone() else {
            return Err(error_json(
                "no_opponent",
                "現在認識している対戦相手がいないため編成を選択できません",
            ));
        };
        let held = opponent.held.as_deref();
        let barred = &self.shown.barred;

        let (rest, matched_likely_idx) = match args.defense {
            DefenseSpec::LikelyIndex(idx) => {
                let Some(likely) = opponent.counsel.likely.get(idx) else {
                    return Err(error_json(
                        "invalid_likely_index",
                        format!(
                            "likely_index {idx} は範囲外です（現在の防衛候補数: {}）",
                            opponent.counsel.likely.len()
                        ),
                    ));
                };
                (likely.rest, Some(idx))
            }
            DefenseSpec::Rest(rest) => {
                if rest.contains(&opponent.front.first) {
                    return Err(error_json(
                        "duplicate_student",
                        "rest に相手の D1 と同じ生徒が含まれています",
                    ));
                }
                let matched = opponent
                    .counsel
                    .likely
                    .iter()
                    .position(|entry| entry.rest == rest);
                (rest, matched)
            }
        };

        let attack = match args.attack {
            AttackSpec::None => None,
            AttackSpec::Index(idx) => {
                let Some(likely_idx) = matched_likely_idx else {
                    return Err(error_json(
                        "no_matching_likely",
                        "指定した rest に一致する防衛候補がないため attack_index を解決できません",
                    ));
                };
                let likely = &opponent.counsel.likely[likely_idx];
                let offered = view::offered(&likely.attacks, held, barred);
                let Some((tried, aside)) = offered.get(idx) else {
                    return Err(error_json(
                        "invalid_attack_index",
                        format!(
                            "attack_index {idx} は範囲外です（この防衛候補の攻撃候補数: {}）",
                            offered.len()
                        ),
                    ));
                };
                if *aside {
                    let excluded: Vec<Value> = tried
                        .attack
                        .into_iter()
                        .filter_map(|id| {
                            let out = view::out(id, held, barred);
                            out.any().then(|| {
                                json!({
                                    "student": student_json(id),
                                    "reasons": view::reasons(out),
                                })
                            })
                        })
                        .collect();
                    return Err(json!({
                        "error": "attack_set_aside",
                        "message": "この攻撃候補には出せない生徒（未所持または編成NG）が含まれているため選択できません",
                        "excluded_students": excluded,
                    }));
                }
                Some(tried.attack)
            }
            AttackSpec::Team(team) => {
                let excluded: Vec<Value> = team
                    .into_iter()
                    .filter_map(|id| {
                        let out = view::out(id, held, barred);
                        out.any().then(|| {
                            json!({
                                "student": student_json(id),
                                "reasons": view::reasons(out),
                            })
                        })
                    })
                    .collect();
                if !excluded.is_empty() {
                    return Err(json!({
                        "error": "attack_set_aside",
                        "message": "指定した攻撃編成に出せない生徒（未所持または編成NG）が含まれています",
                        "excluded_students": excluded,
                    }));
                }
                Some(team)
            }
        };

        let choice = Choice {
            front: opponent.front,
            name: opponent.name.clone(),
            rest,
            attack,
        };
        self.choose(Some(choice.clone()), cx);
        Ok(json!({
            "choice": choice_json(Some(&opponent), &self.shown.barred, &choice),
        }))
    }

    fn mcp_clear_choice(&mut self, cx: &mut Context<Self>) -> Value {
        let had_choice = self.core.chosen().is_some();
        self.choose(None, cx);
        json!({
            "cleared": true,
            "had_choice": had_choice,
            "choice": Value::Null,
        })
    }

    fn mcp_list_formations(&self) -> Result<Value, Value> {
        let roster = crate::cached_students();
        let kept = self
            .core
            .registered()
            .map_err(|err| error_json("storage_error", err))?;
        let formations: Vec<Value> = kept
            .iter()
            .map(|registered| format_formation(roster, registered))
            .collect();
        Ok(json!({ "formations": formations }))
    }

    fn mcp_register_formation(
        &mut self,
        attack: [i64; 6],
        defense: [i64; 6],
        source: &Source,
        cx: &mut Context<Self>,
    ) -> Result<Value, Value> {
        let (id, new) = self
            .core
            .register_with_id(attack, defense, source)
            .map_err(|err| error_json("storage_error", err))?;
        self.not_kept = None;
        self.shown = self.core.snapshot_shared();
        self.reload(cx);
        if new {
            Ok(json!({ "id": id, "new": true }))
        } else {
            Ok(json!({
                "id": id,
                "new": false,
                "note": "同じ攻めと防衛は登録済みです。戦績や URL を変えるには edit_formation を使います。",
            }))
        }
    }

    fn mcp_edit_formation(
        &mut self,
        args: EditFormationArgs,
        cx: &mut Context<Self>,
    ) -> Result<Value, Value> {
        let roster = crate::cached_students();
        let gone = || error_json("not_found", format!("ID {} の登録はありません", args.id));
        let was = self
            .core
            .registration(args.id)
            .map_err(|err| error_json("storage_error", err))?
            .ok_or_else(gone)?;
        let attack = args.attack.unwrap_or(was.attack);
        let defense = args.defense.unwrap_or(was.defense);
        let source = Source {
            reported: args.reported.unwrap_or(was.source.reported),
            url: args.url.unwrap_or(was.source.url),
        };
        match self
            .core
            .amend(args.id, attack, defense, &source)
            .map_err(|err| error_json("storage_error", err))?
        {
            Amended::Done => {
                self.not_kept = None;
                self.shown = self.core.snapshot_shared();
                self.reload(cx);
                let now = self
                    .core
                    .registration(args.id)
                    .map_err(|err| error_json("storage_error", err))?
                    .ok_or_else(gone)?;
                Ok(json!({ "formation": format_formation(roster, &now) }))
            }
            Amended::Gone => Err(gone()),
            Amended::Taken(other) => Err(error_json(
                "duplicate_formation",
                format!("同じ攻めと防衛の登録がもうあります（ID {other}）"),
            )),
        }
    }

    fn mcp_delete_formation(&mut self, id: i64, cx: &mut Context<Self>) -> Result<Value, Value> {
        let roster = crate::cached_students();
        let gone = || error_json("not_found", format!("ID {id} の登録はありません"));
        let was = self
            .core
            .forget(id)
            .map_err(|err| error_json("storage_error", err))?
            .ok_or_else(gone)?;
        self.not_kept = None;
        if self
            .editing
            .as_ref()
            .is_some_and(|editing| editing.id == was.id)
        {
            self.leave_editing(cx);
        }
        self.shown = self.core.snapshot_shared();
        self.reload(cx);
        Ok(json!({ "deleted": format_formation(roster, &was) }))
    }

    fn mcp_set_barred(
        &mut self,
        student_id: i64,
        student_name: &str,
        barred: bool,
        cx: &mut Context<Self>,
    ) -> Result<Value, Value> {
        let had_attack_before = self
            .core
            .chosen()
            .and_then(|choice| choice.attack)
            .is_some();
        self.core
            .bar(student_id, barred)
            .map_err(|err| error_json("storage_error", err))?;
        let has_attack_after = self
            .core
            .chosen()
            .and_then(|choice| choice.attack)
            .is_some();
        self.menu = None;
        self.not_kept = None;
        self.shown = self.core.snapshot_shared();
        cx.notify();
        Ok(json!({
            "student": { "id": student_id, "name": student_name },
            "barred": barred,
            "choice_attack_cleared": had_attack_before && !has_attack_after,
        }))
    }

    fn mcp_set_tier(
        &mut self,
        student_id: i64,
        student_name: &str,
        tier: Option<Tier>,
        cx: &mut Context<Self>,
    ) -> Result<Value, Value> {
        self.core
            .rank(student_id, tier)
            .map_err(|err| error_json("storage_error", err))?;
        self.not_kept = None;
        self.shown = self.core.snapshot_shared();
        cx.notify();
        Ok(json!({
            "student": { "id": student_id, "name": student_name },
            "tier": tier.map(Tier::name),
        }))
    }
}

/// Parsed outcome of a `UiTools` call before dispatching across `UiBridge`.
enum ParsedCall {
    Immediate(ToolOutput),
    Dispatch(UiCommand),
}

/// MCP `ToolProvider` exposing Rio's running UI state and live control commands over HTTP MCP.
pub struct UiTools {
    bridge: UiBridge,
}

impl UiTools {
    pub fn new(bridge: UiBridge) -> Self {
        Self { bridge }
    }

    fn dispatch(&self, command: UiCommand) -> ToolOutput {
        match self.bridge.execute(command) {
            Ok(value) => ToolOutput::json(value),
            Err(error) => ToolOutput::error_json(error),
        }
    }

    fn parse_call(name: &str, arguments: &Map<String, Value>) -> Option<ParsedCall> {
        match name {
            "get_app_state" => Some(ParsedCall::Dispatch(UiCommand::GetAppState)),
            "navigate" => Some(match parse_navigate_args(arguments) {
                Ok(parsed) => ParsedCall::Dispatch(UiCommand::Navigate(parsed)),
                Err(err) => ParsedCall::Immediate(ToolOutput::error_json(err.to_http_value())),
            }),
            "set_paused" => Some(match arguments.get("paused").and_then(Value::as_bool) {
                Some(paused) => ParsedCall::Dispatch(UiCommand::SetPaused { paused }),
                None => ParsedCall::Immediate(ToolOutput::error_json(error_json(
                    "invalid_arguments",
                    "paused は真偽値（true / false）で指定してください",
                ))),
            }),
            "set_theme" => Some(
                match arguments
                    .get("theme")
                    .and_then(Value::as_str)
                    .and_then(parse_theme)
                {
                    Some(theme) => ParsedCall::Dispatch(UiCommand::SetTheme { theme }),
                    None => ParsedCall::Immediate(ToolOutput::error_json(error_json(
                        "invalid_theme",
                        "theme は \"system\" / \"light\" / \"dark\" のいずれかを指定してください",
                    ))),
                },
            ),
            "select_choice" => Some(
                match parse_select_choice_args(crate::cached_students(), arguments) {
                    Ok(parsed) => ParsedCall::Dispatch(UiCommand::SelectChoice(parsed)),
                    Err(err) => ParsedCall::Immediate(ToolOutput::error_json(err.to_http_value())),
                },
            ),
            "clear_choice" => Some(ParsedCall::Dispatch(UiCommand::ClearChoice)),
            "find_students" => Some(ParsedCall::Immediate(
                match find_students_json(crate::cached_students(), arguments) {
                    Ok(value) => ToolOutput::json(value),
                    Err(err) => ToolOutput::error_json(err.to_http_value()),
                },
            )),
            "list_formations" => Some(ParsedCall::Dispatch(UiCommand::ListFormations)),
            "register_formation" => Some(Self::parse_register_formation(arguments)),
            "edit_formation" => Some(
                match parse_edit_formation_args(crate::cached_students(), arguments) {
                    Ok(parsed) => ParsedCall::Dispatch(UiCommand::EditFormation(parsed)),
                    Err(err) => ParsedCall::Immediate(ToolOutput::error_json(err.to_http_value())),
                },
            ),
            "delete_formation" => Some(match parse_id(arguments) {
                Ok(id) => ParsedCall::Dispatch(UiCommand::DeleteFormation { id }),
                Err(err) => ParsedCall::Immediate(ToolOutput::error_json(err.to_http_value())),
            }),
            "set_barred" => Some(Self::parse_set_barred(arguments)),
            "set_tier" => Some(Self::parse_set_tier(arguments)),
            _ => None,
        }
    }

    fn parse_register_formation(args: &Map<String, Value>) -> ParsedCall {
        let roster = crate::cached_students();
        let attack = match resolve_team(roster, args, ("attack", "攻め", 'A')) {
            Ok(team) => team,
            Err(err) => return ParsedCall::Immediate(ToolOutput::error_json(err.to_http_value())),
        };
        let defense = match resolve_team(roster, args, ("defense", "防衛", 'D')) {
            Ok(team) => team,
            Err(err) => return ParsedCall::Immediate(ToolOutput::error_json(err.to_http_value())),
        };
        let reported = match parse_reported(args) {
            Ok(val) => val.flatten(),
            Err(err) => return ParsedCall::Immediate(ToolOutput::error_json(err.to_http_value())),
        };
        let url = match parse_page(args) {
            Ok(val) => val.flatten(),
            Err(err) => return ParsedCall::Immediate(ToolOutput::error_json(err.to_http_value())),
        };
        ParsedCall::Dispatch(UiCommand::RegisterFormation {
            attack,
            defense,
            source: Source { reported, url },
        })
    }

    fn parse_set_barred(args: &Map<String, Value>) -> ParsedCall {
        let roster = crate::cached_students();
        let Some(student_raw) = args.get("student") else {
            return ParsedCall::Immediate(ToolOutput::error_json(error_json(
                "invalid_student",
                "student は生徒の名前または SchaleDB ID で指定してください",
            )));
        };
        let student = match resolve_student(roster, student_raw) {
            Ok(s) => s,
            Err(err) => return ParsedCall::Immediate(ToolOutput::error_json(err.to_http_value())),
        };
        let Some(barred) = args.get("barred").and_then(Value::as_bool) else {
            return ParsedCall::Immediate(ToolOutput::error_json(error_json(
                "invalid_arguments",
                "barred は真偽値（true / false）で指定してください",
            )));
        };
        ParsedCall::Dispatch(UiCommand::SetBarred {
            student_id: student.id,
            student_name: student.name.clone(),
            barred,
        })
    }

    fn parse_set_tier(args: &Map<String, Value>) -> ParsedCall {
        let roster = crate::cached_students();
        let Some(student_raw) = args.get("student") else {
            return ParsedCall::Immediate(ToolOutput::error_json(error_json(
                "invalid_student",
                "student は生徒の名前または SchaleDB ID で指定してください",
            )));
        };
        let student = match resolve_student(roster, student_raw) {
            Ok(s) => s,
            Err(err) => return ParsedCall::Immediate(ToolOutput::error_json(err.to_http_value())),
        };
        let tier = match args.get("tier") {
            Some(Value::Null) => None,
            Some(Value::String(s)) => match parse_tier_str(s) {
                Some(tier) => Some(tier),
                None => {
                    return ParsedCall::Immediate(ToolOutput::error_json(error_json(
                        "invalid_tier",
                        "tier は \"S\" / \"A\" / \"B\" / \"C\" / \"D\" または null で指定してください",
                    )));
                }
            },
            _ => {
                return ParsedCall::Immediate(ToolOutput::error_json(error_json(
                    "invalid_tier",
                    "tier は \"S\" / \"A\" / \"B\" / \"C\" / \"D\" または null で指定してください",
                )));
            }
        };
        ParsedCall::Dispatch(UiCommand::SetTier {
            student_id: student.id,
            student_name: student.name.clone(),
            tier,
        })
    }
}

impl ToolProvider for UiTools {
    fn list_tools(&self) -> Vec<Value> {
        let student = json!({
            "type": ["string", "integer"],
            "description": "生徒の名前（例: ホシノ（水着））か、SchaleDB の ID（例: 10045）",
        });
        let mut tools = vec![
            json!({
                "name": "get_app_state",
                "description": "実行中の Rio ウィンドウの現在画面（タブ・サブタブ・設定開閉）、検索語・フィルタ、一時停止・読み取り状態、選択中の防衛・攻め編成、エラー・トースト、設定値、および現在実行可能な操作一覧（available_actions）を構造化 JSON で返す。",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                },
            }),
            json!({
                "name": "navigate",
                "description": "実行中の Rio ウィンドウのタブ・サブタブ・設定画面の開閉・検索語を切り替えて即時反映する。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "tab": {
                            "type": "string",
                            "enum": ["match", "history", "register", "external"],
                            "description": "切り替えるタブ",
                        },
                        "sub_tab": {
                            "type": "string",
                            "enum": ["add", "edit", "tiers"],
                            "description": "編成登録タブ内のサブタブ（指定時は自動的に register タブを開く）",
                        },
                        "history_sub_tab": {
                            "type": "string",
                            "enum": ["records", "defense", "ranking"],
                            "description": "履歴タブ内のサブタブ（指定時は自動的に history タブを開く）",
                        },
                        "external_sub_tab": {
                            "type": "string",
                            "enum": ["import", "dictionary"],
                            "description": "外部編成タブ内のサブタブ（指定時は自動的に external タブを開く）",
                        },
                        "settings_open": {
                            "type": "boolean",
                            "description": "設定画面を開く（true）または閉じる（false）",
                        },
                        "search": {
                            "type": "string",
                            "description": "生徒検索欄へ設定する検索語",
                        },
                        "search_target": {
                            "type": "string",
                            "enum": ["add", "tiers"],
                            "description": "search の反映先（省略時は現在のサブタブに応じて自動選択）",
                        },
                    },
                },
            }),
            json!({
                "name": "set_paused",
                "description": "ブルーアーカイブ画面の読み取りを一時停止（true）または再開（false）し、ウィンドウとライブ状態へ即時反映する。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "paused": {
                            "type": "boolean",
                            "description": "true で一時停止、false で再開",
                        },
                    },
                    "required": ["paused"],
                },
            }),
            json!({
                "name": "set_theme",
                "description": "Rio ウィンドウのテーマを \"system\" / \"light\" / \"dark\" へ切り替えて即時反映し、設定ファイルへ保存する。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "theme": {
                            "type": "string",
                            "enum": ["system", "light", "dark"],
                            "description": "適用するテーマ",
                        },
                    },
                    "required": ["theme"],
                },
            }),
            json!({
                "name": "select_choice",
                "description": "現在認識している対戦相手に対し、推定防衛（likely_index または rest）と任意の推奨攻め編成（attack_index または attack）を選択し、ウィンドウとオーバーレイへ即時反映する。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "likely_index": {
                            "type": "integer",
                            "minimum": 0,
                            "description": "get_app_state の match.opponent.likely における 0 始まりの防衛候補インデックス",
                        },
                        "rest": {
                            "type": "array",
                            "minItems": 3,
                            "maxItems": 3,
                            "items": student,
                            "description": "D2〜D4 のストライカー 3 人（名前または ID）。likely_index の代わりに直接指定する場合に使う",
                        },
                        "attack_index": {
                            "type": "integer",
                            "minimum": 0,
                            "description": "選択した防衛候補の attacks における 0 始まりの攻め候補インデックス",
                        },
                        "attack": {
                            "type": "array",
                            "minItems": 6,
                            "maxItems": 6,
                            "items": student,
                            "description": "攻めの 6 人（ストライカー 4 人 A1〜A4、スペシャル 2 人の順）。attack_index の代わりに直接指定する場合に使う",
                        },
                    },
                },
            }),
            json!({
                "name": "clear_choice",
                "description": "現在選択中の推定防衛・攻め編成を解除し、ウィンドウとオーバーレイへ即時反映する。",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                },
            }),
            json!({
                "name": "set_barred",
                "description": "生徒の編成NGを設定（true）または解除（false）し、DB 保存および実行中ウィンドウへ即時反映する。編成NGにした生徒が選択中の攻撃に含まれる場合は攻撃選択も解除される。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "student": student,
                        "barred": {
                            "type": "boolean",
                            "description": "true で編成NGに設定、false で解除",
                        },
                    },
                    "required": ["student", "barred"],
                },
            }),
            json!({
                "name": "set_tier",
                "description": "生徒のTier（\"S\" / \"A\" / \"B\" / \"C\" / \"D\"）を設定、または null で解除し、DB 保存および実行中ウィンドウへ即時反映する。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "student": student,
                        "tier": {
                            "type": ["string", "null"],
                            "enum": ["S", "A", "B", "C", "D", null],
                            "description": "設定する Tier（S〜D）、または null で解除",
                        },
                    },
                    "required": ["student", "tier"],
                },
            }),
        ];
        tools.extend(formation_tool_schemas());
        tools
    }

    fn call_tool(&self, name: &str, arguments: &Map<String, Value>) -> Option<ToolOutput> {
        match Self::parse_call(name, arguments)? {
            ParsedCall::Immediate(output) => Some(output),
            ParsedCall::Dispatch(command) => Some(self.dispatch(command)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::{SocketAddr, TcpStream},
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        thread,
        time::Duration,
    };

    use futures::{StreamExt as _, channel::mpsc};
    use gpui::{Entity, TestAppContext, VisualTestContext, px, size};
    use serde_json::{Map, Value, json};

    use super::{ParsedCall, UiBridge, UiCommand, UiRequest, UiTools};
    use crate::{
        app::{Core, Places},
        history::Plate,
        http_mcp::{LiveTools, McpRouter, PortConfig, ToolProvider, start},
        live::LiveState,
        opponent::Front,
        settings::{Settings, ThemeChoice},
        store::{Counsel, Ground, Likely, Store, Tried},
        tier::Tier,
        ui::{Rio, Sub, Tab, bind_keys, theme::Theme},
        watch::{Opponent, Screen, Status},
    };

    fn test_places(tag: &str) -> Places {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rio-ui-mcp-test-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Places {
            database: dir.join("rio.db"),
            settings: dir.join("settings.json"),
        }
    }

    fn post_json_rpc(addr: SocketAddr, body: &Value) -> Value {
        let payload = body.to_string();
        let req = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            addr.port(),
            payload.len(),
            payload
        );
        let mut stream = TcpStream::connect(addr).expect("connect to local HTTP MCP server");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set read timeout");
        stream.write_all(req.as_bytes()).expect("write request");
        stream.flush().expect("flush request");
        let mut raw = String::new();
        stream.read_to_string(&mut raw).expect("read response");
        let (_, body) = raw
            .split_once("\r\n\r\n")
            .expect("HTTP response header/body split");
        serde_json::from_str(body).expect("valid JSON-RPC response")
    }

    /// Executes a `UiTools` call deterministically on the GPUI test thread through the exact
    /// same `UiTools::parse_call` -> `UiBridge::send_command` -> `window.spawn` -> `Rio` pipeline.
    fn gpui_call_tool(
        vcx: &mut VisualTestContext,
        bridge: &UiBridge,
        name: &str,
        arguments: Value,
    ) -> (bool, Value) {
        let map = arguments.as_object().cloned().unwrap_or_else(Map::new);
        let output = match UiTools::parse_call(name, &map).expect("known UI tool") {
            ParsedCall::Immediate(output) => output,
            ParsedCall::Dispatch(command) => match bridge.send_command(command) {
                Ok(reply_rx) => {
                    vcx.run_until_parked();
                    match bridge.recv_reply(reply_rx) {
                        Ok(value) => crate::http_mcp::ToolOutput::json(value),
                        Err(error) => crate::http_mcp::ToolOutput::error_json(error),
                    }
                }
                Err(error) => crate::http_mcp::ToolOutput::error_json(error),
            },
        };
        let text = output.content[0]["text"]
            .as_str()
            .expect("JSON text content");
        (
            output.is_error,
            serde_json::from_str(text).expect("tool JSON"),
        )
    }

    fn call_direct(tools: &UiTools, name: &str, args: Value) -> (bool, Value) {
        let map = args.as_object().cloned().unwrap_or_else(Map::new);
        let output = tools.call_tool(name, &map).expect("known tool");
        let text = output.content[0]["text"].as_str().expect("text content");
        (output.is_error, serde_json::from_str(text).expect("json"))
    }

    fn open_with_ui_bridge<'a>(
        cx: &'a mut TestAppContext,
        tag: &str,
    ) -> (Entity<Rio>, Arc<Core>, UiBridge, &'a mut VisualTestContext) {
        cx.update(|cx| {
            cx.set_global(Theme::sumi());
            bind_keys(cx);
        });
        let (changed, changes) = mpsc::unbounded();
        let core = Arc::new(Core::new(test_places(tag), changed));
        let (bridge, receiver) = UiBridge::new();
        let shown = core.clone();
        let mut rx_slot = Some(receiver);
        let (rio, vcx) = cx.add_window_view(move |window, cx| {
            let mut view = Rio::new(shown, changes, Settings::default(), window, cx);
            if let Some(rx) = rx_slot.take() {
                view.attach_ui_bridge(rx, window, cx);
            }
            view
        });
        vcx.simulate_resize(size(px(720.), px(820.)));
        vcx.run_until_parked();
        (rio, core, bridge, vcx)
    }

    #[test]
    fn ui_bridge_returns_unavailable_when_disconnected_or_closed_and_times_out_when_stalled() {
        let disconnected = UiBridge::disconnected();
        let err = disconnected.execute(UiCommand::GetAppState).unwrap_err();
        assert_eq!(err["error"], "ui_unavailable");

        let (bridge, receiver) = UiBridge::new();
        drop(receiver);
        let err = bridge.execute(UiCommand::GetAppState).unwrap_err();
        assert_eq!(err["error"], "ui_unavailable");

        let (bridge, _receiver) = UiBridge::new();
        bridge.close();
        let err = bridge.execute(UiCommand::GetAppState).unwrap_err();
        assert_eq!(err["error"], "ui_unavailable");

        let (bridge, _stalled_receiver) = UiBridge::new();
        let fast = bridge.with_timeout(Duration::from_millis(50));
        let err = fast.execute(UiCommand::GetAppState).unwrap_err();
        assert_eq!(err["error"], "ui_timeout");
    }

    #[test]
    fn ui_tools_lists_expected_tools_and_rejects_invalid_arguments() {
        let tools = UiTools::new(UiBridge::disconnected());
        let listed = tools.list_tools();
        let names: Vec<&str> = listed
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        for expected in [
            "get_app_state",
            "navigate",
            "set_paused",
            "set_theme",
            "select_choice",
            "clear_choice",
            "set_barred",
            "set_tier",
            "find_students",
            "list_formations",
            "register_formation",
            "edit_formation",
            "delete_formation",
        ] {
            assert!(names.contains(&expected), "missing tool {expected}");
        }

        // Pure search works directly without requiring a live window.
        let (is_err, found) = call_direct(&tools, "find_students", json!({ "name": "ほしの" }));
        assert!(!is_err, "{found}");
        assert!(found["students"].as_array().unwrap().len() >= 4);

        // Navigate argument validation.
        for bad in [
            json!({}),
            json!({ "tab": "unknown" }),
            json!({ "sub_tab": "unknown" }),
            json!({ "tab": "history", "sub_tab": "add" }),
            json!({ "settings_open": "yes" }),
            json!({ "search": 123 }),
            json!({ "search": "a", "search_target": "history" }),
        ] {
            let (is_err, body) = call_direct(&tools, "navigate", bad.clone());
            assert!(is_err, "navigate should reject {bad}: {body}");
            assert!(body["error"].is_string(), "{body}");
        }

        // set_paused and set_theme validation.
        let (is_err, body) = call_direct(&tools, "set_paused", json!({ "paused": "true" }));
        assert!(is_err && body["error"] == "invalid_arguments", "{body}");
        let (is_err, body) = call_direct(&tools, "set_theme", json!({ "theme": "sepia" }));
        assert!(is_err && body["error"] == "invalid_theme", "{body}");

        // select_choice validation (missing, conflicting, unknown/ambiguous student, wrong squad).
        for (bad, expected_code) in [
            (json!({}), "invalid_arguments"),
            (
                json!({ "likely_index": 0, "rest": [10037, 10062, 10006] }),
                "invalid_arguments",
            ),
            (
                json!({
                    "likely_index": 0,
                    "attack_index": 0,
                    "attack": [10005, 10037, 10059, 10006, 20016, 20008]
                }),
                "invalid_arguments",
            ),
            (json!({ "rest": [99999, 10037, 10006] }), "unknown_student"),
            (
                json!({ "rest": ["ホシノ（臨戦）", 10037, 10006] }),
                "ambiguous_student",
            ),
            (
                json!({ "rest": [20016, 10037, 10006] }),
                "invalid_squad_slot",
            ),
            (
                json!({ "rest": [10037, 10037, 10006] }),
                "duplicate_student",
            ),
        ] {
            let (is_err, body) = call_direct(&tools, "select_choice", bad.clone());
            assert!(is_err, "select_choice should reject {bad}: {body}");
            assert_eq!(body["error"], expected_code, "{bad} -> {body}");
        }

        // set_barred / set_tier validation.
        let (is_err, body) = call_direct(
            &tools,
            "set_barred",
            json!({ "student": 99999, "barred": true }),
        );
        assert!(is_err && body["error"] == "unknown_student", "{body}");
        let (is_err, body) = call_direct(
            &tools,
            "set_tier",
            json!({ "student": 10005, "tier": "SS" }),
        );
        assert!(is_err && body["error"] == "invalid_tier", "{body}");
        let (is_err, body) = call_direct(&tools, "set_tier", json!({ "student": 10005 }));
        assert!(is_err && body["error"] == "invalid_tier", "{body}");
    }

    #[test]
    fn http_mcp_e2e_routes_live_and_ui_tools_over_real_tcp_and_handles_close() {
        let live = LiveState::new();
        let (bridge, mut receiver) = UiBridge::new();
        let router = Arc::new(
            McpRouter::new()
                .with_provider(Arc::new(LiveTools::new(live)))
                .with_provider(Arc::new(UiTools::new(bridge.clone()))),
        );
        let mut server = start(PortConfig::Port(0), router)
            .expect("bind ephemeral port")
            .expect("server handle");
        let addr = server.addr();

        // Simulated UI worker thread echoing commands back over the bridge.
        let worker = thread::spawn(move || {
            futures::executor::block_on(async move {
                while let Some(UiRequest { command, reply }) = receiver.rx.next().await {
                    let response = match command {
                        UiCommand::GetAppState => Ok(json!({
                            "window_open": true,
                            "page": { "tab": "match", "sub_tab": "add", "settings_open": false },
                        })),
                        UiCommand::Navigate(args) => Ok(json!({
                            "tab": args.tab.map(Tab::id),
                            "settings_open": args.settings_open,
                        })),
                        _ => Ok(json!({ "ok": true })),
                    };
                    let _ = reply.send(response);
                }
            });
        });

        // tools/list merges LiveTools + UiTools (15 tools total).
        let listed = post_json_rpc(
            addr,
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }),
        );
        let tool_names: Vec<&str> = listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(tool_names.len(), 15, "{tool_names:?}");
        assert!(tool_names.contains(&"get_game_state"));
        assert!(tool_names.contains(&"capture_screenshot"));
        assert!(tool_names.contains(&"get_app_state"));
        assert!(tool_names.contains(&"navigate"));
        assert!(tool_names.contains(&"select_choice"));

        // LiveTools still works alongside UiTools.
        let game = post_json_rpc(
            addr,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "get_game_state", "arguments": {} },
            }),
        );
        assert_eq!(game["result"]["isError"], false);

        // UiTools dispatches across the bridge over real HTTP.
        let app = post_json_rpc(
            addr,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "get_app_state", "arguments": {} },
            }),
        );
        assert_eq!(app["result"]["isError"], false);
        let app_body: Value =
            serde_json::from_str(app["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(app_body["window_open"], true);

        let nav = post_json_rpc(
            addr,
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": { "name": "navigate", "arguments": { "tab": "history" } },
            }),
        );
        assert_eq!(nav["result"]["isError"], false);
        let nav_body: Value =
            serde_json::from_str(nav["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(nav_body["tab"], "history");

        // Closing the bridge shuts down the worker cleanly and returns ui_unavailable immediately.
        bridge.close();
        worker.join().expect("worker exited cleanly");
        let closed = post_json_rpc(
            addr,
            &json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": { "name": "get_app_state", "arguments": {} },
            }),
        );
        assert_eq!(closed["result"]["isError"], true);
        let closed_body: Value =
            serde_json::from_str(closed["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(closed_body["error"], "ui_unavailable");

        server.stop();
    }

    #[gpui::test]
    fn gpui_ui_mcp_app_state_navigation_pause_theme_and_window_close(cx: &mut TestAppContext) {
        let (rio, core, bridge, vcx) = open_with_ui_bridge(cx, "nav");

        // Initial app state.
        let (is_err, state) = gpui_call_tool(vcx, &bridge, "get_app_state", json!({}));
        assert!(!is_err, "{state}");
        assert_eq!(state["window_open"], true);
        assert_eq!(state["page"]["tab"], "match");
        assert_eq!(state["page"]["sub_tab"], "add");
        assert_eq!(state["page"]["settings_open"], false);
        assert_eq!(state["page"]["active_view"], "match");
        assert_eq!(state["status"]["paused"], false);
        assert_eq!(state["match"]["has_opponent"], false);
        let actions = state["available_actions"].as_array().unwrap();
        let action = |tool: &str| {
            actions
                .iter()
                .find(|a| a["tool"] == tool)
                .unwrap_or_else(|| panic!("missing action {tool}"))
        };
        assert_eq!(action("navigate")["enabled"], true);
        assert_eq!(action("select_choice")["enabled"], false);
        assert_eq!(action("clear_choice")["enabled"], false);
        assert_eq!(action("edit_formation")["enabled"], false);

        // Navigate across tabs, sub-tabs, search query, and settings.
        let (is_err, nav) = gpui_call_tool(vcx, &bridge, "navigate", json!({ "tab": "history" }));
        assert!(!is_err, "{nav}");
        assert_eq!(nav["page"]["active_view"], "history");
        rio.read_with(vcx, |this, _| {
            assert_eq!(this.tab, Tab::History);
            assert!(!this.settings_open);
        });

        let (is_err, nav) = gpui_call_tool(
            vcx,
            &bridge,
            "navigate",
            json!({ "sub_tab": "tiers", "search": "ほしの" }),
        );
        assert!(!is_err, "{nav}");
        assert_eq!(nav["page"]["tab"], "register");
        assert_eq!(nav["page"]["sub_tab"], "tiers");
        assert_eq!(nav["page"]["active_view"], "register.tiers");
        assert_eq!(nav["search"]["tiers"]["query"], "ほしの");
        rio.read_with(vcx, |this, cx| {
            assert_eq!(this.tab, Tab::Register);
            assert_eq!(this.sub, Sub::Tiers);
            assert_eq!(this.ranking.query.read(cx).text(), "ほしの");
        });

        let (is_err, nav) =
            gpui_call_tool(vcx, &bridge, "navigate", json!({ "settings_open": true }));
        assert!(!is_err, "{nav}");
        assert_eq!(nav["page"]["settings_open"], true);
        assert_eq!(nav["page"]["active_view"], "settings");

        // Pause and resume reflect immediately on both UI and LiveState (get_game_state).
        let (is_err, paused) =
            gpui_call_tool(vcx, &bridge, "set_paused", json!({ "paused": true }));
        assert!(!is_err, "{paused}");
        assert_eq!(paused["paused"], true);
        assert_eq!(paused["status"]["kind"], "paused");
        assert!(core.is_paused());
        let live_state = core.live().state_json();
        assert_eq!(live_state["paused"], true);
        assert_eq!(live_state["status"], "paused");

        let (is_err, resumed) =
            gpui_call_tool(vcx, &bridge, "set_paused", json!({ "paused": false }));
        assert!(!is_err, "{resumed}");
        assert_eq!(resumed["paused"], false);
        assert!(!core.is_paused());

        // Theme switching reflects immediately in GPUI global Theme and persists to settings.json.
        let (is_err, light) =
            gpui_call_tool(vcx, &bridge, "set_theme", json!({ "theme": "light" }));
        assert!(!is_err, "{light}");
        assert_eq!(light["theme"], "light");
        assert_eq!(light["effective_theme"], "light");
        vcx.read(|cx| assert!(!Theme::get(cx).dark));
        assert_eq!(
            Settings::load(&core.places.settings).theme,
            ThemeChoice::Light
        );

        let (is_err, dark) = gpui_call_tool(vcx, &bridge, "set_theme", json!({ "theme": "dark" }));
        assert!(!is_err, "{dark}");
        assert_eq!(dark["theme"], "dark");
        assert_eq!(dark["effective_theme"], "dark");
        vcx.read(|cx| assert!(Theme::get(cx).dark));
        assert_eq!(
            Settings::load(&core.places.settings).theme,
            ThemeChoice::Dark
        );

        let (is_err, sys) = gpui_call_tool(vcx, &bridge, "set_theme", json!({ "theme": "system" }));
        assert!(!is_err, "{sys}");
        assert_eq!(sys["theme"], "system");
        assert_eq!(
            Settings::load(&core.places.settings).theme,
            ThemeChoice::Auto
        );

        // Closing the window drops Rio's bridge task so subsequent calls return ui_unavailable immediately.
        vcx.update(|window, _| window.remove_window());
        vcx.run_until_parked();
        let (is_err, after_close) = gpui_call_tool(vcx, &bridge, "get_app_state", json!({}));
        assert!(is_err, "closed window must return isError: true");
        assert_eq!(after_close["error"], "ui_unavailable");

        let _ = std::fs::remove_dir_all(core.places.database.parent().unwrap());
    }

    #[gpui::test]
    fn gpui_ui_mcp_choice_formations_barred_and_tier_live_sync(cx: &mut TestAppContext) {
        let (rio, core, bridge, vcx) = open_with_ui_bridge(cx, "ops");

        // Without an opponent, select_choice is rejected with no_opponent.
        let (is_err, err) =
            gpui_call_tool(vcx, &bridge, "select_choice", json!({ "likely_index": 0 }));
        assert!(is_err && err["error"] == "no_opponent", "{err}");

        // Populate a live opponent with a raw plate, two defenses, and selectable + excluded attacks.
        let front = Front {
            first: 13010,
            specials: [20016, 20053],
        };
        let rest_0 = [10037, 10062, 10006];
        let rest_1 = [10037, 10006, 10124];
        let attack_ok = [10005, 10037, 10059, 10006, 20016, 20008];
        let attack_unheld = [10005, 10037, 10124, 10006, 20016, 20008];
        let sample_plate = Plate(image::GrayImage::from_pixel(4, 2, image::Luma([255])));
        let opponent = Opponent {
            front,
            name: Some(sample_plate),
            counsel: Counsel {
                likely: vec![
                    Likely {
                        rest: rest_0,
                        ground: Ground::Theirs,
                        again: None,
                        their_last: Some("2026-11-17".to_owned()),
                        others: 0,
                        others_before: 0,
                        mine: false,
                        mine_before: false,
                        registered: false,
                        sheet_count: 0,
                        attacks: vec![
                            Tried {
                                attack: attack_ok,
                                wins: 2,
                                battles: 3,
                                registered: false,
                                reported: None,
                                sheet: None,
                            },
                            Tried {
                                attack: attack_unheld,
                                wins: 1,
                                battles: 1,
                                registered: false,
                                reported: None,
                                sheet: None,
                            },
                        ],
                        inferred: Vec::new(),
                    },
                    Likely {
                        rest: rest_1,
                        ground: Ground::Trend,
                        again: None,
                        their_last: None,
                        others: 2,
                        others_before: 0,
                        mine: false,
                        mine_before: false,
                        registered: false,
                        sheet_count: 0,
                        attacks: Vec::new(),
                        inferred: Vec::new(),
                    },
                ],
                inferred: Vec::new(),
            },
            // 10124 is intentionally missing from `held` so `attack_unheld` is set aside.
            held: Some(vec![
                10005, 10037, 10059, 10006, 10062, 13010, 20008, 20016, 20053,
            ]),
        };
        core.live().set_opponent(Some(&opponent));
        core.update(|snapshot| {
            snapshot.status = Status::Watching(Some(Screen::Opponent));
            snapshot.opponent = Some(opponent);
        });
        vcx.run_until_parked();

        // get_app_state exposes opponent candidates and never leaks raw plate data.
        let (is_err, state) = gpui_call_tool(vcx, &bridge, "get_app_state", json!({}));
        assert!(!is_err, "{state}");
        assert_eq!(state["match"]["has_opponent"], true);
        assert_eq!(state["match"]["opponent"]["name_status"], "named");
        let serialized = state.to_string();
        assert!(!serialized.contains("plate"), "raw plate must not appear");
        assert!(!serialized.contains("ink"), "raw plate ink must not appear");
        assert_eq!(
            state["match"]["opponent"]["likely"][0]["attacks"][0]["selectable"],
            true
        );
        assert_eq!(
            state["match"]["opponent"]["likely"][0]["attacks"][1]["set_aside"],
            true
        );

        // Out-of-range indices, set-aside attack, and D1 duplicate are rejected.
        let (is_err, err) =
            gpui_call_tool(vcx, &bridge, "select_choice", json!({ "likely_index": 9 }));
        assert!(is_err && err["error"] == "invalid_likely_index", "{err}");

        let (is_err, err) = gpui_call_tool(
            vcx,
            &bridge,
            "select_choice",
            json!({ "likely_index": 0, "attack_index": 1 }),
        );
        assert!(is_err && err["error"] == "attack_set_aside", "{err}");

        let (is_err, err) = gpui_call_tool(
            vcx,
            &bridge,
            "select_choice",
            json!({ "rest": [13010, 10037, 10006] }),
        );
        assert!(is_err && err["error"] == "duplicate_student", "{err}");

        // Valid selection updates Core::chosen(), LiveState (overlay source), and UI state.
        let (is_err, selected) = gpui_call_tool(
            vcx,
            &bridge,
            "select_choice",
            json!({ "likely_index": 0, "attack_index": 0 }),
        );
        assert!(!is_err, "{selected}");
        assert_eq!(selected["choice"]["likely_index"], 0);
        assert_eq!(selected["choice"]["attack_index"], 0);
        let chosen = core.chosen().expect("choice set on Core");
        assert_eq!(chosen.rest, rest_0);
        assert_eq!(chosen.attack, Some(attack_ok));
        let live_state = core.live().state_json();
        assert_eq!(live_state["choice"]["attack"][0]["id"], 10005);

        // Barring ホシノ (10005) persists to DB, updates UI, and clears the active attack choice.
        let (is_err, barred) = gpui_call_tool(
            vcx,
            &bridge,
            "set_barred",
            json!({ "student": "ホシノ", "barred": true }),
        );
        assert!(!is_err, "{barred}");
        assert_eq!(barred["barred"], true);
        assert_eq!(barred["choice_attack_cleared"], true);
        assert_eq!(core.chosen().unwrap().attack, None);
        assert_eq!(core.chosen().unwrap().rest, rest_0);
        assert_eq!(
            Store::open(&core.places.database)
                .unwrap()
                .barred()
                .unwrap(),
            vec![10005]
        );
        rio.read_with(vcx, |this, _| {
            assert_eq!(this.shown.barred, vec![10005]);
        });

        // Unbar ホシノ and clear choice.
        let (is_err, unbarred) = gpui_call_tool(
            vcx,
            &bridge,
            "set_barred",
            json!({ "student": 10005, "barred": false }),
        );
        assert!(!is_err && unbarred["barred"] == false, "{unbarred}");
        let (is_err, cleared) = gpui_call_tool(vcx, &bridge, "clear_choice", json!({}));
        assert!(!is_err && cleared["had_choice"] == true, "{cleared}");
        assert!(core.chosen().is_none());

        // Set and clear tier for ホシノ.
        let (is_err, tiered) = gpui_call_tool(
            vcx,
            &bridge,
            "set_tier",
            json!({ "student": "ホシノ", "tier": "S" }),
        );
        assert!(!is_err && tiered["tier"] == "S", "{tiered}");
        assert_eq!(
            Store::open(&core.places.database).unwrap().tiers().unwrap(),
            vec![(10005, Tier::S)]
        );
        let (is_err, untiered) = gpui_call_tool(
            vcx,
            &bridge,
            "set_tier",
            json!({ "student": 10005, "tier": null }),
        );
        assert!(!is_err && untiered["tier"].is_null(), "{untiered}");
        assert!(
            Store::open(&core.places.database)
                .unwrap()
                .tiers()
                .unwrap()
                .is_empty()
        );

        // Register, list, edit, and delete a formation through Core with live UI + counsel sync.
        let (is_err, reg) = gpui_call_tool(
            vcx,
            &bridge,
            "register_formation",
            json!({
                "attack": ["ホシノ", "マリナ", "ミカ", "イオリ", "イロハ", "アコ"],
                "defense": [13010, "マリナ", "トキ", "イオリ", "イロハ", "ミチル（ドレス）"],
                "battles": 10,
                "wins": 9,
                "url": "https://example.com/rio-guide",
            }),
        );
        assert!(!is_err && reg["new"] == true, "{reg}");
        let reg_id = reg["id"].as_i64().unwrap();

        // Live UI registered list and live opponent counsel both update immediately.
        rio.read_with(vcx, |this, _| {
            assert_eq!(this.registered.len(), 1);
            assert_eq!(this.registered[0].id, reg_id);
        });
        let (is_err, listed) = gpui_call_tool(vcx, &bridge, "list_formations", json!({}));
        assert!(!is_err, "{listed}");
        assert_eq!(listed["formations"].as_array().unwrap().len(), 1);
        assert_eq!(listed["formations"][0]["id"], reg_id);
        assert_eq!(listed["formations"][0]["battles"], 10);

        let (is_err, edited) = gpui_call_tool(
            vcx,
            &bridge,
            "edit_formation",
            json!({ "id": reg_id, "battles": 12, "wins": 11, "url": null }),
        );
        assert!(!is_err, "{edited}");
        assert_eq!(edited["formation"]["battles"], 12);
        assert_eq!(edited["formation"]["wins"], 11);
        assert!(edited["formation"]["url"].is_null());

        let (is_err, missing_edit) = gpui_call_tool(
            vcx,
            &bridge,
            "edit_formation",
            json!({ "id": 999999, "url": null }),
        );
        assert!(
            is_err && missing_edit["error"] == "not_found",
            "{missing_edit}"
        );

        let (is_err, deleted) =
            gpui_call_tool(vcx, &bridge, "delete_formation", json!({ "id": reg_id }));
        assert!(!is_err, "{deleted}");
        assert_eq!(deleted["deleted"]["id"], reg_id);
        rio.read_with(vcx, |this, _| assert!(this.registered.is_empty()));

        let (is_err, missing_del) =
            gpui_call_tool(vcx, &bridge, "delete_formation", json!({ "id": reg_id }));
        assert!(
            is_err && missing_del["error"] == "not_found",
            "{missing_del}"
        );

        let _ = std::fs::remove_dir_all(core.places.database.parent().unwrap());
    }
}
