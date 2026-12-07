//! The window, made as Aoi's (bluearchive-aoi): the tabs, the status and the settings button
//! on one row over the tab's content. It shows the snapshot `Core` keeps current (`app`);
//! what it derives for display comes from `view`.

mod compose;
mod deduce;
mod defense;
mod edit;
pub mod icons;
pub mod mcp;
mod ranking;
mod students;
// The window's tests find what is drawn by its `debug_selector`, which GPUI records in debug
// builds alone: built with `--release` they would find nothing, so they are not built there.
#[cfg(test)]
#[cfg(debug_assertions)]
mod tests;
pub mod text_input;
pub mod theme;
mod tiers;
mod widgets;

pub use self::mcp::{UiBridge, UiCommandReceiver, UiTools};

use std::{
    cell::RefCell,
    collections::HashMap,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    AnyElement, App, AppContext as _, AsyncApp, Bounds, Context, Entity, FocusHandle, Focusable,
    FontWeight, InteractiveElement as _, IntoElement, KeyBinding, MouseButton, MouseDownEvent,
    ParentElement as _, Pixels, Point, Render, RenderImage, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Task, TitlebarOptions,
    WeakEntity, Window, WindowBounds, WindowOptions, actions, anchored, deferred, div, img, point,
    prelude::FluentBuilder as _, px, size, svg,
};

use crate::{
    app::{Core, DeductionData, Places, Snapshot, UpdateCheck, VERSION},
    deduce::{self as deduction, BattleDeduction, OpponentDeduction, TargetKey},
    defense::{DefenseBattle, DefenseReport, Period},
    draft::Draft,
    settings::{Placement, Settings, ThemeChoice},
    sheet::{self, SheetBiasPolicy},
    similar::InferredAttack,
    source,
    store::{Kept, Player, Registered, SHOWN, SheetSyncReport},
    view::{self, Out, UpdateState},
    watch::{self, Choice, Status},
};

use self::{
    compose::{Editing, Told},
    deduce::{
        DeductionEditor, battle_anon_info, candidate_brief, compact_button, inline_player,
        speculative_badge,
    },
    icons::{Assets, BoundedImageCache, Glyph, MAX_IMAGE_CACHE, glyph, rgba_to_render_image},
    students::Finder,
    text_input::TextInput,
    theme::{FONT, FS_CAPTION, FS_MD, FS_SM, RADIUS_SM, SP_1, SP_2, SP_3, SP_4, Theme},
    widgets::text,
};

actions!(rio, [FocusNext, FocusPrev, Escape]);

/// The window's size as it first opens (Aoi's, to stand beside the game the same way), and
/// the least its content is made: as wide as a history row's icons and a short name, and the
/// buttons beside the teams put together by hand; as tall as, in the page that takes the
/// most (the table of tiers under the sub-tabs, with nobody in a row), all that stands over
/// the students and three rows of the students.
const WINDOW: (f32, f32) = (720., 820.);
const WINDOW_LEAST: (f32, f32) = (420. + compose::BUTTON_ROOM, 670.);
/// How long the window's place has to stay put before it is kept: a drag moves it many times
/// a second.
const PLACE_SETTLES: Duration = Duration::from_millis(500);
/// How long a toast stays before it goes.
const TOAST_STAYS: Duration = Duration::from_secs(3);

/// The sides of a student's icon: in the match tab's teams (at most and at least: a team
/// stays on one row, its icons as large as the window lets them), in its list of other
/// defenses and in the history's rows; and how tall a history row is.
const SEAT: (f32, f32) = (64., 36.);
const SMALL: Pixels = px(36.);
/// Icon size for the source similar defense shown under an inferred attack candidate.
const BASIS_FACE: Pixels = px(22.);
const BATTLE_ROW: Pixels = px(144.);
/// What a team's row takes beside its six icons: the gaps, the specials' distance and the
/// icons' frames.
const TEAM_GAPS: f32 = 68.;
/// How tall a name drawn by the game is shown.
const PLATE: Pixels = px(20.);
/// The room of a candidate's rank before its row.
const RANK: Pixels = px(16.);
/// How much of an icon's picture shows in an attack set aside.
const FAINT: f32 = 0.45;

/// The tabs, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tab {
    /// The opponent the game showed last: the defenses likely behind its front and the
    /// attacks that won against each, to choose from.
    Match,
    /// The battles kept.
    History,
    /// The formations told to win, registered by hand (編成登録), in its sub-tabs (`Sub`).
    Register,
}

impl Tab {
    pub const ALL: [Self; 3] = [Self::Match, Self::History, Self::Register];

    pub fn name(self) -> &'static str {
        match self {
            Self::Match => "対戦",
            Self::History => "履歴",
            Self::Register => "編成登録",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Match => "match",
            Self::History => "history",
            Self::Register => "register",
        }
    }
}

/// The sub-tabs of the tab the formations are registered in, in order: what is done with
/// the formations first, the table that is set up for it last, as settings are (the user,
/// 2026-11-23).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Sub {
    /// An attack told to win and its defense, put together by hand to register (追加).
    Add,
    /// The formations registered, to change and to take away (編集).
    Edit,
    /// The students used often sorted into tiers, to be picked quickly, and those the user
    /// keeps out of their attacks in the row under them (Tier表).
    Tiers,
}

impl Sub {
    pub const ALL: [(Self, &'static str); 3] = [
        (Self::Add, "追加"),
        (Self::Edit, "編集"),
        (Self::Tiers, "Tier表"),
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Edit => "edit",
            Self::Tiers => "tiers",
        }
    }
}

/// The sub-tabs of the history tab: battle log, defense research, and top-100 ranking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HistorySub {
    /// The battles kept, latest first (戦闘履歴).
    Records,
    /// Defense formation win rates and attacker time-of-day patterns (防衛研究).
    Defense,
    /// Latest recorded top-100 ranking roster with rank deltas and exposed stars (ランキング).
    Ranking,
}

impl HistorySub {
    pub const ALL: [(Self, &'static str); 3] = [
        (Self::Records, "戦闘履歴"),
        (Self::Defense, "防衛研究"),
        (Self::Ranking, "ランキング"),
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Records => "records",
            Self::Defense => "defense",
            Self::Ranking => "ranking",
        }
    }
}

/// A student's place in a team as the window shows it.
struct Seat {
    place: &'static str,
    /// None where the game hides the student and nothing is expected.
    student: Option<i64>,
    /// Expected from the records, not shown by the game.
    guessed: bool,
}

/// How a student's icon stands in an attack.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Standing {
    Plain,
    /// In an attack set aside: grey and faint.
    Faint,
    /// The student an attack is set aside for: grey and faint, in a frame of danger with a
    /// stroke across, the reasons on a hover.
    Out(Out),
}

/// A page of the window: a tab with the sub-tabs open in the second and third, and whether
/// the settings lie over it.
type Page = (Tab, HistorySub, Sub, bool);

/// What a menu was asked for: a student (to bar or to let back in), an attack the user
/// registered against a defense (to take away), or a field (to paste into; with whether the
/// clipboard held any text as the menu opened).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asked {
    Student(i64),
    Registered([i64; 6], [i64; 6]),
    Field(Field, bool),
}

/// A field to type into: the name the students are found by in a sub-tab, or a part of what
/// a formation was told with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Search(Sub),
    Battles,
    Wins,
    Page,
    SheetUrl,
    SheetAliasCsv,
    AliasToken,
    AliasTarget,
    DeductionNote,
}

impl Field {
    /// What the field is for, as its accessible name and its menu say.
    fn name(self) -> &'static str {
        match self {
            Self::Search(_) => "名前で検索",
            Self::Battles => "紹介の戦数",
            Self::Wins => "紹介の勝数",
            Self::Page => "元のページの URL",
            Self::SheetUrl => "スプレッドシートの URL",
            Self::SheetAliasCsv => "外部の辞書 CSV のパス",
            Self::AliasToken => "追加する略称",
            Self::AliasTarget => "対応する生徒名",
            Self::DeductionNote => "推理メモ",
        }
    }
}

/// How a battle's player is shown: by the name the user gave, by the name as the game draws
/// it (its picture and its width for one of height), or as nobody.
#[derive(Clone)]
enum Shown {
    Anonymous,
    Named(String),
    Drawn(Arc<RenderImage>, f32, i64),
}

/// Maximum number of rendered player-name plates kept in `PlateCache`.
const MAX_PLATE_CACHE: usize = 48;

struct PlateEntry {
    tick: u64,
    last_frame: u64,
    image: Arc<RenderImage>,
    wide: f32,
}

/// Bounded LRU cache of rendered player-name plates (`Arc<RenderImage>` directly, avoiding
/// PNG re-encoding and GPUI's unbounded global `ImageDecoder` asset cache).
#[derive(Default)]
struct PlateCache {
    dark: Option<bool>,
    tick: u64,
    frame: u64,
    entries: HashMap<u64, PlateEntry>,
}

impl PlateCache {
    fn begin_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    fn evict_if_full(&mut self, window: &mut Window, cx: &mut App) {
        while self.entries.len() >= MAX_PLATE_CACHE {
            let Some(oldest) = self
                .entries
                .iter()
                .filter(|(_, e)| e.last_frame != self.frame)
                .min_by_key(|(_, e)| e.tick)
                .map(|(k, _)| *k)
            else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest) {
                cx.drop_image(evicted.image, Some(window));
            }
        }
    }

    fn get_or_insert(
        &mut self,
        png: &[u8],
        theme: &Theme,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<(Arc<RenderImage>, f32)> {
        if self.dark != Some(theme.dark) {
            self.clear(Some(window), cx);
            self.dark = Some(theme.dark);
        }
        let mut hasher = DefaultHasher::new();
        png.hash(&mut hasher);
        let key = hasher.finish();
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let frame = self.frame;
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.tick = tick;
            entry.last_frame = frame;
            return Some((Arc::clone(&entry.image), entry.wide));
        }
        let ink = image::load_from_memory(png).ok()?.to_luma8();
        let colour = gpui::Rgba::from(theme.on_surface);
        let [r, g, b] = [colour.r, colour.g, colour.b].map(|c| (c * 255.).round() as u8);
        let picture = image::RgbaImage::from_fn(ink.width(), ink.height(), |x, y| {
            image::Rgba([r, g, b, ink.get_pixel(x, y).0[0]])
        });
        let wide = ink.width() as f32 / ink.height().max(1) as f32;
        let image = rgba_to_render_image(picture);
        self.evict_if_full(window, cx);
        self.entries.insert(
            key,
            PlateEntry {
                tick,
                last_frame: frame,
                image: Arc::clone(&image),
                wide,
            },
        );
        Some((image, wide))
    }

    fn clear(&mut self, window: Option<&mut Window>, cx: &mut App) {
        let mut window = window;
        for (_, entry) in std::mem::take(&mut self.entries) {
            cx.drop_image(entry.image, window.as_deref_mut());
        }
        self.entries.shrink_to_fit();
    }

    fn player(
        &mut self,
        player: Option<&Player>,
        theme: &Theme,
        window: &mut Window,
        cx: &mut App,
    ) -> Shown {
        match player {
            None => Shown::Anonymous,
            Some(Player {
                name: Some(name), ..
            }) => Shown::Named(name.clone()),
            Some(player) => match self.get_or_insert(&player.plate, theme, window, cx) {
                Some((picture, wide)) => Shown::Drawn(picture, wide, player.id),
                None => Shown::Named(format!("プレイヤー#{}", player.id)),
            },
        }
    }
}

/// How the window asks for the latest release and takes it: GitHub's in the app, a test's own
/// in the tests.
#[derive(Clone, Copy)]
pub struct Updates {
    pub check: fn() -> Result<UpdateCheck, String>,
    pub apply: fn() -> Result<(), String>,
    /// Starts the app again, as the version taken.
    pub restart: fn(),
}

impl Default for Updates {
    fn default() -> Self {
        Self {
            check: crate::app::check_update,
            apply: crate::app::apply_update,
            restart: || crate::app::restart(),
        }
    }
}

/// How the window downloads the public spreadsheet CSV: HTTP in the app, a mock in tests.
#[derive(Clone, Copy)]
pub struct SheetFetcher {
    pub fetch: fn(&str) -> Result<String, String>,
}

impl Default for SheetFetcher {
    fn default() -> Self {
        Self {
            fetch: sheet::fetch_csv,
        }
    }
}

