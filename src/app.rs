//! What the window shows and does: the snapshot the reading (`watch`) keeps current, and the
//! window's command (pausing). Made as Aoi's (bluearchive-aoi) `app`: the reading's thread
//! changes the snapshot and signals it, and the window takes a copy on every signal.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
};

use futures::channel::mpsc::UnboundedSender;

use crate::{
    deduce::{DeductionAnnotations, TargetKey, TimedBattle},
    defense::DefenseBattle,
    live::LiveState,
    settings::Settings,
    sheet::{self, SheetBiasPolicy, StudentResolver},
    source::Source,
    store::{
        Amended, Kept, RankingPlayer, RankingSnapshot, Registered, SheetSyncReport, Store, Who,
    },
    tier::Tier,
    update,
    watch::{self, Choice, Opponent, Status, Update},
};

/// SQLite-backed deduction context loaded for the UI (previous ranking session, timed
/// battles, known players for tentative linking, and user memos / tentative links).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeductionData {
    pub me: Option<i64>,
    pub previous_ranking: Option<RankingSnapshot>,
    pub timed_battles: Vec<TimedBattle>,
    pub annotations: DeductionAnnotations,
    pub known_players: Vec<RankingPlayer>,
}

/// Everything the window shows.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub status: Status,
    /// The opponent the game showed last, with what the records counsel.
    pub opponent: Option<Opponent>,
    /// The battles kept, the latest first.
    pub battles: Vec<Kept>,
    /// The students the user keeps out of their attacks (編成NG), by id, ascending.
    pub barred: Vec<i64>,
    /// The students the user sorted into tiers (Tier表), each with its tier, by id.
    pub tiers: Vec<(i64, Tier)>,
    /// The latest recorded top-100 ranking roster with rank changes vs the prior session.
    pub ranking: RankingSnapshot,
}

impl Snapshot {
    /// The window as it starts, before anything is read.
    pub fn starting() -> Self {
        Self {
            status: Status::NoGame,
            opponent: None,
            battles: Vec::new(),
            barred: Vec::new(),
            tiers: Vec::new(),
            ranking: RankingSnapshot::default(),
        }
    }

    /// Takes in what the reading reports.
    pub fn apply(&mut self, status: Status, update: Option<Update>) {
        self.status = status;
        match update {
            Some(Update::Battles(battles)) => self.battles = battles,
            Some(Update::Opponent(opponent)) => self.opponent = Some(opponent),
            Some(Update::Barred(barred)) => self.barred = barred,
            Some(Update::Tiers(tiers)) => self.tiers = tiers,
            Some(Update::Ranking(ranking)) => self.ranking = ranking,
            None => {}
        }
    }
}

/// Where the app keeps the battles and the window's choices.
#[derive(Debug, Clone)]
pub struct Places {
    pub database: PathBuf,
    pub settings: PathBuf,
}

impl Places {
    /// Rio-managed local nickname dictionary (`aliases.csv` beside `settings.json`).
    pub fn aliases_csv(&self) -> PathBuf {
        self.settings.with_file_name("aliases.csv")
    }

    /// Directory containing `rio.db` and `settings.json`.
    pub fn data_dir(&self) -> PathBuf {
        self.database
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
    }
}

/// The app's identifier, the name of its data folder.
pub const IDENTIFIER: &str = "io.github.miyabisun.bluearchive-rio";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The app's data folder: `RIO_DATA_DIR`, or the user's application data
/// (`%APPDATA%\io.github.miyabisun.bluearchive-rio`, beside Aoi's). `RIO_DATA_DIR` starts the
/// app on other records without touching the user's own.
pub fn places() -> Result<Places, String> {
    let dir = match std::env::var_os("RIO_DATA_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => dirs::data_dir()
            .ok_or("保存先のフォルダが分かりません")?
            .join(IDENTIFIER),
    };
    Ok(Places {
        database: dir.join("rio.db"),
        settings: dir.join("settings.json"),
    })
}

/// The app's version and the newer one the latest release brings, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCheck {
    pub current: String,
    pub latest: Option<String>,
}

/// Asks GitHub for the latest release (see `update`); blocks on the network.
pub fn check_update() -> Result<UpdateCheck, String> {
    let tag = update::latest()?;
    Ok(UpdateCheck {
        current: format!("v{VERSION}"),
        latest: update::update_of(&tag, VERSION).map(|u| u.version),
    })
}

/// Puts the latest release in place of the running exe; blocks on the network. The caller
/// starts the new exe and ends this one.
pub fn apply_update() -> Result<(), String> {
    let tag = update::latest()?;
    let update = update::update_of(&tag, VERSION).ok_or("最新のバージョンです")?;
    update::install(&update)
}