pub struct Rio {
    core: Arc<Core>,
    updates: Updates,
    sheet_fetcher: SheetFetcher,
    /// The snapshot shown, taken from `core` on every change without deep cloning.
    shown: Arc<Snapshot>,
    settings: Settings,
    tab: Tab,
    /// The sub-tab open in the history tab.
    history_sub: HistorySub,
    /// The sub-tab open in the tab the formations are registered in.
    sub: Sub,
    /// Whether the settings page shows in the tabs' place.
    settings_open: bool,
    /// The window's own focus, where it starts.
    root_focus: FocusHandle,
    /// The students' names, by id.
    names: Rc<HashMap<i64, String>>,
    /// Bounded LRU cache of decoded student/mark `RenderImage`s.
    images: Entity<BoundedImageCache>,
    /// Bounded LRU cache of rendered player-name plates in the current theme's text colour.
    plates: Rc<RefCell<PlateCache>>,
    /// Bounded LRU cache of decoded named-player profile icons for the ranking sub-tab.
    profile_icons: Rc<RefCell<ranking::ProfileIconCache>>,
    content: ScrollHandle,
    defense_scroll: ScrollHandle,
    ranking_scroll: ScrollHandle,
    /// What the open menu was asked for, where, and in which page (`page`): the menu is of
    /// that page alone.
    menu: Option<(Asked, Point<Pixels>, Page)>,
    /// Why what the user asked last (a student barred, a formation registered) could not
    /// be kept.
    not_kept: Option<String>,
    /// Defense battles loaded from SQLite when the defense research sub-tab opens or updates.
    defense_battles: Rc<Vec<DefenseBattle>>,
    /// Active lookback period for defense research.
    defense_period: Period,
    /// Aggregated defense research report for the active period.
    defense_report: DefenseReport,
    /// Currently selected user defense formation in defense research.
    selected_defense: Option<[i64; 6]>,
    /// Clock source for defense period filtering (`watch::clock` in production, overridable in tests).
    clock: fn() -> i64,
    /// The teams as far as they are put together, and what they were told with, as typed.
    draft: Draft,
    told: Told,
    /// The registration being changed in the teams' places, where one is.
    editing: Option<Editing>,
    /// The formations registered, as the records had them when their list was opened or
    /// changed here last.
    registered: Rc<Vec<Registered>>,
    /// The registration taken away last, for the toast that tells so to offer to put it
    /// back: the button shows with that toast alone, and the next toast takes this away.
    undo: Option<Registered>,
    /// What finds the students to put into the teams, and those to sort into tiers.
    picking: Finder,
    ranking: Finder,
    /// Settings text inputs for spreadsheet URL, optional external alias CSV path, and
    /// in-app custom nickname registration (`aliases.csv`).
    sheet_url_input: Entity<TextInput>,
    sheet_alias_input: Entity<TextInput>,
    alias_token_input: Entity<TextInput>,
    alias_target_input: Entity<TextInput>,
    /// User-registered custom nicknames kept in `<data_dir>/aliases.csv`.
    custom_aliases: Vec<sheet::CustomAlias>,
    /// Manual expand/collapse override for the custom nickname & external CSV fold (`None` = auto).
    alias_section_open: Option<bool>,
    /// Replaceable opener for local folders/files (`open_with_system` panics in `TestAppContext`).
    system_opener: fn(&std::path::Path, &mut App),
    /// Last spreadsheet import summary, live syncing state, queued resync toast, and latest sync failure.
    sheet_report: Option<SheetSyncReport>,
    sheet_syncing: bool,
    pending_alias_resync: Option<String>,
    sheet_error: Option<String>,
    /// SQLite-backed deduction context (prior ranking, timed battles, known players, memos/links).
    deduction: DeductionData,
    /// Cached per-battle deduction hints and annotations keyed by `battle.id`.
    battle_hints: Rc<HashMap<i64, BattleDeduction>>,
    /// Cached speculative deduction hints for the current anonymous Match-tab opponent.
    match_hint: Option<OpponentDeduction>,
    /// Active inline memo / tentative-link editor panel, if open.
    deduction_editor: Option<DeductionEditor>,
    /// Text input for editing a deduction memo (supports IME and right-click paste).
    deduction_note_input: Entity<TextInput>,
    /// Scroll handle for the known-player tentative link picker.
    deduction_picker_scroll: ScrollHandle,
    /// Keeps the window's place once it stops moving (see `PLACE_SETTLES`).
    keeping_place: Option<Task<()>>,
    /// Where an update stands while it stays in the page: a newer version, taking it, a
    /// failure (checking and up to date are toasts).
    update: Option<UpdateState>,
    toast: Option<SharedString>,
    toast_timer: Option<Task<()>>,
    _changes: Task<()>,
    _ui_mcp: Option<Task<()>>,
}