/// Starts the exe now in place (the new version) and ends this one at once, as Aoi does:
/// asked to quit through its event loop instead, Aoi's old version once kept its window open
/// beside the new one (2026-11-07). The battles are in SQLite and the settings are written
/// whole or not at all, so nothing is left half kept.
pub fn restart() -> ! {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).spawn();
    }
    std::process::exit(0);
}

/// Why a formation the user registered could not be kept or taken away.
fn not_kept(error: rusqlite::Error) -> String {
    format!("登録した編成を保存できません: {error}")
}

/// What the window works with: the snapshot the reading keeps current, and what the user
/// chose in the window for the reading to mark over the game. Every change is signalled,
/// so the window takes the new snapshot.
pub struct Core {
    latest: Mutex<Arc<Snapshot>>,
    pub places: Places,
    paused: Arc<AtomicBool>,
    overlay: Arc<AtomicBool>,
    chosen: Arc<Mutex<Option<Choice>>>,
    sheet_bias: Arc<AtomicU8>,
    last_sheet_csv: Mutex<Option<(String, String)>>,
    live: LiveState,
    changed: UnboundedSender<()>,
}

impl Core {
    pub fn new(places: Places, changed: UnboundedSender<()>) -> Self {
        let loaded = Settings::load(&places.settings);
        Self {
            latest: Mutex::new(Arc::new(Snapshot::starting())),
            places,
            paused: Arc::new(AtomicBool::new(false)),
            overlay: Arc::new(AtomicBool::new(loaded.overlay)),
            chosen: Arc::default(),
            sheet_bias: Arc::new(AtomicU8::new(loaded.sheet_bias.to_u8())),
            last_sheet_csv: Mutex::default(),
            live: LiveState::new(),
            changed,
        }
    }

    /// Whether the transparent game overlay is currently enabled.
    pub fn overlay_enabled(&self) -> bool {
        self.overlay.load(Ordering::Relaxed)
    }

    /// Enables or disables the transparent game overlay immediately.
    pub fn set_overlay(&self, enabled: bool) {
        self.overlay.store(enabled, Ordering::Relaxed);
    }

    /// Current policy for handling `統計 = FALSE` spreadsheet rows in counsel.
    pub fn sheet_bias(&self) -> SheetBiasPolicy {
        SheetBiasPolicy::from_u8(self.sheet_bias.load(Ordering::Relaxed))
    }

    /// Updates the spreadsheet bias policy and refreshes counsel for any recognized opponent.
    pub fn set_sheet_bias(&self, bias: SheetBiasPolicy) -> Result<(), String> {
        self.sheet_bias.store(bias.to_u8(), Ordering::Relaxed);
        if self.snapshot().opponent.is_none() {
            return Ok(());
        }
        let store = Store::open(&self.places.database).map_err(not_kept)?;
        self.counsel_anew(&store)
    }

    /// Returns the most recent spreadsheet sync report recorded in SQLite, if any.
    pub fn sheet_sync(&self) -> Result<Option<SheetSyncReport>, String> {
        if !self.places.database.exists() {
            return Ok(None);
        }
        let store = Store::open(&self.places.database)
            .map_err(|e| format!("スプレッドシートの取込状況を読めません: {e}"))?;
        store
            .sheet_sync()
            .map_err(|e| format!("スプレッドシートの取込状況を読めません: {e}"))
    }

    /// Parses CSV text from `source_url` (applying optional external alias CSV and Rio's local
    /// `aliases.csv`), stores validated battles in `sheet_battles`, and refreshes counsel.
    pub fn import_sheet_csv(
        &self,
        source_url: &str,
        csv_text: &str,
        alias_csv_path: Option<&str>,
    ) -> Result<SheetSyncReport, String> {
        let mut resolver = StudentResolver::from_students(crate::cached_students());
        if let Some(path) = alias_csv_path
            .map(str::trim)
            .filter(|path| !path.is_empty())
        {
            resolver.apply_alias_file(Path::new(path))?;
        }
        let local_aliases = self.places.aliases_csv();
        if local_aliases.exists() {
            resolver.apply_alias_file(&local_aliases)?;
        }
        let parsed = sheet::parse_sheet(csv_text, &resolver)?;
        if let Some(dir) = self.places.database.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("データベースのフォルダを作れません: {e}"))?;
        }
        let fail = |e: rusqlite::Error| format!("スプレッドシートを保存できません: {e}");
        let store = Store::open(&self.places.database).map_err(fail)?;
        let report = store
            .import_sheet_battles(source_url, &parsed, watch::clock())
            .map_err(fail)?;
        *self
            .last_sheet_csv
            .lock()
            .unwrap_or_else(PoisonError::into_inner) =
            Some((source_url.to_owned(), csv_text.to_owned()));
        self.counsel_anew(&store)?;
        Ok(report)
    }

    /// Re-parses the most recently downloaded spreadsheet CSV in memory when its URL matches
    /// `expected_url`, allowing dictionary edits to apply immediately (even offline).
    pub fn reimport_cached_sheet(
        &self,
        expected_url: &str,
        alias_csv_path: Option<&str>,
    ) -> Option<Result<SheetSyncReport, String>> {
        let cached = self
            .last_sheet_csv
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()?;
        (cached.0 == expected_url)
            .then(|| self.import_sheet_csv(&cached.0, &cached.1, alias_csv_path))
    }

    /// Removes all imported spreadsheet battles and refreshes counsel for any shown opponent.
    pub fn clear_sheet_data(&self) -> Result<(), String> {
        *self
            .last_sheet_csv
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        if !self.places.database.exists() {
            return Ok(());
        }
        let fail = |e: rusqlite::Error| format!("スプレッドシートの記録を消せません: {e}");
        let store = Store::open(&self.places.database).map_err(fail)?;
        store.clear_sheet_battles().map_err(fail)?;
        self.counsel_anew(&store)
    }

    /// Shared live observation handle for on-demand MCP state and screenshot queries.
    pub fn live(&self) -> LiveState {
        self.live.clone()
    }

    /// Takes what the user chose against an opponent (`None`: nothing), for the window to
    /// show and the reading to mark.
    pub fn choose(&self, choice: Option<Choice>) {
        self.live.set_choice(choice.as_ref());
        *self.chosen.lock().unwrap_or_else(PoisonError::into_inner) = choice;
        let _ = self.changed.unbounded_send(());
    }

    /// Bars a student from the user's attacks (編成NG) or lets the student back in, kept
    /// with the records (see `sorted`). The student's tier stays as it is.
    pub fn bar(&self, student: i64, barred: bool) -> Result<(), String> {
        self.sorted(student, barred, |store| store.bar(student, barred))
    }

    /// Puts a student into a tier, out of the one the student was in; `None` takes the
    /// student out of the tiers. Whether the student is barred stays as it is.
    pub fn rank(&self, student: i64, tier: Option<Tier>) -> Result<(), String> {
        self.sorted(student, false, |store| store.rank(student, tier))
    }

    /// Keeps a change to where a student stands, and shows the tiers and those barred as
    /// the records have them now. An attack chosen with a student now `barred` is given
    /// up, its defense kept: nobody the user cannot send is marked over the game.
    fn sorted(
        &self,
        student: i64,
        barred: bool,
        change: impl FnOnce(&Store) -> rusqlite::Result<()>,
    ) -> Result<(), String> {
        let records = |error: rusqlite::Error| format!("Tier と編成NG を保存できません: {error}");
        let store = Store::open(&self.places.database).map_err(records)?;
        change(&store).map_err(records)?;
        let (out, tiers) = (
            store.barred().map_err(records)?,
            store.tiers().map_err(records)?,
        );
        if barred
            && let Some(choice) = self.chosen()
            && choice.attack.is_some_and(|team| team.contains(&student))
        {
            let attack = None;
            self.choose(Some(Choice { attack, ..choice }));
        }
        self.update(|snapshot| (snapshot.barred, snapshot.tiers) = (out, tiers));
        Ok(())
    }

    /// The formations registered, the one registered last first, as the records have them
    /// now: an agent may have changed them (`mcp`).
    pub fn registered(&self) -> Result<Vec<Registered>, String> {
        let store = Store::open(&self.places.database).map_err(not_kept)?;
        store.registered().map_err(not_kept)
    }

    /// The battles where the user defended, latest first, for defense research.
    pub fn defense_battles(&self) -> Result<Vec<DefenseBattle>, String> {
        let failed = |error: rusqlite::Error| format!("防衛履歴を読み込めません: {error}");
        let store = Store::open(&self.places.database).map_err(failed)?;
        store.defense_battles().map_err(failed)
    }

    /// The latest recorded top-100 ranking roster with rank changes vs the prior session.
    pub fn latest_ranking(&self) -> Result<RankingSnapshot, String> {
        if !self.places.database.exists() {
            return Ok(RankingSnapshot::default());
        }
        let failed = |error: rusqlite::Error| format!("ランキングを読み込めません: {error}");
        let store = Store::open(&self.places.database).map_err(failed)?;
        store.latest_ranking().map_err(failed)
    }

    /// Loads previous ranking, timed battles, known players, and user deduction annotations.
    pub fn deduction_data(&self) -> Result<DeductionData, String> {
        if !self.places.database.exists() {
            return Ok(DeductionData::default());
        }
        let failed = |error: rusqlite::Error| format!("推理データを読み込めません: {error}");
        let store = Store::open(&self.places.database).map_err(failed)?;
        Ok(DeductionData {
            me: store.me().map_err(failed)?,
            previous_ranking: store.previous_ranking().map_err(failed)?,
            timed_battles: store.timed_battles().map_err(failed)?,
            annotations: store.deduction_annotations().map_err(failed)?,
            known_players: store.known_players().map_err(failed)?,
        })
    }

    /// Saves or clears a user memo in `deduction_notes` (never touches `players` / `battles`).
    pub fn set_deduction_note(&self, target: &TargetKey, note: &str) -> Result<(), String> {
        let failed = |error: rusqlite::Error| format!("メモを保存できません: {error}");
        let store = Store::open(&self.places.database).map_err(failed)?;
        store.set_deduction_note(target, note).map_err(failed)
    }

    /// Deletes a user memo from `deduction_notes`.
    pub fn clear_deduction_note(&self, target: &TargetKey) -> Result<(), String> {
        let failed = |error: rusqlite::Error| format!("メモを削除できません: {error}");
        let store = Store::open(&self.places.database).map_err(failed)?;
        store.clear_deduction_note(target).map_err(failed)?;
        Ok(())
    }

    /// Saves or updates a reversible tentative player link in `tentative_links`
    /// (never writes to `players` or `battles`).
    pub fn set_tentative_link(&self, target: &TargetKey, player_id: i64) -> Result<bool, String> {
        let failed = |error: rusqlite::Error| format!("仮紐付けを保存できません: {error}");
        let store = Store::open(&self.places.database).map_err(failed)?;
        store.set_tentative_link(target, player_id).map_err(failed)
    }

    /// Removes a tentative player link from `tentative_links`.
    pub fn clear_tentative_link(&self, target: &TargetKey) -> Result<(), String> {
        let failed = |error: rusqlite::Error| format!("仮紐付けを解除できません: {error}");
        let store = Store::open(&self.places.database).map_err(failed)?;
        store.clear_tentative_link(target).map_err(failed)?;
        Ok(())
    }

    /// Reads a single registered formation by its record id.
    pub fn registration(&self, id: i64) -> Result<Option<Registered>, String> {
        let store = Store::open(&self.places.database).map_err(not_kept)?;
        store.registration(id).map_err(not_kept)
    }

    /// Changes the registrations in the records, and asks them anew what they counsel
    /// against the opponent shown.
    fn registering<T>(
        &self,
        change: impl FnOnce(&Store) -> rusqlite::Result<T>,
    ) -> Result<T, String> {
        let store = Store::open(&self.places.database).map_err(not_kept)?;
        let done = change(&store).map_err(not_kept)?;
        self.counsel_anew(&store)?;
        Ok(done)
    }

    /// Registers an attack as told to win against a defense, returning `(id, is_new)` and
    /// refreshing live counsel for any currently recognized opponent.
    pub fn register_with_id(
        &self,
        attack: [i64; 6],
        defense: [i64; 6],
        source: &Source,
    ) -> Result<(i64, bool), String> {
        self.registering(|store| store.register(attack, defense, source))
    }

    /// Registers an attack as told to win against a defense, with what it was told with;
    /// whether it is new.
    pub fn register(
        &self,
        attack: [i64; 6],
        defense: [i64; 6],
        source: &Source,
    ) -> Result<bool, String> {
        self.register_with_id(attack, defense, source)
            .map(|(_, new)| new)
    }

    /// Changes a registration's teams and what it was told with.
    pub fn amend(
        &self,
        id: i64,
        attack: [i64; 6],
        defense: [i64; 6],
        source: &Source,
    ) -> Result<Amended, String> {
        self.registering(|store| store.amend(id, attack, defense, source))
    }

    /// Takes a registration away: what it was, to put back (`restore`).
    pub fn forget(&self, id: i64) -> Result<Option<Registered>, String> {
        self.registering(|store| store.forget(id))
    }

    /// Puts a registration taken away back as it was; `false` where its teams were
    /// registered anew since.
    pub fn restore(&self, registered: &Registered) -> Result<bool, String> {
        self.registering(|store| store.restore(registered))
    }

    /// Takes a registered attack against a defense away again: what it was, if it was.
    pub fn unregister(
        &self,
        attack: [i64; 6],
        defense: [i64; 6],
    ) -> Result<Option<Registered>, String> {
        self.registering(|store| store.unregister(attack, defense))
    }

    /// Asks the records anew what they counsel against the opponent shown.
    fn counsel_anew(&self, store: &Store) -> Result<(), String> {
        let Some(mut opponent) = self.snapshot().opponent else {
            return Ok(());
        };
        let (front, who) = (opponent.front, Who::of(opponent.name.as_ref()));
        opponent.counsel = store
            .counsel_with(&front, who, watch::clock(), self.sheet_bias())
            .map_err(not_kept)?;
        self.live.set_opponent(Some(&opponent));
        self.update(|snapshot| snapshot.opponent = Some(opponent));
        Ok(())
    }

    /// What the user chose last.
    pub fn chosen(&self) -> Option<Choice> {
        self.chosen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Starts reading the game.
    pub fn watch(self: &Arc<Self>) {
        let core = Arc::downgrade(self);
        watch::start_observing(
            self.places.database.clone(),
            self.paused.clone(),
            self.overlay.clone(),
            self.chosen.clone(),
            self.sheet_bias.clone(),
            self.live.clone(),
            move |status, update| {
                if let Some(core) = core.upgrade() {
                    core.update(|snapshot| snapshot.apply(status, update));
                }
            },
        );
    }

    /// Changes the snapshot and signals it.
    pub fn update(&self, change: impl FnOnce(&mut Snapshot)) {
        let mut guard = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        change(Arc::make_mut(&mut guard));
        let _ = self.changed.unbounded_send(());
    }

    /// Shared handle to the current snapshot without deep-cloning battles or plates.
    pub fn snapshot_shared(&self) -> Arc<Snapshot> {
        Arc::clone(&self.latest.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// The snapshot now.
    pub fn snapshot(&self) -> Snapshot {
        (**self.latest.lock().unwrap_or_else(PoisonError::into_inner)).clone()
    }

    /// Whether reading is currently paused.
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// Pauses reading the game, or resumes it. The status says so at once; resumed, the
    /// reading tells where it stands with its next frame.
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
        self.live.set_paused(paused);
        self.update(|snapshot| {
            snapshot.status = if paused {
                Status::Paused
            } else {
                Status::NoGame
            };
        });
    }
}

/// Runs the app: reads the game, and shows what it finds in the window.
pub fn run() {
    update::clean_up();
    let places = places().expect("the app's folder is known");
    crate::ui::run(places);
}

#[cfg(test)]
mod tests {
    use super::Snapshot;
    use crate::{
        opponent::Front,
        store::Counsel,
        watch::{Opponent, Screen, Status, Update},
    };

    #[test]
    fn what_the_reading_reports_is_taken_in() {
        let mut snapshot = Snapshot::starting();
        let opponent = Opponent {
            front: Front {
                first: 1,
                specials: [2, 3],
            },
            name: None,
            counsel: Counsel::default(),
            held: None,
        };
        let watching = Status::Watching(Some(Screen::Opponent));
        snapshot.apply(watching.clone(), Some(Update::Opponent(opponent.clone())));
        assert_eq!(snapshot.opponent, Some(opponent.clone()));
        // The dialog closes: the opponent stays to look at.
        snapshot.apply(Status::Watching(None), None);
        assert_eq!(snapshot.status, Status::Watching(None));
        assert_eq!(snapshot.opponent, Some(opponent));
        snapshot.apply(Status::Watching(None), Some(Update::Battles(Vec::new())));
        assert!(snapshot.battles.is_empty());
    }

    #[test]
    fn core_overlay_defaults_to_off_and_loads_saved_choice() {
        use super::{Core, Places};
        use crate::settings::Settings;
        use futures::channel::mpsc;

        let dir = std::env::temp_dir().join(format!("rio-core-overlay-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let places = Places {
            database: dir.join("rio.db"),
            settings: dir.join("settings.json"),
        };

        let (tx, _rx) = mpsc::unbounded();
        let core = Core::new(places.clone(), tx);
        assert!(!core.overlay_enabled(), "overlay defaults to off");
        core.set_overlay(true);
        assert!(core.overlay_enabled(), "set_overlay enables immediately");
        core.set_overlay(false);
        assert!(!core.overlay_enabled(), "set_overlay disables immediately");

        let saved = Settings {
            overlay: true,
            ..Settings::default()
        };
        saved.save(&places.settings).unwrap();
        let (tx, _rx) = mpsc::unbounded();
        let reloaded = Core::new(places, tx);
        assert!(
            reloaded.overlay_enabled(),
            "persisted overlay choice is loaded on startup"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