impl Rio {
    pub fn new(
        core: Arc<Core>,
        mut changes: mpsc::UnboundedReceiver<()>,
        settings: Settings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let shown = core.snapshot_shared();
        let changes = cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            while changes.next().await.is_some() {
                // Every change since is in the one snapshot taken.
                while changes.try_recv().is_ok() {}
                if this.update(cx, Rio::refresh).is_err() {
                    break;
                }
            }
        });
        cx.observe_window_appearance(window, |this: &mut Self, window, cx| {
            this.apply_theme(window, cx);
        })
        .detach();
        cx.observe_window_bounds(window, |this: &mut Self, window, cx| {
            this.place_changed(window, cx);
        })
        .detach();
        let names = crate::cached_students()
            .iter()
            .map(|student| (student.id, student.name.clone()))
            .collect();
        let images = BoundedImageCache::new(MAX_IMAGE_CACHE, cx);
        let plates = Rc::new(RefCell::new(PlateCache::default()));
        let plates_on_release = Rc::clone(&plates);
        let profile_icons = Rc::new(RefCell::new(ranking::ProfileIconCache::default()));
        let icons_on_release = Rc::clone(&profile_icons);
        cx.on_release(move |_, cx| {
            plates_on_release.borrow_mut().clear(None, cx);
            icons_on_release.borrow_mut().clear(None, cx);
        })
        .detach();
        let (picking, ranking) = (Finder::new(cx), Finder::new(cx));
        let told = Told::new(cx);
        let initial_url = settings.sheet_url.as_deref().unwrap_or("");
        let sheet_url_input = cx
            .new(|cx| TextInput::new("Google スプレッドシートまたは CSV の URL", initial_url, cx));
        cx.subscribe(&sheet_url_input, |_, _, _: &text_input::Changed, cx| {
            cx.notify();
        })
        .detach();
        cx.subscribe(
            &sheet_url_input,
            |this, _, _: &text_input::Submitted, cx| {
                this.sync_sheet(true, cx);
            },
        )
        .detach();
        let initial_alias = settings.sheet_alias_csv.as_deref().unwrap_or("");
        let sheet_alias_input = cx.new(|cx| {
            TextInput::new(
                "「ファイルを選ぶ…」または CSV ファイルのパス",
                initial_alias,
                cx,
            )
        });
        cx.subscribe(&sheet_alias_input, |_, _, _: &text_input::Changed, cx| {
            cx.notify();
        })
        .detach();
        cx.subscribe(
            &sheet_alias_input,
            |this, _, _: &text_input::Submitted, cx| {
                this.save_sheet_alias(cx);
            },
        )
        .detach();
        let alias_token_input = cx.new(|cx| TextInput::new("略称（例: クロコ）", "", cx));
        cx.subscribe(&alias_token_input, |_, _, _: &text_input::Changed, cx| {
            cx.notify();
        })
        .detach();
        cx.subscribe_in(
            &alias_token_input,
            window,
            |this, _, _: &text_input::Submitted, window, cx| {
                let alias = this.alias_token_input.read(cx).text().to_owned();
                let target = this.alias_target_input.read(cx).text().to_owned();
                if sheet::validate_alias_draft(
                    &alias,
                    &target,
                    crate::cached_students(),
                    &this.custom_aliases,
                )
                .is_ok()
                {
                    this.add_custom_alias(cx);
                } else {
                    this.alias_target_input.focus_handle(cx).focus(window, cx);
                    cx.notify();
                }
            },
        )
        .detach();
        let alias_target_input =
            cx.new(|cx| TextInput::new("生徒名で検索（例: シロコ、臨戦）", "", cx));
        cx.subscribe(&alias_target_input, |_, _, _: &text_input::Changed, cx| {
            cx.notify();
        })
        .detach();
        cx.subscribe(
            &alias_target_input,
            |this, _, _: &text_input::Submitted, cx| {
                this.add_custom_alias(cx);
            },
        )
        .detach();
        let custom_aliases =
            sheet::load_custom_aliases(&core.places.aliases_csv(), crate::cached_students());
        let sheet_report = core.sheet_sync().ok().flatten();
        let deduction_note_input =
            cx.new(|cx| TextInput::new("短いメモ（例: 夕方アクティブ・D2マリナ多め）", "", cx));
        cx.subscribe(
            &deduction_note_input,
            |_, _, _: &text_input::Changed, cx| {
                cx.notify();
            },
        )
        .detach();
        cx.subscribe(
            &deduction_note_input,
            |this, _, _: &text_input::Submitted, cx| {
                this.save_deduction_note(cx);
            },
        )
        .detach();
        let deduction = core.deduction_data().unwrap_or_default();
        let mut this = Self {
            core,
            updates: Updates::default(),
            sheet_fetcher: SheetFetcher::default(),
            shown,
            settings,
            tab: Tab::Match,
            history_sub: HistorySub::Records,
            sub: Sub::Add,
            settings_open: false,
            root_focus: cx.focus_handle(),
            names: Rc::new(names),
            images,
            plates,
            profile_icons,
            content: ScrollHandle::new(),
            defense_scroll: ScrollHandle::new(),
            ranking_scroll: ScrollHandle::new(),
            menu: None,
            not_kept: None,
            defense_battles: Rc::default(),
            defense_period: Period::All,
            defense_report: DefenseReport::default(),
            selected_defense: None,
            clock: crate::watch::clock,
            draft: Draft::new(),
            told,
            editing: None,
            registered: Rc::default(),
            undo: None,
            picking,
            ranking,
            sheet_url_input,
            sheet_alias_input,
            alias_token_input,
            alias_target_input,
            custom_aliases,
            alias_section_open: None,
            system_opener: |path, cx| cx.open_with_system(path),
            sheet_report,
            sheet_syncing: false,
            pending_alias_resync: None,
            sheet_error: None,
            deduction,
            battle_hints: Rc::default(),
            match_hint: None,
            deduction_editor: None,
            deduction_note_input,
            deduction_picker_scroll: ScrollHandle::new(),
            keeping_place: None,
            update: None,
            toast: None,
            toast_timer: None,
            _changes: changes,
            _ui_mcp: None,
        };
        this.recompute_deduction();
        this
    }

    /// Takes the snapshot now.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let prev = Arc::clone(&self.shown);
        self.shown = self.core.snapshot_shared();
        let deduction_dirty = prev.battles != self.shown.battles
            || prev.ranking != self.shown.ranking
            || prev.opponent != self.shown.opponent;
        if deduction_dirty {
            self.reload_deduction(cx);
        }
        if !self.settings_open
            && self.tab == Tab::History
            && self.history_sub == HistorySub::Defense
            && prev.battles != self.shown.battles
        {
            self.reload_defense(cx);
            return;
        }
        cx.notify();
    }

    fn apply_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.set_global(Theme::chosen(self.settings.theme, window.appearance()));
        cx.notify();
    }

    fn keep_settings(&self) {
        let _ = self.settings.save(&self.core.places.settings);
    }

    /// Notes where the window is now, to open there next time, and keeps it once it settles.
    fn place_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(display) = window.display(cx).and_then(|d| d.uuid().ok()) else {
            return;
        };
        // Maximized, the place it goes back to.
        let bounds = window.window_bounds().get_bounds();
        let whole = |p: Pixels| f32::from(p).round() as i32;
        self.settings.window = Some(Placement {
            display: display.to_string(),
            x: whole(bounds.origin.x),
            y: whole(bounds.origin.y),
            width: whole(bounds.size.width),
            height: whole(bounds.size.height),
        });
        // A newer change replaces (and so cancels) the wait for the older one.
        self.keeping_place = Some(cx.spawn(
            async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                cx.background_executor().timer(PLACE_SETTLES).await;
                let _ = this.update(cx, |this, _| this.keep_settings());
            },
        ));
    }

    /// Shows `text` as a toast, gone after `stays` (with no time, when the next one comes).
    /// What the toast before offered to put back goes with it.
    fn notify_toast(
        &mut self,
        text: Option<&str>,
        stays: Option<Duration>,
        cx: &mut Context<Self>,
    ) {
        self.toast = text.map(|t| SharedString::from(t.to_owned()));
        (self.toast_timer, self.undo) = (None, None);
        if let (Some(_), Some(stays)) = (text, stays) {
            self.toast_timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(stays).await;
                let _ = this.update(cx, |this, cx| {
                    this.toast = None;
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    /// Checks for an update: while checking and when up to date, a toast says so; a newer
    /// version (with the button to take it) and a failure stay in the page.
    fn check_update(&mut self, cx: &mut Context<Self>) {
        self.update = None;
        self.notify_toast(Some(&view::update_text(&UpdateState::Checking)), None, cx);
        let check = self.updates.check;
        let found = cx.background_executor().spawn(async move { check() });
        cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| match found {
                Ok(UpdateCheck {
                    current,
                    latest: Some(latest),
                }) => {
                    this.notify_toast(None, None, cx);
                    this.update = Some(UpdateState::Available { current, latest });
                }
                Ok(UpdateCheck { current, .. }) => {
                    let text = view::update_text(&UpdateState::Latest { current });
                    this.notify_toast(Some(&text), Some(TOAST_STAYS), cx);
                }
                Err(error) => {
                    this.notify_toast(None, None, cx);
                    this.update = Some(UpdateState::Failed { error });
                }
            });
        })
        .detach();
    }

    /// Takes the update found; on success the app starts again as it.
    fn install(&mut self, cx: &mut Context<Self>) {
        let Some(UpdateState::Available { latest, .. }) = self.update.clone() else {
            return;
        };
        self.update = Some(UpdateState::Installing { latest });
        cx.notify();
        let apply = self.updates.apply;
        let applied = cx.background_executor().spawn(async move { apply() });
        cx.spawn(async move |this, cx| {
            let applied = applied.await;
            let _ = this.update(cx, |this, cx| match applied {
                Ok(()) => (this.updates.restart)(),
                Err(error) => {
                    this.update = Some(UpdateState::Failed { error });
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Where the update stands, over the page: a newer version with the button to take it,
    /// taking it, or why it failed.
    fn update_notice(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let update = self.update.as_ref()?;
        let told = view::update_text(update);
        Some(match update {
            UpdateState::Failed { .. } => {
                widgets::error(theme, "update-error", told).into_any_element()
            }
            UpdateState::Available { .. } => widgets::notice(theme, "update", told)
                .flex()
                .items_center()
                .child(
                    widgets::outlined_button(theme, "install", "更新して再起動", true)
                        .ml(SP_3)
                        .on_click(cx.listener(|this, _, _, cx| this.install(cx))),
                )
                .into_any_element(),
            _ => widgets::notice(theme, "update", told).into_any_element(),
        })
    }

    /// A name as the game draws it (a plate's PNG: its ink bright on black) as a picture in
    /// the theme's text colour, with its width for a height of one.
    fn plate(
        &mut self,
        png: &[u8],
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(Arc<RenderImage>, f32)> {
        self.plates
            .borrow_mut()
            .get_or_insert(png, theme, window, cx)
    }

    fn header(&mut self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tabs = div()
            .id("tabs")
            .role(gpui::Role::TabList)
            .flex()
            .flex_1()
            .min_w_0()
            .px(SP_1)
            .overflow_x_scroll()
            .children(Tab::ALL.into_iter().map(|tab| {
                let selected = self.tab == tab && !self.settings_open;
                div()
                    .id(SharedString::from(format!("tab-{}", tab.id())))
                    .debug_selector(move || format!("tab:{}", tab.name()))
                    .role(gpui::Role::Tab)
                    .aria_label(tab.name())
                    .aria_selected(selected)
                    .tab_index(0)
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(40.))
                    .px(SP_3)
                    .border_b_2()
                    .border_color(if selected {
                        theme.accent
                    } else {
                        gpui::transparent_black()
                    })
                    .text_size(FS_SM)
                    .text_color(if selected {
                        theme.on_surface
                    } else {
                        theme.muted
                    })
                    // Every tab as bold as the chosen one: a bolder name alone would widen it
                    // and move the tabs after it. The rule and the colour tell the chosen.
                    .font_weight(FontWeight::SEMIBOLD)
                    .cursor_pointer()
                    .child(tab.name())
                    .on_click(cx.listener(move |this, _, _, cx| this.open_tab(tab, cx)))
            }));
        let status = view::status_view(&self.shown.status);
        let paused = self.shown.status == Status::Paused;
        let (lamp, words) = match status.tone {
            view::Tone::Active => (theme.accent, theme.on_surface),
            view::Tone::Danger => (theme.danger, theme.danger),
            view::Tone::Paused => (theme.danger, theme.on_surface),
            view::Tone::Idle => (theme.muted, theme.muted),
        };
        let hover = theme.muted;
        let badge = div()
            .id("status")
            .debug_selector(|| "status".to_owned())
            .role(gpui::Role::Button)
            .aria_label(status.label.clone())
            .aria_description(status.title.clone())
            .aria_toggled(if paused {
                gpui::Toggled::True
            } else {
                gpui::Toggled::False
            })
            .tab_index(0)
            .flex()
            .flex_none()
            .items_center()
            .gap(SP_2)
            .px(SP_3)
            .py(px(2.))
            .border_1()
            .border_color(theme.border)
            .rounded_full()
            .text_size(FS_SM)
            .text_color(words)
            .whitespace_nowrap()
            .cursor_pointer()
            .hover(move |s| s.border_color(hover))
            .focus_visible(move |s| s.border_color(hover))
            .tooltip(widgets::tooltip(status.title.clone()))
            .child(glyph(Glyph::Window, px(14.), lamp))
            .child(text(status.label.clone()))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.core.set_paused(!paused);
                cx.notify();
            }));
        let settings_tip = if self.settings_open {
            "設定を閉じる（Esc）"
        } else {
            "設定を開く"
        };
        let settings_icon_color = if self.settings_open {
            theme.on_surface
        } else {
            theme.muted
        };
        let settings_button = div()
            .id("settings-button")
            .debug_selector(|| "settings-button".to_owned())
            .role(gpui::Role::Button)
            .aria_label("設定")
            .aria_toggled(if self.settings_open {
                gpui::Toggled::True
            } else {
                gpui::Toggled::False
            })
            .when(self.settings_open, |b| b.aria_description("開いています"))
            .tooltip(widgets::tooltip(settings_tip))
            .tab_index(0)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .w(px(32.))
            .h(px(40.))
            .border_b_2()
            .border_color(if self.settings_open {
                theme.accent
            } else {
                gpui::transparent_black()
            })
            .cursor_pointer()
            .child(glyph(Glyph::Menu, px(20.), settings_icon_color))
            .on_click(cx.listener(|this, _, _, cx| {
                this.settings_open = !this.settings_open;
                if !this.settings_open {
                    this.alias_section_open = None;
                }
                cx.notify();
            }));
        div()
            .flex_none()
            .bg(theme.wash_base)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(SP_2)
                    .pr(SP_3)
                    .child(tabs)
                    .child(
                        div()
                            .id("status-slot")
                            .ml_auto()
                            .flex_none()
                            .role(gpui::Role::Status)
                            .child(badge),
                    )
                    .child(div().flex_none().child(settings_button)),
            )
    }

    /// Opens a tab, in the settings' place too. The list of the registrations is read anew
    /// as its tab comes into sight.
    fn open_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.deduction_editor = None;
        }
        if self.settings_open {
            self.alias_section_open = None;
        }
        (self.tab, self.settings_open) = (tab, false);
        match tab {
            Tab::Match => self.reload_deduction(cx),
            Tab::Register => self.open_sub(self.sub, cx),
            Tab::History if self.history_sub == HistorySub::Defense => self.reload_defense(cx),
            Tab::History if self.history_sub == HistorySub::Ranking => {
                self.reload_ranking(cx);
                self.reload_deduction(cx);
            }
            Tab::History => self.reload_deduction(cx),
        }
        cx.notify();
    }

    /// Switches directly to `(tab, sub, settings_open)` (used by memory benchmarks).
    pub fn show_page(&mut self, tab: Tab, sub: Sub, settings_open: bool, cx: &mut Context<Self>) {
        self.tab = tab;
        self.sub = sub;
        self.settings_open = settings_open;
        if !settings_open && tab == Tab::Register && sub == Sub::Edit {
            self.reload(cx);
        }
        cx.notify();
    }

    /// The tab the formations are registered in: its sub-tabs on the first row (as Aoi's),
    /// over the one open.
    fn register_tab(
        &mut self,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let subtabs = widgets::subtabs(
            theme,
            ("register", "編成登録の画面"),
            &Sub::ALL,
            self.sub,
            cx.listener(|this, sub: &Sub, _, cx| this.open_sub(*sub, cx)),
        );
        let body = match self.sub {
            Sub::Add => self.compose_tab(theme, window, cx),
            Sub::Tiers => self.tiers_tab(theme, window, cx),
            Sub::Edit => self.edit_tab(theme, cx),
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(subtabs)
            .child(body)
            .into_any_element()
    }

    /// The opponent the game showed last: its front as the game shows it, and the defenses
    /// that may stand behind it, the likeliest first, each with why it is likely and the
    /// attacks that won against it. A click chooses an attack with its defense (or, on a
    /// defense's own row, the defense alone), and a click on what is chosen gives it up:
    /// nothing is chosen for the user. What is chosen is marked over the game.
    fn match_tab(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let page = scroll("match", &self.content);
        let wide = f32::from(window.viewport_size().width - SP_3 * 2.);
        let seat = px(((wide - TEAM_GAPS) / 6.).clamp(SEAT.1, SEAT.0));
        let Some(opponent) = self.shown.opponent.clone() else {
            let waiting = "対戦相手を選ぶと、防衛の編成の候補と、勝った攻撃の候補がここに出ます。";
            return page
                .child(widgets::empty(theme, "match", waiting))
                .into_any_element();
        };
        let chosen = self.core.chosen().filter(|choice| choice.of(&opponent));
        let (front, counsel) = (opponent.front, &opponent.counsel);
        // Whom the user cannot put into an attack: the students Aoi does not list as held,
        // and those the user barred.
        let (held, barred) = (opponent.held.as_deref(), self.shown.barred.clone());
        let (rio, told) = (cx.weak_entity(), self.menu.is_none());
        let behind = chosen.as_ref().map(|choice| choice.rest);
        let hidden = |place, at: usize| Seat {
            place,
            student: behind.map(|behind| behind[at]),
            guessed: true,
        };
        let shown = |place, student| Seat {
            place,
            student: Some(student),
            guessed: false,
        };
        let defense = [
            shown("D1", front.first),
            hidden("D2", 0),
            hidden("D3", 1),
            hidden("D4", 2),
            shown("SP", front.specials[0]),
            shown("SP", front.specials[1]),
        ];
        let name = opponent
            .name
            .as_ref()
            .and_then(|name| self.plate(&name.png(), theme, window, cx))
            .map(|(picture, wide)| plate_picture(picture, wide, "相手の名前"));
        let names = self.names.clone();
        let chosen_inferred = counsel.likely.is_empty()
            && chosen.as_ref().is_some_and(|choice| {
                counsel.inferred.iter().any(|inferred| {
                    let source = inferred.basis.source_defense;
                    choice.rest == [source[1], source[2], source[3]]
                        && choice.attack == Some(inferred.tried.attack)
                })
            });
        let state = match (counsel.likely.is_empty(), chosen_inferred, &chosen) {
            (true, true, _) => "D2〜D4 は、選んだ類似防衛です。",
            (true, false, _) => "同じ D1 とスペシャルの防衛は、まだ登録がありません。",
            (false, _, None) => "D2〜D4 は、下の候補から選ぶと出ます。",
            (false, _, Some(_)) => "D2〜D4 は、選んだ候補です。",
        };
        let anon_deduction = self.match_deduction_section(theme, window, cx);
        let mut page = page
            .child(group(theme, "相手の防衛", name))
            .child(team(theme, &names, "defense", &defense, seat))
            .child(widgets::quiet(theme, state).mt(SP_2).mb(SP_4))
            .children(anon_deduction);
        if !counsel.likely.is_empty() {
            let how = widgets::quiet(theme, "攻撃を選ぶと、編成の画面で案内します")
                .font_weight(FontWeight::NORMAL)
                .into_any_element();
            page = page.child(group(theme, "防衛の候補", Some(how)));
        }
        let named = |students: &[i64]| -> String {
            let name = |student: &i64| {
                let known = names.get(student).cloned();
                known.unwrap_or_else(|| format!("生徒#{student}"))
            };
            students.iter().map(name).collect::<Vec<_>>().join("、")
        };
        let render_inferred_row = |id: String,
                                   inferred: &InferredAttack,
                                   aside: bool,
                                   taken: bool,
                                   to: Option<Choice>,
                                   indent: Pixels,
                                   cx: &mut Context<Self>|
         -> AnyElement {
            let tried = &inferred.tried;
            let mut why = Vec::new();
            let faces: Vec<_> = (tried.attack.into_iter().enumerate())
                .map(|(slot, student)| {
                    let key = format!("{id}-{slot}");
                    let out = view::out(student, held, &barred);
                    let (kind, standing) = match (out.any(), aside) {
                        (true, _) => ("out", Standing::Out(out)),
                        (false, true) => ("face", Standing::Faint),
                        (false, false) => ("face", Standing::Plain),
                    };
                    if out.any() {
                        why.push(view::left_out(&named(&[student]), out).replace('\n', " "));
                    }
                    let selector = format!("{kind}:{key}");
                    portrait(theme, &names, key, student, SMALL, standing, told)
                        .debug_selector(move || selector.clone())
                        .on_mouse_down(
                            MouseButton::Right,
                            Self::asks_menu(rio.clone(), Asked::Student(student)),
                        )
                        .when(slot == 4, |face| face.ml(SP_2))
                })
                .collect();
            let row = if aside {
                let label = format!("類似推論の攻撃候補（除外）: {}", named(&tried.attack));
                widgets::set_aside(theme, &id, &label, &why.join("、"))
            } else {
                let label = format!("類似推論の攻撃候補: {}", named(&tried.attack));
                widgets::candidate(theme, &id, &label, taken)
                    .on_click(cx.listener(move |this, _, _, cx| this.choose(to.clone(), cx)))
            };
            let parts = view::fared_parts(tried).into_iter();
            let video_links = sheet_video_links(theme, &id, tried, told);
            let fared = div()
                .id(SharedString::from(format!("fared-{id}")))
                .flex()
                .flex_wrap()
                .flex_1()
                .min_w_0()
                .gap_x(SP_2)
                .font_features(theme::tabular())
                .children(parts.map(|part| text(part).flex_none().whitespace_nowrap()))
                .children(video_links);
            let top_line = div()
                .flex()
                .items_center()
                .gap(SP_2)
                .w_full()
                .child(div().flex().flex_none().gap(SP_1).children(faces))
                .child(fared);
            let basis_faces =
                inferred
                    .basis
                    .source_defense
                    .into_iter()
                    .enumerate()
                    .map(|(slot, student)| {
                        let key = format!("basis-{id}-{slot}");
                        let selector = format!("basis:{id}-{slot}");
                        face(theme, &names, key, student, BASIS_FACE)
                            .debug_selector(move || selector.clone())
                            .border_1()
                            .border_color(theme.border)
                            .when(slot == 4, |face| face.ml(SP_1))
                    });
            let sig_tip = view::explain_signature(&inferred.basis.signature);
            let sig_badge = div()
                .id(SharedString::from(format!("sig-{id}")))
                .aria_description(sig_tip.clone())
                .when(told, |el| el.tooltip(widgets::tooltip(sig_tip)))
                .flex_none()
                .px(SP_1)
                .border_1()
                .border_color(theme.border)
                .rounded(px(4.))
                .font_features(theme::tabular())
                .child(text(inferred.basis.signature.clone()).whitespace_nowrap());
            let basis_line = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x(SP_2)
                .gap_y(SP_1)
                .text_size(FS_CAPTION)
                .text_color(theme.muted)
                .child(text("根拠").flex_none().whitespace_nowrap())
                .child(div().flex().flex_none().gap(px(2.)).children(basis_faces))
                .child(sig_badge)
                .child(
                    text(view::inferred_basis_text(inferred))
                        .flex_none()
                        .whitespace_nowrap()
                        .font_features(theme::tabular()),
                );
            row.ml(indent)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(SP_1)
                        .child(top_line)
                        .child(basis_line),
                )
                .into_any_element()
        };
        let mut ground = None;
        for (rank, likely) in counsel.likely.iter().enumerate() {
            // What makes the defenses from here on likely: the opponent's own, the trend...
            if ground != Some(likely.ground) {
                ground = Some(likely.ground);
                let selector = format!("ground:likely-{rank}");
                let heading = widgets::quiet(theme, view::ground(likely.ground))
                    .debug_selector(move || selector.clone())
                    .text_size(FS_CAPTION)
                    .when(rank > 0, |heading| heading.mt(SP_3));
                page = page.child(heading);
            }
            let picked = chosen.as_ref().filter(|choice| choice.rest == likely.rest);
            let choose = |attack: Option<[i64; 6]>| Choice {
                front,
                name: opponent.name.clone(),
                rest: likely.rest,
                attack,
            };
            // The defense's own row: its rank, the whole team as the game lines it up (the
            // front it shows, and behind the first striker those Rio supplies), and why.
            let alone = picked.is_some_and(|choice| choice.attack.is_none());
            let to = (!alone).then(|| choose(None));
            let [second, third, fourth] = likely.rest;
            let [left, right] = front.specials;
            let whole = [front.first, second, third, fourth, left, right];
            let faces = whole.into_iter().enumerate().map(|(slot, student)| {
                let supplied = (1..4).contains(&slot);
                let kind = if supplied { "supplied" } else { "shown" };
                let selector = format!("{kind}:likely-{rank}-{slot}");
                face(
                    theme,
                    &names,
                    format!("likely-{rank}-{slot}"),
                    student,
                    SMALL,
                )
                .debug_selector(move || selector.clone())
                .border_1()
                .border_color(if supplied { theme.accent } else { theme.border })
                .when(slot == 4, |face| face.ml(SP_2))
            });
            let label = format!("防衛の候補 {}: {}", rank + 1, named(&whole));
            let row =
                widgets::candidate(theme, &format!("likely-{rank}"), &label, picked.is_some())
                    .mt(SP_2)
                    .child(
                        div()
                            .w(RANK)
                            .flex_none()
                            .font_features(theme::tabular())
                            .child(format!("{}", rank + 1)),
                    )
                    .child(div().flex().flex_none().gap(SP_1).children(faces))
                    // Why: a part for each who used it, the row broken between parts only.
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .flex_1()
                            .min_w_0()
                            .gap_x(SP_3)
                            .text_color(theme.muted)
                            .children(
                                view::basis(likely)
                                    .into_iter()
                                    .map(|part| text(part).flex_none().whitespace_nowrap()),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.choose(to.clone(), cx)));
            page = page.child(row);
            // Under it, the attacks that won against it, the best first; under those the
            // user can take, those set aside for a student left out. A student's menu (the
            // right button) bars the student or lets the student back in.
            let offered = view::offered(&likely.attacks, held, &barred);
            let usable_exact = offered.iter().filter(|(_, aside)| !*aside).count();
            for (nth, (tried, aside)) in offered.into_iter().enumerate() {
                let taken = picked.is_some_and(|choice| choice.attack == Some(tried.attack));
                let to = Some(choose((!taken).then_some(tried.attack)));
                let mut why = Vec::new();
                let faces: Vec<_> = (tried.attack.into_iter().enumerate())
                    .map(|(slot, student)| {
                        let key = format!("attack-{rank}-{nth}-{slot}");
                        let out = view::out(student, held, &barred);
                        let (kind, standing) = match (out.any(), aside) {
                            (true, _) => ("out", Standing::Out(out)),
                            (false, true) => ("face", Standing::Faint),
                            (false, false) => ("face", Standing::Plain),
                        };
                        if out.any() {
                            why.push(view::left_out(&named(&[student]), out).replace('\n', " "));
                        }
                        let selector = format!("{kind}:{key}");
                        portrait(theme, &names, key, student, SMALL, standing, told)
                            .debug_selector(move || selector.clone())
                            .on_mouse_down(
                                MouseButton::Right,
                                Self::asks_menu(rio.clone(), Asked::Student(student)),
                            )
                            .when(slot == 4, |face| face.ml(SP_2))
                    })
                    .collect();
                let id = format!("attack-{rank}-{nth}");
                let row = if aside {
                    let label = format!("攻撃の候補（除外）: {}", named(&tried.attack));
                    widgets::set_aside(theme, &id, &label, &why.join("、"))
                } else {
                    let label = format!("攻撃の候補: {}", named(&tried.attack));
                    widgets::candidate(theme, &id, &label, taken)
                        .on_click(cx.listener(move |this, _, _, cx| this.choose(to.clone(), cx)))
                };
                // How it fared, a part for each thing told, the row broken between parts
                // only; one the user registered says so, and its words have the menu that
                // takes the registration away. Video links from the external spreadsheet
                // open in the browser without toggling attack selection.
                let parts = view::fared_parts(tried).into_iter();
                let video_links = sheet_video_links(theme, &id, tried, told);
                let fared = div()
                    .id(SharedString::from(format!("fared-{id}")))
                    .flex()
                    .flex_wrap()
                    .flex_1()
                    .min_w_0()
                    .gap_x(SP_2)
                    .font_features(theme::tabular())
                    .children(parts.map(|part| text(part).flex_none().whitespace_nowrap()))
                    .children(video_links)
                    .when(tried.registered, |fared| {
                        let (selector, asked) = (
                            format!("registered:{id}"),
                            Asked::Registered(tried.attack, whole),
                        );
                        let how = "自分で登録した編成です。右クリックで登録を消せます。";
                        fared
                            .debug_selector(move || selector.clone())
                            .role(gpui::Role::Group)
                            .aria_label(view::fared(tried))
                            .when(told, |fared| fared.tooltip(widgets::tooltip(how)))
                            .on_mouse_down(MouseButton::Right, Self::asks_menu(rio.clone(), asked))
                    });
                let row = row
                    .ml(RANK + SP_2)
                    .child(div().flex().flex_none().gap(SP_1).children(faces))
                    .child(fared);
                page = page.child(row);
            }
            if likely.attacks.is_empty() {
                let none = "この防衛に勝った攻撃は、まだ登録がありません。";
                // Where an attack's icons would start.
                let indent = RANK + SP_2 * 3. + widgets::TICK;
                page = page.child(widgets::quiet(theme, none).ml(indent).py(SP_1));
            }
            if usable_exact < SHOWN && !likely.inferred.is_empty() {
                let heading_selector = format!("similar-heading:likely-{rank}");
                let heading = div()
                    .debug_selector(move || heading_selector.clone())
                    .ml(RANK + SP_2)
                    .mt(SP_2)
                    .pt(SP_1)
                    .border_t_1()
                    .border_color(theme.border)
                    .text_size(FS_CAPTION)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted)
                    .child(text("類似防衛からの推論"));
                page = page.child(heading);
                let inferred_offered = view::offered_inferred(&likely.inferred, held, &barred);
                for (nth, (inferred, aside)) in inferred_offered.into_iter().enumerate() {
                    let taken =
                        picked.is_some_and(|choice| choice.attack == Some(inferred.tried.attack));
                    let to = Some(choose((!taken).then_some(inferred.tried.attack)));
                    page = page.child(render_inferred_row(
                        format!("inferred-{rank}-{nth}"),
                        inferred,
                        aside,
                        taken,
                        to,
                        RANK + SP_2,
                        cx,
                    ));
                }
            }
        }
        if counsel.likely.is_empty() && !counsel.inferred.is_empty() {
            let how = widgets::quiet(theme, "攻撃を選ぶと、編成の画面で案内します")
                .font_weight(FontWeight::NORMAL)
                .into_any_element();
            page = page.child(
                group(theme, "類似防衛からの推論", Some(how))
                    .debug_selector(|| "similar-heading:front".to_owned()),
            );
            let inferred_offered = view::offered_inferred(&counsel.inferred, held, &barred);
            for (nth, (inferred, aside)) in inferred_offered.into_iter().enumerate() {
                let source = inferred.basis.source_defense;
                let basis_rest = [source[1], source[2], source[3]];
                let taken = chosen.as_ref().is_some_and(|choice| {
                    choice.rest == basis_rest && choice.attack == Some(inferred.tried.attack)
                });
                let to = (!taken).then(|| Choice {
                    front,
                    name: opponent.name.clone(),
                    rest: basis_rest,
                    attack: Some(inferred.tried.attack),
                });
                page = page.child(render_inferred_row(
                    format!("front-inferred-{nth}"),
                    inferred,
                    aside,
                    taken,
                    to,
                    px(0.),
                    cx,
                ));
            }
        }
        page.into_any_element()
    }

    /// Takes what the user chose against the opponent (`None`: nothing).
    fn choose(&mut self, choice: Option<Choice>, cx: &mut Context<Self>) {
        self.core.choose(choice);
        cx.notify();
    }

    /// What a press of the right button does on a student's icon or on a registered
    /// attack's word: it opens the menu of what was asked for, where the pointer is.
    fn asks_menu(
        rio: WeakEntity<Self>,
        asked: Asked,
    ) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
        move |event, _, cx| {
            let at = event.position;
            let _ = rio.update(cx, |this, cx| {
                this.menu = Some((asked, at, this.page()));
                cx.notify();
            });
        }
    }

    /// The page that shows.
    fn page(&self) -> Page {
        (self.tab, self.history_sub, self.sub, self.settings_open)
    }

    /// The field itself, to give the keys to and to paste into.
    fn field(&self, field: Field) -> &Entity<TextInput> {
        match field {
            Field::Search(sub) => &self.finder(sub).query,
            Field::Battles => &self.told.battles,
            Field::Wins => &self.told.wins,
            Field::Page => &self.told.url,
            Field::SheetUrl => &self.sheet_url_input,
            Field::SheetAliasCsv => &self.sheet_alias_input,
            Field::AliasToken => &self.alias_token_input,
            Field::AliasTarget => &self.alias_target_input,
            Field::DeductionNote => &self.deduction_note_input,
        }
    }

    /// What a press of the right button does on a field: the field takes the keys, and its
    /// menu opens where the pointer is, to paste what the clipboard holds.
    fn asks_field(
        &mut self,
        field: Field,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.field(field).focus_handle(cx).focus(window, cx);
        // The window's own focus, which lies under the field, takes the keys of no press
        // on the field's edge.
        window.prevent_default();
        // (A text of nothing is no text to the clipboard either.)
        let pastes = cx
            .read_from_clipboard()
            .and_then(|held| held.text())
            .is_some();
        self.menu = Some((Asked::Field(field, pastes), at, self.page()));
        cx.notify();
    }

    /// Pastes the clipboard's text into a field, as the paste key does there, and gives the
    /// field the keys again.
    fn paste_into(&mut self, field: Field, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let field = self.field(field).clone();
        field.focus_handle(cx).focus(window, cx);
        field.update(cx, |field, cx| field.paste_clipboard(window, cx));
        cx.notify();
    }

    /// Bars a student from the user's attacks (編成NG) or lets the student back in (see
    /// `Core::bar`); a failure stays in the page until the next thing asked is kept.
    fn bar(&mut self, student: i64, barred: bool, cx: &mut Context<Self>) {
        self.menu = None;
        self.not_kept = self.core.bar(student, barred).err();
        cx.notify();
    }

    /// Takes an attack the user registered against a defense away again (to put back
    /// right after, as from the list of the registrations).
    fn unregister(&mut self, attack: [i64; 6], defense: [i64; 6], cx: &mut Context<Self>) {
        self.menu = None;
        let gone = self.core.unregister(attack, defense);
        self.taken_away(gone, cx);
    }

    /// The menu open, where it was asked for: what it is of (a student's name, a field's),
    /// and the one thing to do. A press beside it closes it. What cannot be done (to paste
    /// while the clipboard holds no text) is in muted words and takes no press: the hover
    /// says what is missing. The tests find the one as `menu:<label>`, the other as
    /// `menu-off:<label>`.
    fn student_menu(&mut self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        // Another page opened without a press beside the menu (by the keys): the menu goes.
        let page = self.page();
        self.menu = (self.menu).filter(|(_, _, of)| *of == page);
        let (asked, at, _) = self.menu?;
        let barred =
            matches!(asked, Asked::Student(student) if self.shown.barred.contains(&student));
        let (name, label) = match asked {
            Asked::Student(student) if barred => (name_of(&self.names, student), "編成NGを外す"),
            Asked::Student(student) => (name_of(&self.names, student), "編成NG"),
            Asked::Registered(..) => ("登録した編成".to_owned(), "登録を消す"),
            Asked::Field(field, _) => (field.name().to_owned(), "貼り付け"),
        };
        let missing =
            matches!(asked, Asked::Field(_, false)).then_some("クリップボードに文字がありません。");
        let hover = theme.wash_base;
        let item = div()
            .id("student-menu-bar")
            .role(gpui::Role::MenuItem)
            .aria_label(label)
            .flex()
            .items_center()
            .h(px(30.))
            .px(SP_3)
            .text_size(FS_SM)
            .child(label);
        let item = match missing {
            Some(missing) => item
                .debug_selector(move || format!("menu-off:{label}"))
                .aria_description(missing)
                .tooltip(widgets::tooltip(missing))
                .text_color(theme.muted)
                .cursor_default(),
            None => item
                .debug_selector(move || format!("menu:{label}"))
                .tab_index(0)
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .on_click(cx.listener(move |this, _, window, cx| match asked {
                    Asked::Student(student) => this.bar(student, !barred, cx),
                    Asked::Registered(attack, defense) => this.unregister(attack, defense, cx),
                    Asked::Field(field, _) => this.paste_into(field, window, cx),
                })),
        };
        let menu = div()
            .id("student-menu")
            .debug_selector(|| "student-menu".to_owned())
            .role(gpui::Role::Menu)
            .aria_label(format!("{name}のメニュー"))
            .occlude()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.menu = None;
                cx.notify();
            }))
            .flex()
            .flex_col()
            .min_w(px(140.))
            .py(SP_1)
            .border_1()
            .border_color(theme.border)
            .rounded(RADIUS_SM)
            .bg(theme.surface)
            .child(
                div()
                    .px(SP_3)
                    .text_size(FS_CAPTION)
                    .text_color(theme.muted)
                    .child(text(name)),
            )
            .child(item);
        let placed = anchored()
            .position(at)
            .snap_to_window_with_margin(px(4.))
            .child(menu);
        Some(deferred(placed).with_priority(1).into_any_element())
    }

    /// The history tab: its sub-tabs on the first row (戦闘履歴 / 防衛研究), over the one open.
    fn history_tab(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let subtabs = widgets::subtabs(
            theme,
            ("history", "履歴の画面"),
            &HistorySub::ALL,
            self.history_sub,
            cx.listener(|this, sub: &HistorySub, _, cx| this.open_history_sub(*sub, cx)),
        );
        let body = match self.history_sub {
            HistorySub::Records => self.history_records(theme, window, cx),
            HistorySub::Defense => self.defense_tab(theme, window, cx),
            HistorySub::Ranking => self.ranking_tab(theme, window, cx),
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(subtabs)
            .child(body)
            .into_any_element()
    }

    /// The battles kept, the latest first: who attacked whom with which students, and who
    /// won. Anonymous rows display speculative deduction hints, tentative links, memos, and
    /// reversible edit actions. Only the rows in sight are drawn.
    fn history_records(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.shown.battles.is_empty() {
            let none = "ゲームで戦闘履歴を開くと、ここに登録されます。";
            return scroll("history", &self.content)
                .child(widgets::empty(theme, "history", none))
                .into_any_element();
        }
        let editor = self.deduction_editor_panel(theme, HistorySub::Records, window, cx);
        let (shown, names, plates, profile_icons, battle_hints, rio) = (
            Arc::clone(&self.shown),
            Rc::clone(&self.names),
            Rc::clone(&self.plates),
            Rc::clone(&self.profile_icons),
            Rc::clone(&self.battle_hints),
            cx.weak_entity(),
        );
        let list = gpui::uniform_list("history", shown.battles.len(), move |range, window, cx| {
            let theme = Theme::get(cx);
            let mut plate_cache = plates.borrow_mut();
            let mut icon_cache = profile_icons.borrow_mut();
            range
                .map(|at| {
                    let battle = &shown.battles[at];
                    let attacker = plate_cache.player(battle.attacker.as_ref(), &theme, window, cx);
                    let defender = plate_cache.player(battle.defender.as_ref(), &theme, window, cx);
                    let anon = battle_anon_info(
                        &battle_hints,
                        battle.id,
                        battle.attacker.is_none(),
                        battle.defender.is_none(),
                    )
                    .map(|(side, hint)| {
                        let linked = hint.and_then(|h| h.tentative_link.as_ref()).map(|lp| {
                            let l_shown = match &lp.name {
                                Some(n) => Shown::Named(n.clone()),
                                None => {
                                    match plate_cache.get_or_insert(&lp.plate, &theme, window, cx) {
                                        Some((pic, w)) => Shown::Drawn(pic, w, lp.id),
                                        None => Shown::Named(format!("プレイヤー#{}", lp.id)),
                                    }
                                }
                            };
                            let l_avatar = lp
                                .icon
                                .as_deref()
                                .and_then(|png| icon_cache.get_or_insert(png, window, cx));
                            (l_shown, l_avatar)
                        });
                        BattleAnonView {
                            side,
                            hint: hint.cloned(),
                            linked,
                            rio: rio.clone(),
                        }
                    });
                    battle_row(&theme, &names, battle, &attacker, &defender, anon)
                })
                .collect()
        })
        .flex_1()
        .min_h_0();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .children(editor)
            .child(list)
            .into_any_element()
    }

    /// Whether the app update banner is currently offering its primary `更新して再起動` button.
    pub(super) fn update_has_primary(&self) -> bool {
        matches!(self.update, Some(UpdateState::Available { .. }))
    }

    /// Whether the custom nickname & external CSV fold is expanded.
    fn is_alias_section_open(&self) -> bool {
        self.alias_section_open.unwrap_or_else(|| {
            !self.custom_aliases.is_empty()
                || self.settings.sheet_alias_csv.is_some()
                || self
                    .sheet_report
                    .as_ref()
                    .is_some_and(|r| !r.unresolved.is_empty())
        })
    }

    /// Toggles the custom nickname & external CSV fold in settings.
    fn toggle_alias_section(&mut self, cx: &mut Context<Self>) {
        self.alias_section_open = Some(!self.is_alias_section_open());
        cx.notify();
    }

    /// Pre-fills an unresolved spreadsheet token into the nickname field and focuses the
    /// student target field so the user can map it in one step.
    fn pick_unresolved_alias(&mut self, token: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.alias_section_open = Some(true);
        self.alias_token_input
            .update(cx, |input, cx| input.set_text(token, cx));
        self.alias_target_input.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Fills the student target field from a clicked student suggestion chip.
    fn pick_alias_target_student(
        &mut self,
        canonical_key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.alias_target_input
            .update(cx, |input, cx| input.set_text(canonical_key, cx));
        self.alias_target_input.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Adds or updates a custom nickname in Rio's local `aliases.csv` and immediately
    /// re-imports the configured spreadsheet if present.
    fn add_custom_alias(&mut self, cx: &mut Context<Self>) {
        let alias = self.alias_token_input.read(cx).text().trim().to_owned();
        let target = self.alias_target_input.read(cx).text().trim().to_owned();
        let Ok(student) = sheet::validate_alias_draft(
            &alias,
            &target,
            crate::cached_students(),
            &self.custom_aliases,
        ) else {
            return;
        };
        sheet::upsert_custom_alias(&mut self.custom_aliases, &alias, student);
        if let Err(error) =
            sheet::save_custom_aliases(&self.core.places.aliases_csv(), &self.custom_aliases)
        {
            self.sheet_error = Some(error);
            cx.notify();
            return;
        }
        self.alias_token_input
            .update(cx, |input, cx| input.set_text("", cx));
        self.alias_target_input
            .update(cx, |input, cx| input.set_text("", cx));
        self.alias_section_open = Some(true);
        let fallback = format!("略称「{alias}」を保存しました");
        let synced_msg = format!("略称「{alias}」を追加して反映しました");
        self.resync_after_alias_change(&fallback, &synced_msg, cx);
    }

    /// Deletes a custom nickname from Rio's local `aliases.csv` and immediately re-imports
    /// the configured spreadsheet if present.
    fn delete_custom_alias(&mut self, alias: &str, cx: &mut Context<Self>) {
        if !sheet::remove_custom_alias(&mut self.custom_aliases, alias) {
            return;
        }
        if let Err(error) =
            sheet::save_custom_aliases(&self.core.places.aliases_csv(), &self.custom_aliases)
        {
            self.sheet_error = Some(error);
            cx.notify();
            return;
        }
        let fallback = format!("略称「{alias}」を削除しました");
        let synced_msg = format!("略称「{alias}」を削除して反映しました");
        self.resync_after_alias_change(&fallback, &synced_msg, cx);
    }

    /// Opens the native file chooser to pick an external UTF-8 CSV dictionary (`正式名,略称`),
    /// then saves and immediately re-imports.
    fn browse_sheet_alias_csv(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(chosen) = paths.into_iter().next() else {
                return;
            };
            let chosen_str = chosen.to_string_lossy().into_owned();
            let _ = this.update(cx, |this, cx| {
                this.alias_section_open = Some(true);
                this.sheet_alias_input
                    .update(cx, |input, cx| input.set_text(&chosen_str, cx));
                this.save_sheet_alias(cx);
            });
        })
        .detach();
    }

    /// Saves the external alias CSV path typed in settings and immediately re-imports the
    /// configured spreadsheet when a URL is active.
    fn save_sheet_alias(&mut self, cx: &mut Context<Self>) {
        let typed = self.sheet_alias_input.read(cx).text().trim().to_owned();
        if !typed.is_empty() {
            let mut probe = sheet::StudentResolver::from_students(crate::cached_students());
            if let Err(error) = probe.apply_alias_file(std::path::Path::new(&typed)) {
                self.sheet_error = Some(error);
                cx.notify();
                return;
            }
        }
        self.sheet_error = None;
        self.settings.sheet_alias_csv = (!typed.is_empty()).then_some(typed);
        self.keep_settings();
        if self.settings.sheet_alias_csv.is_some() {
            self.resync_after_alias_change(
                "外部の辞書 CSV を設定しました",
                "外部の辞書 CSV をスプレッドシートへ反映しました",
                cx,
            );
        } else {
            self.resync_after_alias_change(
                "外部の辞書 CSV の指定をクリアしました",
                "外部の辞書 CSV の解除を反映しました",
                cx,
            );
        }
    }

    /// Re-runs spreadsheet import if a valid URL is configured (using the in-memory CSV cache
    /// when available, or queueing behind an in-flight download), or shows `saved_toast` directly.
    fn resync_after_alias_change(
        &mut self,
        saved_toast: &str,
        synced_toast: &str,
        cx: &mut Context<Self>,
    ) {
        let valid_url = self
            .settings
            .sheet_url
            .clone()
            .filter(|url| sheet::export_url(url).is_ok());
        let Some(url) = valid_url else {
            self.notify_toast(Some(saved_toast), Some(TOAST_STAYS), cx);
            return;
        };
        if self.sheet_syncing {
            self.pending_alias_resync = Some(synced_toast.to_owned());
            cx.notify();
            return;
        }
        if let Some(outcome) = self
            .core
            .reimport_cached_sheet(&url, self.settings.sheet_alias_csv.as_deref())
        {
            match outcome {
                Ok(report) => {
                    self.sheet_error = None;
                    if !report.unresolved.is_empty() {
                        self.alias_section_open = Some(true);
                    }
                    self.sheet_report = Some(report.clone());
                    let message = format!("{synced_toast}（保存 {}件）", report.total);
                    self.notify_toast(Some(&message), Some(TOAST_STAYS), cx);
                }
                Err(error) => {
                    self.sheet_error = Some(error);
                    cx.notify();
                }
            }
            return;
        }
        self.sync_sheet_with_toast(false, Some(synced_toast.to_owned()), cx);
    }

    /// Restores the default spreadsheet URL in settings.
    fn reset_sheet_url(&mut self, cx: &mut Context<Self>) {
        self.sheet_url_input
            .update(cx, |input, cx| input.set_text(sheet::DEFAULT_URL, cx));
        self.settings.sheet_url = Some(sheet::DEFAULT_URL.to_owned());
        self.sheet_error = None;
        self.keep_settings();
        self.notify_toast(
            Some("スプレッドシートの URL を既定に戻しました"),
            Some(TOAST_STAYS),
            cx,
        );
    }

    /// Clears the spreadsheet URL and removes imported spreadsheet reference data.
    fn clear_sheet_url(&mut self, cx: &mut Context<Self>) {
        self.sheet_url_input
            .update(cx, |input, cx| input.set_text("", cx));
        self.settings.sheet_url = None;
        self.sheet_report = None;
        self.sheet_error = None;
        self.keep_settings();
        match self.core.clear_sheet_data() {
            Ok(()) => self.notify_toast(
                Some("スプレッドシートの設定と参考データをクリアしました"),
                Some(TOAST_STAYS),
                cx,
            ),
            Err(error) => {
                self.sheet_error = Some(error);
                cx.notify();
            }
        }
    }

    /// Clears the optional external alias CSV path and immediately re-imports if a URL is set.
    fn clear_sheet_alias(&mut self, cx: &mut Context<Self>) {
        self.sheet_alias_input
            .update(cx, |input, cx| input.set_text("", cx));
        self.sheet_error = None;
        self.settings.sheet_alias_csv = None;
        self.keep_settings();
        self.resync_after_alias_change(
            "外部の辞書 CSV の指定をクリアしました",
            "外部の辞書 CSV の解除を反映しました",
            cx,
        );
    }

    /// Updates how `統計 = FALSE` spreadsheet rows are treated and refreshes live counsel.
    fn set_sheet_bias(&mut self, policy: SheetBiasPolicy, cx: &mut Context<Self>) {
        self.settings.sheet_bias = policy;
        self.keep_settings();
        self.not_kept = self.core.set_sheet_bias(policy).err();
        cx.notify();
    }

    /// Starts an asynchronous spreadsheet fetch and import without blocking the UI thread.
    fn sync_sheet(&mut self, manual: bool, cx: &mut Context<Self>) {
        self.sync_sheet_with_toast(manual, None, cx);
    }

    fn sync_sheet_with_toast(
        &mut self,
        manual: bool,
        custom_done_toast: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.sheet_syncing {
            return;
        }
        if manual {
            let typed_url = self.sheet_url_input.read(cx).text().trim().to_owned();
            if typed_url.is_empty() {
                self.sheet_error = Some("スプレッドシートの URL が空です。".to_owned());
                cx.notify();
                return;
            }
            if let Err(error) = sheet::export_url(&typed_url) {
                self.sheet_error = Some(error);
                cx.notify();
                return;
            }
            self.settings.sheet_url = Some(typed_url);
            self.keep_settings();
        }
        let Some(url) = self.settings.sheet_url.clone() else {
            return;
        };
        let alias_path = self.settings.sheet_alias_csv.clone();
        self.sheet_syncing = true;
        self.sheet_error = None;
        if manual || custom_done_toast.is_some() {
            self.notify_toast(Some("スプレッドシートを更新しています…"), None, cx);
        } else {
            cx.notify();
        }
        let fetch = self.sheet_fetcher.fetch;
        let core = Arc::clone(&self.core);
        let done = cx.background_executor().spawn(async move {
            let csv = fetch(&url)?;
            core.import_sheet_csv(&url, &csv, alias_path.as_deref())
        });
        cx.spawn(async move |this, cx| {
            let outcome = done.await;
            let _ = this.update(cx, |this, cx| {
                this.sheet_syncing = false;
                match outcome {
                    Ok(report) => {
                        this.sheet_error = None;
                        if !report.unresolved.is_empty() {
                            this.alias_section_open = Some(true);
                        }
                        this.sheet_report = Some(report.clone());
                        if let Some(custom) = custom_done_toast {
                            let message = format!("{custom}（保存 {}件）", report.total);
                            this.notify_toast(Some(&message), Some(TOAST_STAYS), cx);
                        } else if manual {
                            let message = format!(
                                "スプレッドシートを更新しました（保存 {}件・新規 {}件）",
                                report.total, report.imported
                            );
                            this.notify_toast(Some(&message), Some(TOAST_STAYS), cx);
                        }
                    }
                    Err(error) => {
                        if manual || custom_done_toast.is_some() {
                            this.notify_toast(None, None, cx);
                        }
                        this.sheet_error = Some(error);
                    }
                }
                if let Some(queued) = this.pending_alias_resync.take() {
                    this.resync_after_alias_change(&queued, &queued, cx);
                    return;
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Triggers a startup background sync when a spreadsheet URL is configured and either
    /// has never been synced, changed URL, or exceeded `AUTO_SYNC_INTERVAL_SECS`.
    pub(crate) fn maybe_auto_sync(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self.settings.sheet_url.as_deref() else {
            return;
        };
        let needs_sync = match &self.sheet_report {
            None => true,
            Some(report) => {
                report.source_url != url
                    || watch::clock().saturating_sub(report.synced_at_epoch)
                        >= sheet::AUTO_SYNC_INTERVAL_SECS
            }
        };
        if needs_sync {
            self.sync_sheet(false, cx);
        }
    }

    /// The settings, in the tabs' place: the update first (as in Aoi), the theme, the
    /// external reference spreadsheet (with built-in nickname notice, `taikoi2t` attribution,
    /// and progressive-disclosure custom nickname / external CSV controls), and where the
    /// records are kept.
    fn settings_page(
        &mut self,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let update = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(SP_3)
            .mb(SP_4)
            .child(
                widgets::outlined_button(theme, "check", "アップデートを確認", false)
                    .on_click(cx.listener(|this, _, _, cx| this.check_update(cx))),
            )
            .child(widgets::quiet(theme, format!("今のバージョン v{VERSION}")));
        let themes = ThemeChoice::ALL.into_iter().map(|(choice, name)| {
            widgets::choice(
                theme,
                &format!("theme-{name}"),
                name,
                self.settings.theme == choice,
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.settings.theme = choice;
                this.keep_settings();
                this.apply_theme(window, cx);
            }))
        });

        let input_box = |id: &'static str, asked: Field, input: &Entity<TextInput>| {
            let focused = input.focus_handle(cx).is_focused(window);
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .role(gpui::Role::TextInput)
                .aria_label(asked.name())
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        this.asks_field(asked, event.position, window, cx);
                    }),
                )
                .h(px(32.))
                .px(SP_2)
                .border_1()
                .border_color(if focused { theme.accent } else { theme.border })
                .rounded(RADIUS_SM)
                .bg(theme.surface)
                .text_size(FS_SM)
                .child(input.clone())
        };
        let caption = |label: &'static str| {
            div()
                .text_size(FS_CAPTION)
                .text_color(theme.muted)
                .mb(SP_1)
                .child(text(label))
        };

        let taikoi2t_tip = format!("{}\n押すとブラウザで開きます。", sheet::TAIKOI2T_URL);
        let sheet_intro = div()
            .flex()
            .flex_col()
            .gap(SP_1)
            .mb(SP_3)
            .child(widgets::quiet(
                theme,
                "公開スプレッドシートの対戦結果を取り込み、「対戦」タブの参考候補に使います。「バネル」「水シロコ」「防ホシノ」などの一般的な略称は内蔵データで自動変換するため、事前設定や辞書ファイルの用意は不要です。",
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .text_size(FS_CAPTION)
                    .text_color(theme.muted)
                    .child(text("略称の規則と CSV 辞書の形式は "))
                    .child(
                        div()
                            .id("sheet-taikoi2t-link")
                            .debug_selector(|| "sheet-taikoi2t-link".to_owned())
                            .role(gpui::Role::Link)
                            .aria_label("d371ed/taikoi2t（GitHub リポジトリ）")
                            .tab_index(0)
                            .text_color(theme.muted)
                            .underline()
                            .cursor_pointer()
                            .tooltip(widgets::tooltip(taikoi2t_tip))
                            .on_click(|_, _, cx| cx.open_url(sheet::TAIKOI2T_URL))
                            .child(text("d371ed/taikoi2t")),
                    )
                    .child(text(" の設計を参考にしています。")),
            );

        let typed_url = self.sheet_url_input.read(cx).text().trim().to_owned();
        let sync_blocked = if self.sheet_syncing {
            Some("スプレッドシートを取得しています。")
        } else if typed_url.is_empty() {
            Some("スプレッドシートの URL を入力すると更新できます。")
        } else if sheet::export_url(&typed_url).is_err() {
            Some("URL は http:// か https:// で始まる有効なアドレスを入れます。")
        } else {
            None
        };
        let sync_label = if self.sheet_syncing {
            "更新中…"
        } else {
            "今すぐ更新"
        };
        // Keep Primary unique on the page: if an app update banner offers `更新して再起動`,
        // `sheet-sync` drops to Secondary so two Primary buttons never compete.
        let sync_primary = sync_blocked.is_none() && !self.update_has_primary();
        let sync_button = widgets::outlined_button(theme, "sheet-sync", sync_label, sync_primary)
            .when_some(sync_blocked, |button, why| {
                button
                    .tab_stop(false)
                    .aria_description(why)
                    .tooltip(widgets::tooltip(why))
                    .text_color(theme.muted)
                    .cursor_default()
            })
            .when(sync_blocked.is_none(), |button| {
                button.on_click(cx.listener(|this, _, _, cx| this.sync_sheet(true, cx)))
            });
        let sheet_buttons = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(SP_2)
            .mt(SP_2)
            .mb(SP_2)
            .child(sync_button)
            .child(
                widgets::outlined_button(theme, "sheet-default", "既定に戻す", false)
                    .on_click(cx.listener(|this, _, _, cx| this.reset_sheet_url(cx))),
            )
            .child(
                widgets::outlined_button(theme, "sheet-clear", "クリア", false)
                    .on_click(cx.listener(|this, _, _, cx| this.clear_sheet_url(cx))),
            );

        let sheet_status = self
            .sheet_syncing
            .then(|| widgets::quiet(theme, "スプレッドシートを取得しています…").mb(SP_2));
        let sheet_error = self
            .sheet_error
            .clone()
            .map(|error| widgets::error(theme, "sheet-error", error));
        let sheet_summary = self.sheet_report.clone().map(|report| {
            let summary =
                widgets::quiet(theme, view::sheet_summary(&report)).font_features(theme::tabular());
            let unresolved = (!report.unresolved.is_empty()).then(|| {
                let shown: Vec<&str> = report
                    .unresolved
                    .iter()
                    .take(30)
                    .map(String::as_str)
                    .collect();
                let mut line = format!(
                    "未解決の表記（{}種）: {}",
                    report.unresolved.len(),
                    shown.join("、")
                );
                if report.unresolved.len() > 30 {
                    line.push_str(&format!(" …ほか {}種", report.unresolved.len() - 30));
                }
                let chips = report
                    .unresolved
                    .iter()
                    .take(20)
                    .cloned()
                    .enumerate()
                    .map(|(idx, token)| {
                        let label = format!("+ {token}");
                        compact_button(
                            theme,
                            &format!("unresolved-chip-{idx}"),
                            format!("unresolved-chip:{idx}"),
                            &label,
                            false,
                        )
                        .tooltip(widgets::tooltip(
                            "押すと下の「略称」欄に入ります。対応する生徒を選んで「追加」すると反映されます。",
                        ))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.pick_unresolved_alias(&token, window, cx);
                        }))
                    });
                div()
                    .mt(SP_1)
                    .flex()
                    .flex_col()
                    .gap(SP_1)
                    .child(
                        div()
                            .text_size(FS_CAPTION)
                            .text_color(theme.muted)
                            .child(text(line)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(SP_1)
                            .children(chips),
                    )
            });
            div()
                .id("sheet-report")
                .debug_selector(|| "sheet-report".to_owned())
                .mb(SP_3)
                .child(summary)
                .children(unresolved)
        });

        let bias_choices = SheetBiasPolicy::ALL.into_iter().map(|(policy, label)| {
            widgets::choice(
                theme,
                &format!("sheet-bias-{}", policy.to_u8()),
                label,
                self.settings.sheet_bias == policy,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.set_sheet_bias(policy, cx)))
        });

        let alias_open = self.is_alias_section_open();
        let toggle_label = if alias_open {
            "▾ 略称の追加・外部 CSV 設定"
        } else {
            "▸ 略称の追加・外部 CSV 設定"
        };
        let alias_count_badge = (!self.custom_aliases.is_empty()
            || self.settings.sheet_alias_csv.is_some())
        .then(|| {
            let mut parts = Vec::new();
            if !self.custom_aliases.is_empty() {
                parts.push(format!("追加 {}件", self.custom_aliases.len()));
            }
            if self.settings.sheet_alias_csv.is_some() {
                parts.push("外部CSV設定済み".to_owned());
            }
            div()
                .text_size(FS_CAPTION)
                .text_color(theme.muted)
                .font_features(theme::tabular())
                .child(text(parts.join("・")))
        });
        let hover_wash = theme.wash_base;
        let focus_ring = theme.muted;
        let alias_toggle = div()
            .id("sheet-alias-toggle")
            .debug_selector(|| "sheet-alias-toggle".to_owned())
            .role(gpui::Role::Button)
            .aria_label("略称の追加・外部 CSV 設定")
            .aria_toggled(if alias_open {
                gpui::Toggled::True
            } else {
                gpui::Toggled::False
            })
            .tab_index(0)
            .flex()
            .items_center()
            .justify_between()
            .gap(SP_2)
            .px(SP_2)
            .py(SP_1)
            .mb(if alias_open { SP_2 } else { SP_3 })
            .border_1()
            .border_color(theme.border)
            .rounded(RADIUS_SM)
            .text_size(FS_SM)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_wash))
            .focus_visible(move |s| s.border_color(focus_ring))
            .child(text(toggle_label))
            .children(alias_count_badge)
            .on_click(cx.listener(|this, _, _, cx| this.toggle_alias_section(cx)));

        let alias_panel = alias_open.then(|| {
            let typed_token = self.alias_token_input.read(cx).text().to_owned();
            let typed_target = self.alias_target_input.read(cx).text().to_owned();
            let draft_check = sheet::validate_alias_draft(
                &typed_token,
                &typed_target,
                crate::cached_students(),
                &self.custom_aliases,
            );
            let add_blocked = draft_check.err();
            let add_btn = widgets::outlined_button(theme, "alias-add", "追加", false)
                .when_some(add_blocked, |btn, why| {
                    btn.tab_stop(false)
                        .aria_description(why)
                        .tooltip(widgets::tooltip(why))
                        .text_color(theme.muted)
                        .cursor_default()
                })
                .when(add_blocked.is_none(), |btn| {
                    btn.on_click(cx.listener(|this, _, _, cx| this.add_custom_alias(cx)))
                });

            let add_row = div()
                .flex()
                .items_center()
                .gap(SP_2)
                .child(
                    input_box(
                        "alias-token-input",
                        Field::AliasToken,
                        &self.alias_token_input,
                    )
                    .w(px(136.))
                    .flex_none(),
                )
                .child(text("→").text_size(FS_SM).text_color(theme.muted))
                .child(
                    input_box(
                        "alias-target-input",
                        Field::AliasTarget,
                        &self.alias_target_input,
                    )
                    .flex_1()
                    .min_w(px(140.)),
                )
                .child(add_btn);

            let target_check = sheet::validate_alias_draft(
                "仮",
                &typed_target,
                crate::cached_students(),
                &self.custom_aliases,
            );
            let suggestions = if typed_target.trim().is_empty() {
                Vec::new()
            } else {
                sheet::suggest_alias_targets(&typed_target, crate::cached_students(), 6)
            };
            let target_feedback = (!typed_target.trim().is_empty()).then(|| {
                let status_line = match (&target_check, suggestions.is_empty()) {
                    (Ok(student), _) => div()
                        .text_size(FS_CAPTION)
                        .text_color(theme.ok)
                        .child(text(format!(
                            "対象生徒: {}",
                            sheet::student_display_label(student)
                        ))),
                    (Err(_), false) => div()
                        .text_size(FS_CAPTION)
                        .text_color(theme.muted)
                        .child(text("候補を押すと生徒名を入力できます:")),
                    (Err(reason), true) => div()
                        .text_size(FS_CAPTION)
                        .text_color(theme.muted)
                        .child(text(*reason)),
                };
                let chips = (!suggestions.is_empty()
                    && (target_check.is_err() || suggestions.len() > 1))
                    .then(|| {
                        let items = suggestions.into_iter().map(|student| {
                            let id = student.id;
                            let label = sheet::student_display_label(student);
                            let key = sheet::canonical_student_key(student);
                            let selector = format!("alias-suggest:{id}");
                            div()
                                .id(SharedString::from(format!("alias-suggest-{id}")))
                                .debug_selector(move || selector.clone())
                                .role(gpui::Role::Button)
                                .aria_label(label.clone())
                                .tab_index(0)
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(SP_1)
                                .px(SP_2)
                                .py(px(2.))
                                .border_1()
                                .border_color(theme.border)
                                .rounded(RADIUS_SM)
                                .bg(theme.surface)
                                .text_size(FS_CAPTION)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_wash))
                                .focus_visible(move |s| s.border_color(focus_ring))
                                .child(
                                    div()
                                        .size(px(18.))
                                        .rounded(px(3.))
                                        .overflow_hidden()
                                        .child(icons::student(id, px(18.))),
                                )
                                .child(text(label))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.pick_alias_target_student(&key, window, cx);
                                }))
                        });
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(SP_1)
                            .children(items)
                    });
                div()
                    .mt(SP_1)
                    .flex()
                    .flex_col()
                    .gap(SP_1)
                    .child(status_line)
                    .children(chips)
            });

            let saved_list = (!self.custom_aliases.is_empty()).then(|| {
                let rows =
                    self.custom_aliases
                        .iter()
                        .cloned()
                        .enumerate()
                        .map(|(idx, entry)| {
                            let alias_to_del = entry.alias.clone();
                            let row_sel = format!("custom-alias:{idx}");
                            div()
                                .id(SharedString::from(format!("custom-alias-{idx}")))
                                .debug_selector(move || row_sel.clone())
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(SP_2)
                                .py(SP_1)
                                .border_b_1()
                                .border_color(theme.border)
                                .text_size(FS_SM)
                                .child(
                                    div()
                                        .flex()
                                        .flex_1()
                                        .min_w_0()
                                        .items_center()
                                        .gap(SP_2)
                                        .child(
                                            div()
                                                .flex_none()
                                                .size(px(22.))
                                                .rounded(px(4.))
                                                .overflow_hidden()
                                                .border_1()
                                                .border_color(theme.border)
                                                .child(icons::student(entry.student_id, px(22.))),
                                        )
                                        .child(
                                            text(entry.alias)
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .whitespace_nowrap(),
                                        )
                                        .child(text("→").text_color(theme.muted))
                                        .child(
                                            div()
                                                .truncate()
                                                .text_color(theme.muted)
                                                .child(text(entry.student_label)),
                                        ),
                                )
                                .child(
                                    compact_button(
                                        theme,
                                        &format!("custom-alias-del-{idx}"),
                                        format!("custom-alias-del:{idx}"),
                                        "削除",
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.delete_custom_alias(&alias_to_del, cx);
                                        },
                                    )),
                                )
                        });
                div()
                    .id("custom-alias-list")
                    .debug_selector(|| "custom-alias-list".to_owned())
                    .mt(SP_2)
                    .flex()
                    .flex_col()
                    .children(rows)
            });

            let external_csv_buttons = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(SP_2)
                .mt(SP_2)
                .child(
                    widgets::outlined_button(theme, "sheet-alias-browse", "ファイルを選ぶ…", false)
                        .on_click(cx.listener(|this, _, _, cx| this.browse_sheet_alias_csv(cx))),
                )
                .child(
                    widgets::outlined_button(theme, "sheet-alias-save", "反映", false)
                        .on_click(cx.listener(|this, _, _, cx| this.save_sheet_alias(cx))),
                )
                .child(
                    widgets::outlined_button(theme, "sheet-alias-clear", "クリア", false)
                        .on_click(cx.listener(|this, _, _, cx| this.clear_sheet_alias(cx))),
                );

            div()
                .id("sheet-alias-panel")
                .debug_selector(|| "sheet-alias-panel".to_owned())
                .ml(SP_1)
                .pl(SP_3)
                .mb(SP_3)
                .border_l_2()
                .border_color(theme.border)
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(FS_SM)
                        .font_weight(FontWeight::SEMIBOLD)
                        .mb(px(2.))
                        .child(text("独自の略称を追加")),
                )
                .child(caption(
                    "内蔵データに無い呼び名を登録します（アプリ内に保存され、外部ツール無しで動作します）",
                ))
                .child(add_row)
                .children(target_feedback)
                .children(saved_list)
                .child(
                    div()
                        .mt(SP_3)
                        .pt(SP_3)
                        .border_t_1()
                        .border_color(theme.border)
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(FS_SM)
                                .font_weight(FontWeight::SEMIBOLD)
                                .mb(px(2.))
                                .child(text("外部の辞書 CSV ファイルを併用（任意）")),
                        )
                        .child(caption(
                            "お手元に taikoi2t 形式（正式名,略称）の UTF-8 CSV がある場合のみ指定します",
                        ))
                        .child(input_box(
                            "sheet-alias-csv",
                            Field::SheetAliasCsv,
                            &self.sheet_alias_input,
                        ))
                        .child(external_csv_buttons),
                )
        });

        let data_dir = self.core.places.data_dir();
        let records = self.core.places.database.display().to_string();
        scroll("settings", &self.content)
            .pb(px(56.))
            .child(group(theme, "アップデート", None))
            .child(update)
            .child(group(theme, "テーマ", None))
            .child(div().flex().flex_wrap().gap(SP_1).mb(SP_4).children(themes))
            .child(group(theme, "参考スプレッドシート", None))
            .child(sheet_intro)
            .child(caption(
                "スプレッドシートの URL（Google スプレッドシートまたは CSV）",
            ))
            .child(input_box(
                "sheet-url",
                Field::SheetUrl,
                &self.sheet_url_input,
            ))
            .child(sheet_buttons)
            .children(sheet_status)
            .children(sheet_error)
            .children(sheet_summary)
            .child(alias_toggle)
            .children(alias_panel)
            .child(caption(
                "勝ち報告のみの参考データ（シートの「統計」オフ）の扱い",
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(SP_1)
                    .mb(SP_4)
                    .children(bias_choices),
            )
            .child(group(theme, "記録の保存先", None))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(SP_2)
                    .mb(SP_4)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(200.))
                            .overflow_hidden()
                            .child(widgets::quiet(theme, records).truncate()),
                    )
                    .child(
                        widgets::outlined_button(theme, "open-data-dir", "フォルダを開く", false)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Err(error) = std::fs::create_dir_all(&data_dir) {
                                    this.not_kept =
                                        Some(format!("保存先フォルダを開けません: {error}"));
                                    cx.notify();
                                    return;
                                }
                                (this.system_opener)(&data_dir, cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}

/// External spreadsheet video links for an attack row: muted underlined text that opens
/// in the browser without toggling attack selection.
fn sheet_video_links(
    theme: &Theme,
    id: &str,
    tried: &crate::store::Tried,
    told: bool,
) -> Vec<AnyElement> {
    let videos: Vec<String> = tried
        .sheet
        .as_ref()
        .map(|sheet| {
            sheet
                .video_urls
                .iter()
                .filter(|url| source::of_web(url))
                .take(3)
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let video_count = videos.len();
    videos
        .into_iter()
        .enumerate()
        .map(|(idx, url)| {
            let label = if video_count == 1 {
                "動画".to_owned()
            } else {
                format!("動画{}", idx + 1)
            };
            let selector = format!("video:{id}:{idx}");
            let tip = format!("{url}\n押すとブラウザで開きます。");
            div()
                .id(SharedString::from(format!("video-{id}-{idx}")))
                .debug_selector(move || selector.clone())
                .role(gpui::Role::Link)
                .aria_label(url.clone())
                .tab_index(0)
                .flex_none()
                .whitespace_nowrap()
                .text_color(theme.muted)
                .underline()
                .cursor_pointer()
                .when(told, |link| link.tooltip(widgets::tooltip(tip)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    cx.open_url(&url);
                })
                .child(text(label))
                .into_any_element()
        })
        .collect()
}

/// A group of a page under its heading (body-sm, bold, over a rule), with what stands at the
/// heading's right end.
fn group(theme: &Theme, heading: &str, aside: Option<AnyElement>) -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_between()
        .gap(SP_2)
        .mb(SP_2)
        .pb(SP_1)
        .border_b_1()
        .border_color(theme.border)
        .text_size(FS_SM)
        .font_weight(FontWeight::SEMIBOLD)
        .child(text(heading.to_owned()))
        .children(aside)
}

/// A name as the game draws it, `PLATE` tall.
fn plate_picture(picture: Arc<RenderImage>, wide: f32, label: &str) -> AnyElement {
    div()
        .id(SharedString::from(format!("plate-{label}")))
        .role(gpui::Role::Image)
        .aria_label(label.to_owned())
        .flex_none()
        .child(img(picture).h(PLATE).w(PLATE * wide))
        .into_any_element()
}

/// A student's name, or the student's number where the snapshot does not list one.
fn name_of(names: &HashMap<i64, String>, student: i64) -> String {
    let known = names.get(&student).cloned();
    known.unwrap_or_else(|| format!("生徒#{student}"))
}

/// A student's icon in a square of `size`, the name on a hover; `key` tells it from the
/// window's other icons.
fn face(
    theme: &Theme,
    names: &HashMap<i64, String>,
    key: String,
    student: i64,
    size: Pixels,
) -> gpui::Stateful<gpui::Div> {
    portrait(theme, names, key, student, size, Standing::Plain, true)
}

/// A student's icon as it stands in an attack (see `Standing`). One left out says why on a
/// hover, under the name; the frame and the stroke lie over the picture, as strong as ever.
/// Where the icon has a menu, nothing is `told` on a hover while the menu is open: a hover
/// begun just before the press would come up over the menu.
fn portrait(
    theme: &Theme,
    names: &HashMap<i64, String>,
    key: String,
    student: i64,
    size: Pixels,
    standing: Standing,
    told: bool,
) -> gpui::Stateful<gpui::Div> {
    let name = name_of(names, student);
    let out = match standing {
        Standing::Out(out) => Some(out),
        _ => None,
    };
    let picture = icons::student(student, size);
    let picture = match standing {
        Standing::Plain => picture,
        _ => picture.grayscale(true).opacity(FAINT),
    };
    div()
        .id(SharedString::from(format!("face-{key}")))
        .role(gpui::Role::Image)
        .aria_label(name.clone())
        .when_some(out, |face, out| {
            face.aria_description(view::reasons(out).join("、"))
        })
        .when(told, |face| {
            face.tooltip(widgets::tooltip(match out {
                Some(out) => view::left_out(&name, out),
                None => name,
            }))
        })
        .relative()
        .flex_none()
        .size(size)
        .rounded(RADIUS_SM)
        .overflow_hidden()
        .bg(theme.wash_base)
        .child(picture)
        .when(out.is_some(), |face| {
            let stroke = svg()
                .path("glyph/slash.svg")
                .size_full()
                .text_color(theme.danger);
            face.child(
                div()
                    .absolute()
                    .inset_0()
                    .border_2()
                    .border_color(theme.danger)
                    .rounded(RADIUS_SM)
                    .child(stroke),
            )
        })
}

/// A team as the game lines it up, its icons `size` square: the four strikers, then the two
/// specials apart, each with its place under it. A student supplied from the records, not
/// shown by the game, has a frame of the accent; a place with nobody chosen shows "?".
fn team(
    theme: &Theme,
    names: &HashMap<i64, String>,
    key: &str,
    seats: &[Seat],
    size: Pixels,
) -> gpui::Div {
    let seat = |(at, seat): (usize, &Seat)| {
        let named = seat.student.map(|student| {
            names
                .get(&student)
                .cloned()
                .unwrap_or_else(|| format!("生徒#{student}"))
        });
        let selector = format!("{key}:{}", named.unwrap_or_else(|| "?".to_owned()));
        let picture = match seat.student {
            Some(student) => face(theme, names, format!("{key}-{at}"), student, size)
                .border_1()
                .border_color(if seat.guessed {
                    theme.accent
                } else {
                    theme.border
                })
                .into_any_element(),
            None => div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(size)
                .rounded(RADIUS_SM)
                .border_1()
                .border_dashed()
                .border_color(theme.border)
                .text_color(theme.muted)
                .child("?")
                .into_any_element(),
        };
        // The word fits under an icon of the full size alone; the frame says it too.
        let place = if seat.guessed && seat.student.is_some() && size >= px(SEAT.0) {
            format!("{} 予測", seat.place)
        } else {
            seat.place.to_owned()
        };
        div()
            .debug_selector(move || selector.clone())
            .flex()
            .flex_col()
            .flex_none()
            .items_center()
            .gap(px(2.))
            // The specials stand apart from the strikers.
            .when(at == 4, |seat| seat.ml(SP_3))
            .child(picture)
            .child(
                div()
                    .text_size(FS_CAPTION)
                    .text_color(theme.muted)
                    .whitespace_nowrap()
                    .child(place),
            )
    };
    div()
        .flex()
        .flex_none()
        .gap(SP_2)
        .children(seats.iter().enumerate().map(seat))
}

/// One side of a battle: its role, the mark of the winner, the player (in the room the window
/// leaves, cut where it ends), and the team.
fn side_line(
    theme: &Theme,
    names: &HashMap<i64, String>,
    (battle, role, key): (i64, &'static str, &'static str),
    player: &Shown,
    won: bool,
    team: [i64; 6],
) -> gpui::Div {
    let who = match player {
        Shown::Anonymous => div()
            .text_color(theme.muted)
            .child(text("匿名"))
            .into_any_element(),
        Shown::Named(name) => div()
            .truncate()
            .child(text(name.clone()))
            .into_any_element(),
        Shown::Drawn(picture, wide, player) => {
            plate_picture(picture.clone(), *wide, &format!("プレイヤー#{player}"))
        }
    };
    let faces = team.into_iter().enumerate().map(|(slot, student)| {
        face(
            theme,
            names,
            format!("{battle}-{key}-{slot}"),
            student,
            SMALL,
        )
        .when(slot == 4, |face| face.ml(SP_2))
    });
    div()
        .debug_selector(move || format!("side:{battle}:{key}"))
        .flex()
        .items_center()
        .gap(SP_2)
        .w_full()
        .child(
            div()
                .w(px(32.))
                .flex_none()
                .text_size(FS_CAPTION)
                .text_color(theme.muted)
                .child(role),
        )
        .child(
            div()
                .w(px(36.))
                .flex_none()
                .text_size(FS_SM)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.ok)
                .when(won, |mark| {
                    mark.debug_selector(move || format!("won:{battle}:{key}"))
                        .child("勝ち")
                }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_size(FS_SM)
                .child(who),
        )
        .child(div().flex().flex_none().gap(SP_1).children(faces))
}

/// Speculative deduction info, decoded tentative link, and action handle for an anonymous
/// battle row in History.
struct BattleAnonView {
    side: deduction::BattleSide,
    hint: Option<BattleDeduction>,
    linked: Option<(Shown, Option<Arc<RenderImage>>)>,
    rio: WeakEntity<Rio>,
}

/// A battle of the history: when it was (or, where no row of the game's list told, when it
/// was kept), then the attacker's line over the defender's, the winner's marked, and for
/// anonymous battles a compact deduction hint / tentative-link / memo strip.
fn battle_row(
    theme: &Theme,
    names: &HashMap<i64, String>,
    battle: &Kept,
    attacker: &Shown,
    defender: &Shown,
    anon: Option<BattleAnonView>,
) -> impl IntoElement + use<> {
    let id = battle.id;
    let time_label = match &battle.fought {
        Some(fought) => view::fought_at(fought),
        None => format!("登録 {}", view::kept_at(&battle.seen_at)),
    };

    let (actions, footer): (Option<AnyElement>, Option<AnyElement>) = match anon {
        None => (None, None),
        Some(anon) => {
            let target = TargetKey::Battle {
                battle_id: id,
                side: anon.side,
            };
            let editor_label = format!("戦闘 #{id}（匿名・{}）", anon.side.jp_label());
            let has_link = anon.linked.is_some();
            let note = anon.hint.as_ref().and_then(|h| h.note.clone());
            let has_note = note.is_some();

            let link_btn = {
                let rio = anon.rio.clone();
                let target = target.clone();
                let label = editor_label.clone();
                compact_button(
                    theme,
                    &format!("bt-link-{id}"),
                    format!("battle-link:{id}"),
                    if has_link {
                        "仮変更"
                    } else {
                        "仮紐付け"
                    },
                    false,
                )
                .on_click(move |_, _, cx| {
                    let _ = rio.update(cx, |this, cx| {
                        this.open_link_editor(
                            target.clone(),
                            label.clone(),
                            HistorySub::Records,
                            cx,
                        );
                    });
                })
            };
            let unlink_btn = has_link.then(|| {
                let rio = anon.rio.clone();
                let target = target.clone();
                compact_button(
                    theme,
                    &format!("bt-unlink-{id}"),
                    format!("battle-unlink:{id}"),
                    "解除",
                    false,
                )
                .on_click(move |_, _, cx| {
                    let _ = rio.update(cx, |this, cx| {
                        this.clear_tentative_link(target.clone(), cx);
                    });
                })
            });
            let note_btn = {
                let rio = anon.rio.clone();
                let target = target.clone();
                let label = editor_label;
                compact_button(
                    theme,
                    &format!("bt-note-{id}"),
                    format!("battle-note:{id}"),
                    if has_note { "メモ編集" } else { "メモ" },
                    false,
                )
                .on_click(move |_, window, cx| {
                    let _ = rio.update(cx, |this, cx| {
                        this.open_note_editor(
                            target.clone(),
                            label.clone(),
                            true,
                            HistorySub::Records,
                            window,
                            cx,
                        );
                    });
                })
            };
            let action_bar = div()
                .flex()
                .flex_none()
                .items_center()
                .gap(SP_1)
                .child(link_btn)
                .child(note_btn)
                .into_any_element();

            let rank_swap_text = anon
                .hint
                .as_ref()
                .and_then(|h| h.rank_swap.as_ref())
                .map(deduction::format_rank_swap);
            let front_text = anon.hint.as_ref().and_then(|h| {
                let first = h.front_candidates.first()?;
                let mut s = candidate_brief(first);
                if h.front_candidates.len() > 1 {
                    s.push_str(&format!(" ほか{}件", h.front_candidates.len() - 1));
                }
                Some(s)
            });
            let has_speculative = has_link || rank_swap_text.is_some() || front_text.is_some();

            let footer_el = (has_speculative || note.is_some()).then(|| {
                let link_el = anon.linked.map(|(l_shown, l_avatar)| {
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(SP_1)
                        .child(text("仮:").text_size(FS_CAPTION).text_color(theme.muted))
                        .child(inline_player(
                            theme,
                            &l_shown,
                            l_avatar,
                            Some(format!("battle-link-avatar:{id}")),
                        ))
                        .children(unlink_btn)
                });
                let hint_text = rank_swap_text.or(front_text).map(|hint_str| {
                    div()
                        .truncate()
                        .text_size(FS_CAPTION)
                        .text_color(theme.on_surface)
                        .font_features(theme::tabular())
                        .child(text(hint_str))
                });
                let note_el = note.map(|memo| {
                    div()
                        .truncate()
                        .text_size(FS_CAPTION)
                        .text_color(theme.muted)
                        .child(text(format!("メモ: {memo}")))
                });
                div()
                    .debug_selector(move || format!("battle-hint:{id}"))
                    .flex()
                    .items_center()
                    .gap(SP_2)
                    .h(px(22.))
                    .overflow_hidden()
                    .when(has_speculative, |el| {
                        el.child(speculative_badge(theme, "推定"))
                    })
                    .children(link_el)
                    .children(hint_text)
                    .children(note_el)
                    .into_any_element()
            });

            (Some(action_bar), footer_el)
        }
    };

    div()
        .id(SharedString::from(format!("battle-{id}")))
        .debug_selector(move || format!("battle:{id}"))
        .role(gpui::Role::ListItem)
        .h(BATTLE_ROW)
        .w_full()
        .flex()
        .flex_col()
        .justify_center()
        .gap(px(2.))
        .border_b_1()
        .border_color(theme.border)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(SP_2)
                .child(
                    div()
                        .text_size(FS_CAPTION)
                        .text_color(theme.muted)
                        .font_features(theme::tabular())
                        .child(text(time_label)),
                )
                .children(actions),
        )
        .child(side_line(
            theme,
            names,
            (id, "攻撃", "attack"),
            attacker,
            battle.attacker_won,
            battle.attack,
        ))
        .child(side_line(
            theme,
            names,
            (id, "防衛", "defense"),
            defender,
            !battle.attacker_won,
            battle.defense,
        ))
        .children(footer)
}

/// The box a tab's content scrolls in.
fn scroll(id: &str, handle: &ScrollHandle) -> gpui::Stateful<gpui::Div> {
    div()
        .id(SharedString::from(id.to_owned()))
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(handle)
}

impl Focusable for Rio {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.root_focus.clone()
    }
}

impl Render for Rio {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.images.update(cx, |cache, _| cache.begin_frame());
        self.plates.borrow_mut().begin_frame();
        self.profile_icons.borrow_mut().begin_frame();
        let theme = Theme::get(cx);
        let header = self.header(&theme, cx);
        let failure = match &self.shown.status {
            Status::Failed(message) => Some(widgets::error(&theme, "read-error", message.clone())),
            _ => None,
        };
        let update = self.update_notice(&theme, cx);
        let menu = self.student_menu(&theme, cx);
        let not_kept =
            (self.not_kept.clone()).map(|message| widgets::error(&theme, "keep-error", message));
        let content = if self.settings_open {
            self.settings_page(&theme, window, cx)
        } else {
            match self.tab {
                Tab::Match => self.match_tab(&theme, window, cx),
                Tab::History => self.history_tab(&theme, window, cx),
                Tab::Register => self.register_tab(&theme, window, cx),
            }
        };
        // The toast that tells a registration was taken away offers to put it back.
        let undo = self.undo.is_some().then(|| {
            widgets::outlined_button(&theme, "undo", "元に戻す", false)
                .on_click(cx.listener(|this, _, _, cx| this.put_back(cx)))
        });
        div()
            .id("rio")
            .key_context("Rio")
            .track_focus(&self.root_focus)
            .on_action(cx.listener(|_, _: &FocusNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &FocusPrev, window, cx| window.focus_prev(cx)))
            .on_action(cx.listener(|this, _: &Escape, _, cx| {
                // The menu first (it lies over the page), then the deduction editor, then settings.
                if this.menu.take().is_none() && this.deduction_editor.take().is_none() {
                    this.settings_open = false;
                    this.alias_section_open = None;
                }
                cx.notify();
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.surface)
            .text_color(theme.on_surface)
            .font_family(FONT)
            .text_size(FS_MD)
            .line_height(gpui::relative(1.6))
            .child(header)
            .child(
                div()
                    .id("list")
                    .role(gpui::Role::TabPanel)
                    .aria_label(if self.settings_open {
                        "設定"
                    } else {
                        self.tab.name()
                    })
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .pt(SP_4)
                    .px(SP_3)
                    .children(failure)
                    .children(not_kept)
                    .children(update)
                    // Shared bounded LRU image cache: keeps hot icons across tab switches
                    // while capping CPU RAM and GPUI's GPU atlas to a single page.
                    .child(
                        gpui::image_cache(self.images.clone())
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .child(content),
                    ),
            )
            .children(menu)
            .when_some(self.toast.clone(), |root, toast| {
                root.child(
                    div()
                        .absolute()
                        .left(SP_4)
                        .right(SP_4)
                        .bottom(SP_4)
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .id("toast")
                                .debug_selector(|| "toast".to_owned())
                                .role(gpui::Role::Status)
                                .aria_label(toast.clone())
                                // With a button, what lies under it takes no press of it.
                                .when(undo.is_some(), |toast| toast.occlude())
                                .flex()
                                .items_center()
                                .gap(SP_3)
                                .px(SP_4)
                                .py(SP_2)
                                .border_1()
                                .border_color(theme.border)
                                .rounded(RADIUS_SM)
                                .bg(theme.surface)
                                .text_size(FS_SM)
                                .child(text(toast))
                                .children(undo),
                        ),
                )
            })
    }
}

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", FocusNext, None),
        KeyBinding::new("shift-tab", FocusPrev, None),
        KeyBinding::new("escape", Escape, None),
    ]);
    text_input::bind_keys(cx);
}

/// Where the window opens, when it was `left` on one of `displays` (each by its id in the
/// settings): on that one, where it was and as big; `None` when nothing was kept or that
/// monitor is gone, to open as at first.
pub fn opening_place<D: Copy>(
    left: Option<&Placement>,
    displays: &[(String, D)],
) -> Option<(D, Bounds<Pixels>)> {
    let left = left?;
    let (_, display) = displays.iter().find(|(id, _)| *id == left.display)?;
    let bounds = Bounds::new(
        point(px(left.x as f32), px(left.y as f32)),
        size(px(left.width as f32), px(left.height as f32)),
    );
    Some((*display, bounds))
}

#[cfg(windows)]
fn window_hwnd(window: &Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
        _ => None,
    }
}

#[cfg(not(windows))]
fn window_hwnd(_window: &Window) -> Option<isize> {
    None
}

/// Opens the window over what `core` keeps, its changes signalled on `changes`: where it was
/// left (`opening_place`), or else centred on the primary monitor.
pub fn open(
    core: Arc<Core>,
    changes: mpsc::UnboundedReceiver<()>,
    settings: Settings,
    cx: &mut App,
) -> gpui::WindowHandle<Rio> {
    open_with_bridge(core, changes, settings, None, cx)
}

fn open_with_bridge(
    core: Arc<Core>,
    changes: mpsc::UnboundedReceiver<()>,
    settings: Settings,
    ui_receiver: Option<UiCommandReceiver>,
    cx: &mut App,
) -> gpui::WindowHandle<Rio> {
    let displays: Vec<_> = cx
        .displays()
        .iter()
        .filter_map(|d| Some((d.uuid().ok()?.to_string(), d.id())))
        .collect();
    let (display_id, bounds) = match opening_place(settings.window.as_ref(), &displays) {
        Some((display, bounds)) => (Some(display), bounds),
        None => (
            None,
            Bounds::centered(None, size(px(WINDOW.0), px(WINDOW.1)), cx),
        ),
    };
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(WINDOW_LEAST.0), px(WINDOW_LEAST.1))),
            display_id,
            // Shown without taking the focus from the game being played, as Aoi is.
            focus: false,
            titlebar: Some(TitlebarOptions {
                title: Some("Rio".into()),
                ..Default::default()
            }),
            app_id: Some(crate::app::IDENTIFIER.into()),
            ..Default::default()
        },
        |window, cx| {
            core.live().set_rio_window_hwnd(window_hwnd(window));
            cx.set_global(Theme::chosen(settings.theme, window.appearance()));
            let rio = cx.new(|cx| {
                let mut rio = Rio::new(core, changes, settings, window, cx);
                if let Some(receiver) = ui_receiver {
                    rio.attach_ui_bridge(receiver, window, cx);
                    rio.maybe_auto_sync(cx);
                }
                rio
            });
            rio.focus_handle(cx).focus(window, cx);
            rio
        },
    )
    .expect("the window opens")
}

/// Runs the app: reads the game, and shows what it finds in the window.
pub fn run(places: Places) {
    let settings = Settings::load(&places.settings);
    gpui_platform::application()
        .with_assets(Assets)
        .run(move |cx: &mut App| {
            bind_keys(cx);
            let (changed, changes) = mpsc::unbounded();
            let core = Arc::new(Core::new(places, changed));
            core.watch();
            let live = core.live();
            let (ui_bridge, ui_receiver) = UiBridge::new();
            let mcp_server = std::sync::Mutex::new(crate::http_mcp::start_app_default(
                live.clone(),
                ui_bridge.clone(),
            ));
            let _ = open_with_bridge(core, changes, settings, Some(ui_receiver), cx);
            cx.on_window_closed(move |cx, _| {
                if cx.windows().is_empty() {
                    ui_bridge.close();
                    live.set_rio_window_hwnd(None);
                    if let Ok(mut guard) = mcp_server.lock() {
                        guard.take();
                    }
                    cx.quit();
                }
            })
            .detach();
        });
}

#[cfg(test)]
mod plate_cache_tests {
    use std::{io::Cursor, sync::Arc};

    use gpui::TestAppContext;
    use image::{GrayImage, ImageFormat, Luma};

    use super::{MAX_PLATE_CACHE, PlateCache, theme::Theme};

    fn sample_plate_png(id: u16) -> Vec<u8> {
        let mut img = GrayImage::new(4, 2);
        img.put_pixel(0, 0, Luma([(id & 0xff) as u8]));
        img.put_pixel(1, 0, Luma([(id >> 8) as u8]));
        let mut out = Vec::new();
        img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
            .expect("encode sample plate png");
        out
    }

    #[gpui::test]
    fn plate_cache_preserves_current_frame_and_evicts_next_frame(cx: &mut TestAppContext) {
        let window = cx.add_empty_window();
        let theme = Theme::sumi();
        let over = MAX_PLATE_CACHE + 10;
        let first_png = sample_plate_png(0);
        window.update(|window, cx| {
            let mut cache = PlateCache::default();
            cache.begin_frame();
            let (first_img, _) = cache
                .get_or_insert(&first_png, &theme, window, cx)
                .expect("first plate decodes");
            for i in 1..over {
                let png = sample_plate_png(i as u16);
                cache
                    .get_or_insert(&png, &theme, window, cx)
                    .expect("plate decodes");
            }
            assert_eq!(
                cache.len(),
                over,
                "current-frame plates must not be evicted mid-frame"
            );
            let (first_again, _) = cache
                .get_or_insert(&first_png, &theme, window, cx)
                .expect("first plate still cached");
            assert!(
                Arc::ptr_eq(&first_img, &first_again),
                "first plate stayed pinned within the same frame"
            );

            cache.begin_frame();
            let next_png = sample_plate_png(over as u16);
            cache
                .get_or_insert(&next_png, &theme, window, cx)
                .expect("next plate decodes");
            assert_eq!(
                cache.len(),
                MAX_PLATE_CACHE,
                "previous-frame plates are evicted down to MAX_PLATE_CACHE on the next frame"
            );
            cache.clear(Some(window), cx);
        });
    }
}
