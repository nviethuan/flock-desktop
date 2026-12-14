//! Personal todos from the Voca Admin API.
//!
//! This module is deliberately separate from `settings.rs`: clock settings are a local,
//! offline-first model, while todos are remote state that must never make the clocks fail.
//!
//! - Non-secret connection data and the pinned widget live in `todos.json`.
//! - The API key and secret live in the OS credential store (macOS Keychain, Windows
//!   Credential Manager, Linux Secret Service) and are never written to disk by Flock.
//! - HTTP happens in Rust, so the webview never sees credentials and the CSP stays closed.
//!
//! The API is authenticated as an Application (`x-api-key` + `x-api-secret`) with an
//! explicit `delegateUsn` on the server; ownership is always derived server-side and no
//! request carries a user id. See `docs/flock-desktop-todos-integration.md`.

use std::{
    collections::HashSet,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

use chrono::{
    DateTime, Datelike, Days, Local, LocalResult, NaiveDate, NaiveTime, SecondsFormat, TimeZone,
    Utc,
};
use keyring::Entry;
use reqwest::{Client, Method};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use tauri::{
    AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent,
};
use tauri_plugin_store::StoreExt;

use crate::settings::SettingsState;
use crate::{tray, win};

/// Connection config plus the pinned widget. Separate from `settings.json` on purpose.
pub const CONFIG_FILE: &str = "todos.json";
const CONFIG_KEY: &str = "todos";

pub const DEFAULT_API_URL: &str = "https://www.huannguyen.blog/api/todos";

/// A standard office day, used until the user saves their own hours.
const DEFAULT_WORK_TIME_START: &str = "08:00";
const DEFAULT_WORK_TIME_END: &str = "17:00";

/// Sent whenever the connection, the list or the widget changes.
pub const TODOS_CHANGED: &str = "todos://changed";

/// Every todo widget window is labelled `todo-<todo id>`, so many can coexist.
pub const TODO_WIDGET_PREFIX: &str = "todo-";

fn widget_label(todo_id: &str) -> String {
    format!("{TODO_WIDGET_PREFIX}{todo_id}")
}

/// Whether the desktop widgets belong on screen. The tray's Hide/Show switch owns this, so a
/// widget whose `startAt` arrives while the desktop is hidden waits for the next show.
static DESKTOP_VISIBLE: AtomicBool = AtomicBool::new(true);

fn desktop_visible() -> bool {
    DESKTOP_VISIBLE.load(Ordering::Relaxed)
}

/// Hides or re-shows every todo widget with the tray's global switch. Showing runs the same
/// start-time pass as the watcher, so a widget whose `startAt` has not arrived stays hidden.
pub fn set_widgets_visible(app: &AppHandle, visible: bool) {
    DESKTOP_VISIBLE.store(visible, Ordering::Relaxed);
    if visible {
        reconcile_widget(app);
        // Without credentials there is no cached list to schedule against: just bring the
        // windows back, exactly as they were.
        if !app.state::<TodosState>().config().has_credentials {
            // Widgets hidden from their own switch keep their window closed here too.
            let hidden: Vec<String> = app
                .state::<TodosState>()
                .config()
                .widgets
                .iter()
                .filter(|widget| widget.hidden)
                .map(|widget| widget_label(&widget.todo_id))
                .collect();
            for window in widget_windows(app) {
                if hidden.iter().any(|label| label == window.label()) {
                    continue;
                }
                let _ = window.show();
            }
        }
        return;
    }
    for window in widget_windows(app) {
        let _ = window.hide();
    }
}

/// Every todo widget on the desktop, for the app-wide window switches.
pub fn widget_windows(app: &AppHandle) -> Vec<WebviewWindow> {
    app.webview_windows()
        .into_iter()
        .filter(|(label, _)| label.starts_with(TODO_WIDGET_PREFIX))
        .map(|(_, window)| window)
        .collect()
}

const KEYRING_SERVICE: &str = "com.flock.clock.todos";
const KEYRING_KEY: &str = "api-key";
const KEYRING_SECRET: &str = "api-secret";

/// The widget card in CSS pixels: the size the design gives it, whatever the scale.
const WIDGET_CARD_WIDTH: f64 = 344.0;
const WIDGET_CARD_HEIGHT: f64 = 156.0;
/// Breathing room between the card and the window edge.
const WIDGET_CARD_INSET: f64 = 8.0;
/// Animation headroom on top of that inset. The arrival animation pushes the widget past its
/// resting box (rubberBand peaks at a 1.25 scale, jello skews by 12.5°), and a webview clips
/// at the window edge, so without it the effect is cut off and only a faint squash is left.
const WIDGET_ANIMATION_MARGIN: f64 = 44.0;
/// Transparent room the window keeps on every side — and the value `.todo-widget` pads with.
/// The window carries it in its URL (`?halo=`), so the window size and the card's padding are
/// the same number and cannot drift apart.
const WIDGET_HALO: f64 = WIDGET_CARD_INSET + WIDGET_ANIMATION_MARGIN;
const WIDGET_BOUNDS_PERSIST_INTERVAL: Duration = Duration::from_millis(900);
/// Cascade step for widgets without a saved slot, and how far the cascade is tried.
const WIDGET_CASCADE_STEP: i32 = 26;
const WIDGET_CASCADE_STEPS: i32 = 24;
/// Margin kept against the monitor edges when a free slot is searched for.
const WIDGET_SCREEN_MARGIN: i32 = 16;

const MAX_TITLE_CHARS: usize = 300;
const MAX_DURATION_SECONDS: i64 = 31_536_000;
const DEFAULT_WIDGET_COLOR: &str = "#f3f7ff";
/// Animation played when a widget opens at its `startAt`; `none` disables it.
const DEFAULT_WIDGET_ATTENTION: &str = "rubberBand";
/// The widget card is drawn at `WIDGET_CARD_WIDTH × WIDGET_CARD_HEIGHT` CSS pixels times
/// this factor.
const WIDGET_SCALE_MIN: f64 = 0.6;
const WIDGET_SCALE_MAX: f64 = 2.0;
const DEFAULT_WIDGET_SCALE: f64 = 1.0;

/// The longest the watcher goes without checking the cached list against `startAt`, without
/// touching the network. A check is normally aimed at the next start time instead.
const START_CHECK_INTERVAL: Duration = Duration::from_secs(60);
/// Added to the wait for the next start time, so the check runs just after it rather than a
/// hair before it (and finds the todo already started).
const START_CHECK_SLACK: Duration = Duration::from_millis(250);
/// Wait before retrying a list load that failed (offline, expired credentials), so an
/// unloaded list is not requested on every start-time check.
const LIST_LOAD_RETRY: Duration = Duration::from_secs(300);
/// A non-forced refresh reuses one that finished this recently; widget windows open in a
/// burst, and the list is shared by all of them.
const REFRESH_DEDUPE: Duration = Duration::from_millis(2500);
/// Unpinned todos remembered so a poll does not bring their widget straight back.
const MAX_AUTO_DISMISSED: usize = 50;
/// Removed widgets of repeating todos, remembered per occurrence.
const MAX_REPEAT_DISMISSED: usize = 50;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoError {
    /// HTTP status, or 0 for local validation/transport failures.
    pub status: u16,
    pub message: String,
}

impl TodoError {
    fn local(message: impl Into<String>) -> Self {
        Self {
            status: 0,
            message: message.into(),
        }
    }

    fn validation(message: impl Into<String>) -> Self {
        Self {
            status: 400,
            message: message.into(),
        }
    }

    fn unauthorized(message: impl Into<String>) -> Self {
        Self {
            status: 401,
            message: message.into(),
        }
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: 404,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Todo {
    pub id: String,
    pub title: String,
    /// ISO-8601 moment when the todo should begin; `None` means no start time.
    pub start_at: Option<String>,
    /// Id of the todo this one starts after; the server derives `start_at` from the
    /// predecessor's deadline, so this is the chain link the panel edits.
    pub start_after_id: Option<String>,
    /// `none`, `seconds`, `hms` or `at`.
    pub schedule_mode: String,
    pub duration_seconds: Option<i64>,
    /// ISO-8601 deadline, normally UTC.
    pub due_at: Option<String>,
    pub is_completed: bool,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

impl Default for Todo {
    fn default() -> Self {
        Self {
            id: String::new(),
            title: String::new(),
            start_at: None,
            start_after_id: None,
            schedule_mode: "none".to_string(),
            duration_seconds: None,
            due_at: None,
            is_completed: false,
            created_at: None,
            updated_at: None,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TodoInput {
    pub title: String,
    pub schedule_mode: Option<String>,
    pub duration_seconds: Option<i64>,
    pub due_at: Option<String>,
    /// `None`/empty clears the stored start time, which the API accepts as `null`.
    pub start_at: Option<String>,
    /// The chain link: `None` keeps the stored chain (the field is left out of the request),
    /// `Some(None)` detaches it (`startAfterId: null`), `Some(Some(id))` starts this todo
    /// after that one. A double option is needed because an omitted field and an explicit
    /// `null` mean different things to the API.
    #[serde(default, deserialize_with = "deserialize_some")]
    pub start_after_id: Option<Option<String>>,
}

/// Distinguishes a missing field from an explicit `null` in a JSON body.
fn deserialize_some<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TodoWidgetSettings {
    pub todo_id: String,
    /// Opened by the todo's `startAt` instead of the user pinning it.
    pub auto: bool,
    /// Hidden from the desktop by this widget's own switch: the entry keeps its look and its
    /// spot, and the start-time check leaves the window closed until it is shown again.
    pub hidden: bool,
    /// Size factor for the whole widget, `WIDGET_SCALE_MIN..=WIDGET_SCALE_MAX`.
    pub scale: f64,
    /// This widget's own opacity (one of `settings::OPACITY_STEPS`), so widgets can fade
    /// apart. Zero means "follow the app-wide opacity" and is the default.
    pub opacity: u8,
    /// Opening animation: `rubberBand`, `jello` or `none`.
    pub attention: String,
    /// True from an automatic opening until the user first hovers the widget.
    pub attention_pending: bool,
    /// Physical screen position of the card the user sees — not of the transparent window
    /// around it, whose halo follows the scale. `None` centres the widget on first pin.
    pub x: Option<i32>,
    pub y: Option<i32>,
    /// `#rrggbb` for the countdown and its glow.
    pub color: String,
    pub neon: bool,
    pub backdrop: bool,
}

impl Default for TodoWidgetSettings {
    fn default() -> Self {
        Self {
            todo_id: String::new(),
            auto: false,
            hidden: false,
            scale: DEFAULT_WIDGET_SCALE,
            opacity: 0,
            attention: DEFAULT_WIDGET_ATTENTION.to_string(),
            attention_pending: false,
            x: None,
            y: None,
            color: DEFAULT_WIDGET_COLOR.to_string(),
            // Flat text by default: the glow is opt-in from Settings → Todos.
            neon: false,
            backdrop: true,
        }
    }
}

/// A todo that comes back on the same local weekdays instead of running once, like an alarm.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TodoRepeat {
    pub todo_id: String,
    /// Local weekdays the widget opens on, `0` = Sunday … `6` = Saturday.
    pub days: Vec<u8>,
}

impl Default for TodoRepeat {
    fn default() -> Self {
        Self {
            todo_id: String::new(),
            days: Vec::new(),
        }
    }
}

/// The working hours the widget counts in: off means every hour of every day counts.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TodoWorkTime {
    pub enabled: bool,
    /// Local `HH:MM` the working day starts.
    pub start: String,
    /// Local `HH:MM` the working day ends.
    pub end: String,
    /// Local weekdays that count, `0` = Sunday … `6` = Saturday.
    pub days: Vec<u8>,
}

impl Default for TodoWorkTime {
    fn default() -> Self {
        Self {
            enabled: false,
            start: DEFAULT_WORK_TIME_START.to_string(),
            end: DEFAULT_WORK_TIME_END.to_string(),
            days: vec![1, 2, 3, 4, 5],
        }
    }
}

/// A repeating todo's widget the user removed: only that occurrence stays closed, and the
/// next weekday opens it again.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RepeatDismissal {
    pub todo_id: String,
    /// ISO-8601 instant of the occurrence that was removed.
    pub occurrence: String,
}

impl Default for RepeatDismissal {
    fn default() -> Self {
        Self {
            todo_id: String::new(),
            occurrence: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TodoConfig {
    pub api_url: String,
    /// Last four characters of the saved key, for display only.
    pub key_hint: String,
    /// Whether a key/secret pair is expected in the OS credential store.
    pub has_credentials: bool,
    /// Every widget on the desktop, one per todo; there is no count limit.
    pub widgets: Vec<TodoWidgetSettings>,
    /// Single-widget store kept only to migrate older installs; never written back.
    #[serde(default, skip_serializing)]
    pub widget: Option<TodoWidgetSettings>,
    /// Last look and position, reused when a timed todo opens a widget by itself.
    pub last_widget: Option<TodoWidgetSettings>,
    /// Todos whose automatic widget the user removed, so polling leaves them alone.
    pub auto_dismissed: Vec<String>,
    /// Weekday loops, one entry per repeating todo; no entry means “once”.
    pub repeats: Vec<TodoRepeat>,
    /// The working hours a countdown counts in, when the user turns it on.
    pub work_time: TodoWorkTime,
    /// Widgets of repeating todos the user removed, for that occurrence only.
    pub repeat_dismissed: Vec<RepeatDismissal>,
    /// `true` once the saved widget spots are the card's corner instead of the window origin.
    /// Stores written before the animation halo lack it and are shifted once on load.
    pub card_origins: bool,
}

impl Default for TodoConfig {
    fn default() -> Self {
        Self {
            api_url: DEFAULT_API_URL.to_string(),
            key_hint: String::new(),
            has_credentials: false,
            widgets: Vec::new(),
            widget: None,
            last_widget: None,
            auto_dismissed: Vec::new(),
            repeats: Vec::new(),
            work_time: TodoWorkTime::default(),
            repeat_dismissed: Vec::new(),
            card_origins: false,
        }
    }
}

/// A config that never held saved bounds: it is already in the card-origin world.
fn fresh_config() -> TodoConfig {
    TodoConfig {
        card_origins: true,
        ..TodoConfig::default()
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TodosSnapshot {
    pub config: TodoConfig,
    pub todos: Vec<Todo>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TodoConfigPatch {
    pub api_url: Option<String>,
    /// Key id and secret are written together, and never echoed back.
    pub api_key: Option<String>,
    pub api_secret: Option<String>,
    pub clear_credentials: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TodoWidgetPatch {
    pub color: Option<String>,
    pub neon: Option<bool>,
    pub backdrop: Option<bool>,
    pub scale: Option<f64>,
    pub attention: Option<String>,
}

struct Credentials {
    key: String,
    secret: String,
}

pub struct TodosState {
    config: Mutex<TodoConfig>,
    todos: Mutex<Vec<Todo>>,
    credentials: Mutex<Option<Credentials>>,
    last_persist: Mutex<Instant>,
    refresh_in_flight: AtomicBool,
    last_refresh: Mutex<Option<Instant>>,
    /// Whether this session has loaded a list; the start-time check is meaningless without one.
    list_loaded: AtomicBool,
    last_list_load: Mutex<Option<Instant>>,
}

impl TodosState {
    pub fn new(config: TodoConfig) -> Self {
        Self {
            config: Mutex::new(config),
            todos: Mutex::new(Vec::new()),
            credentials: Mutex::new(None),
            last_persist: Mutex::new(Instant::now()),
            refresh_in_flight: AtomicBool::new(false),
            last_refresh: Mutex::new(None),
            list_loaded: AtomicBool::new(false),
            last_list_load: Mutex::new(None),
        }
    }

    pub fn snapshot(&self) -> TodosSnapshot {
        TodosSnapshot {
            config: self.config(),
            todos: self.list(),
        }
    }

    pub fn config_snapshot(&self) -> TodoConfig {
        self.config()
    }

    fn config(&self) -> TodoConfig {
        match self.config.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    fn list(&self) -> Vec<Todo> {
        match self.todos.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    fn list_loaded(&self) -> bool {
        self.list_loaded.load(Ordering::Relaxed)
    }

    fn mark_list_loaded(&self) {
        self.list_loaded.store(true, Ordering::Relaxed);
    }

    /// The list is about to be cleared (disconnect), so the next check has to load a new one.
    fn forget_list(&self) {
        self.list_loaded.store(false, Ordering::Relaxed);
        let mut last = match self.last_list_load.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        *last = None;
    }

    /// Reserves the next background list load. A failed one is not retried on every
    /// start-time check, only after `LIST_LOAD_RETRY`.
    fn claim_list_load(&self) -> bool {
        let mut last = match self.last_list_load.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if last.is_some_and(|at| at.elapsed() < LIST_LOAD_RETRY) {
            return false;
        }
        *last = Some(Instant::now());
        true
    }

    fn edit_config<F: FnOnce(&mut TodoConfig)>(&self, edit: F) -> TodoConfig {
        let mut guard = match self.config.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        edit(&mut guard);
        normalize(&mut guard);
        guard.clone()
    }

    fn edit_todos<F: FnOnce(&mut Vec<Todo>)>(&self, edit: F) {
        let mut guard = match self.todos.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        edit(&mut guard);
    }

    fn cached_credentials(&self) -> Option<(String, String)> {
        let guard = match self.credentials.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard
            .as_ref()
            .map(|credentials| (credentials.key.clone(), credentials.secret.clone()))
    }

    fn set_credentials(&self, credentials: Option<Credentials>) {
        let mut guard = match self.credentials.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        *guard = credentials;
    }

    /// Claims the one shared list refresh. A non-forced caller joins an in-flight refresh
    /// (or one that just finished) and reads the result through `TODOS_CHANGED`, so five
    /// widget windows opening together cost one API request, not five.
    fn claim_refresh(&self, force: bool) -> bool {
        if !force {
            let last = match self.last_refresh.lock() {
                Ok(guard) => *guard,
                Err(poisoned) => *poisoned.into_inner(),
            };
            if last.is_some_and(|at| at.elapsed() < REFRESH_DEDUPE) {
                return false;
            }
        }
        self.refresh_in_flight
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    fn finish_refresh(&self, success: bool) {
        if success {
            let mut last = match self.last_refresh.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            *last = Some(Instant::now());
        }
        self.refresh_in_flight.store(false, Ordering::SeqCst);
    }

    /// Makes the next refresh call the API even if one just finished, e.g. after the saved
    /// identity or the local list changed.
    fn invalidate_refresh(&self) {
        let mut last = match self.last_refresh.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        *last = None;
    }

    fn should_persist(&self) -> bool {
        let mut last = match self.last_persist.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if last.elapsed() < WIDGET_BOUNDS_PERSIST_INTERVAL {
            return false;
        }
        *last = Instant::now();
        true
    }
}

pub fn load(app: &AppHandle) -> TodoConfig {
    let Ok(store) = app.store(CONFIG_FILE) else {
        eprintln!("flock: could not open the todos config, using defaults");
        return fresh_config();
    };
    let Some(value) = store.get(CONFIG_KEY) else {
        return fresh_config();
    };
    // Read the raw JSON before it is consumed: only the entries that carry an `opacity` field
    // have a per-widget choice, and the rest must keep the 100% they were saved with.
    let saved_opacity = stored_opacity_fields(&value);
    let mut config: TodoConfig = match serde_json::from_value(value) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("flock: ignoring unreadable todos config: {error}");
            fresh_config()
        }
    };
    normalize(&mut config);
    let mut save = false;
    if !config.card_origins {
        let moved = migrate_card_origins(app, &mut config);
        if moved > 0 {
            eprintln!("flock: moved {moved} saved widget spots to the card's corner");
        }
        // Save the shifted spots and the marker together: a second pass would move them again.
        save = true;
    }
    let kept = adopt_saved_opacity(&mut config, &saved_opacity);
    if kept > 0 {
        eprintln!("flock: kept {kept} saved todo widgets at 100% opacity");
        save = true;
    }
    if save {
        persist(app, &config);
    }
    config
}

/// Which stored widget entries carry an `opacity` field, keyed by todo id, plus whether the
/// saved default widget does. Entries written before the per-widget opacity lack it.
fn stored_opacity_fields(value: &Value) -> (Vec<(String, bool)>, bool) {
    let widgets = value
        .get("widgets")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|entry| {
                    (
                        entry
                            .get("todoId")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        entry.get("opacity").is_some(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let last = value
        .get("lastWidget")
        .is_some_and(|entry| entry.get("opacity").is_some());
    (widgets, last)
}

/// Gives a widget saved before the per-widget opacity its 100%, which is what it showed, so
/// it does not fade the first time the app-wide opacity is below 100. Widgets created from
/// now on start on "App" and are never touched here. Returns how many widgets changed.
fn adopt_saved_opacity(config: &mut TodoConfig, saved: &(Vec<(String, bool)>, bool)) -> usize {
    let mut changed = 0;
    for widget in &mut config.widgets {
        let has_choice = saved
            .0
            .iter()
            .any(|(id, has_opacity)| *has_opacity && id == &widget.todo_id);
        if !has_choice && widget.opacity == 0 {
            widget.opacity = 100;
            changed += 1;
        }
    }
    if let Some(last) = &mut config.last_widget {
        if !saved.1 && last.opacity == 0 {
            last.opacity = 100;
            changed += 1;
        }
    }
    changed
}

/// The pixel ratio of the screen a saved spot is on, falling back to the primary screen for a
/// spot no monitor claims.
fn spot_ratio(app: &AppHandle, x: i32, y: i32) -> f64 {
    app.available_monitors()
        .unwrap_or_default()
        .iter()
        .find(|monitor| {
            let origin = monitor.position();
            let size = monitor.size();
            x >= origin.x
                && y >= origin.y
                && x < origin.x + size.width as i32
                && y < origin.y + size.height as i32
        })
        .map(|monitor| monitor.scale_factor())
        .or_else(|| {
            app
                .primary_monitor()
                .ok()
                .flatten()
                .map(|monitor| monitor.scale_factor())
        })
        .unwrap_or(1.0)
}

/// Stores written before the widget window carried an animation halo saved the window origin,
/// which then sat `WIDGET_CARD_INSET` of the card's corner at the widget's scale. Move every
/// saved spot by that inset once, so the widgets do not jump on the first launch after the
/// halo landed. Returns how many spots had to move.
fn migrate_card_origins(app: &AppHandle, config: &mut TodoConfig) -> usize {
    let mut moved = 0;
    for widget in &mut config.widgets {
        if migrate_spot(app, widget) {
            moved += 1;
        }
    }
    // The spot a widget opened later starts from, kept in step with its own screen.
    if let Some(last) = &mut config.last_widget {
        migrate_spot(app, last);
    }
    config.card_origins = true;
    moved
}

/// Moves one saved spot from the window's corner to the card's, using the ratio of the screen
/// that spot is on. `false` when the widget never saved a spot.
fn migrate_spot(app: &AppHandle, widget: &mut TodoWidgetSettings) -> bool {
    let (Some(x), Some(y)) = (widget.x, widget.y) else {
        return false;
    };
    let ratio = spot_ratio(app, x, y);
    let offset = (WIDGET_CARD_INSET * widget.scale * ratio).round() as i32;
    widget.x = Some(x + offset);
    widget.y = Some(y + offset);
    true
}

fn normalize(config: &mut TodoConfig) {
    if normalize_api_url(&config.api_url).is_err() {
        config.api_url = DEFAULT_API_URL.to_string();
    }
    config.key_hint = config.key_hint.trim().to_string();
    if config.key_hint.chars().count() > 16 {
        config.key_hint = config.key_hint.chars().take(16).collect();
    }
    if !config.has_credentials {
        config.key_hint.clear();
    }
    let mut seen = HashSet::new();
    config
        .auto_dismissed
        .retain(|id| valid_todo_id(id) && seen.insert(id.clone()));
    if config.auto_dismissed.len() > MAX_AUTO_DISMISSED {
        let excess = config.auto_dismissed.len() - MAX_AUTO_DISMISSED;
        config.auto_dismissed.drain(0..excess);
    }
    let mut seen_repeats = HashSet::new();
    config.repeats.retain_mut(|entry| {
        entry.todo_id = entry.todo_id.trim().to_string();
        entry.days.retain(|day| *day < 7);
        entry.days.sort_unstable();
        entry.days.dedup();
        valid_todo_id(&entry.todo_id) && !entry.days.is_empty() && seen_repeats.insert(entry.todo_id.clone())
    });
    normalize_work_time(&mut config.work_time);
    let mut seen_dismissals = HashSet::new();
    config.repeat_dismissed.retain(|entry| {
        DateTime::parse_from_rfc3339(&entry.occurrence).is_ok()
            && valid_todo_id(&entry.todo_id)
            && seen_dismissals.insert((entry.todo_id.clone(), entry.occurrence.clone()))
    });
    if config.repeat_dismissed.len() > MAX_REPEAT_DISMISSED {
        let excess = config.repeat_dismissed.len() - MAX_REPEAT_DISMISSED;
        config.repeat_dismissed.drain(0..excess);
    }
    if let Some(widget) = &mut config.last_widget {
        normalize_widget(widget);
    }
    // Older stores kept a single widget; it becomes the first entry of the list.
    if let Some(legacy) = config.widget.take() {
        if !config
            .widgets
            .iter()
            .any(|widget| widget.todo_id == legacy.todo_id)
        {
            config.widgets.push(legacy);
        }
    }
    let mut seen_widgets = HashSet::new();
    config.widgets.retain_mut(|widget| {
        normalize_widget(widget);
        valid_todo_id(&widget.todo_id) && seen_widgets.insert(widget.todo_id.clone())
    });
    // The first widget anchors the shared look and the position new widgets cascade from.
    if let Some(last) = config.widgets.first() {
        config.last_widget = Some(last.clone());
    }
}

/// Keeps the Work time window readable: `HH:MM` bounds and weekdays `0..=6`.
fn normalize_work_time(work_time: &mut TodoWorkTime) {
    work_time.start = valid_clock(&work_time.start)
        .unwrap_or_else(|| DEFAULT_WORK_TIME_START.to_string());
    work_time.end =
        valid_clock(&work_time.end).unwrap_or_else(|| DEFAULT_WORK_TIME_END.to_string());
    work_time.days.retain(|day| *day < 7);
    work_time.days.sort_unstable();
    work_time.days.dedup();
}

/// The value unchanged when it is a local `HH:MM` clock time.
fn valid_clock(value: &str) -> Option<String> {
    let value = value.trim();
    NaiveTime::parse_from_str(value, "%H:%M")
        .ok()
        .map(|_| value.to_string())
}

fn normalize_widget(widget: &mut TodoWidgetSettings) {
    if !matches!(widget.attention.as_str(), "rubberBand" | "jello" | "none") {
        // Also the default for stores written before the animation choice existed.
        widget.attention = DEFAULT_WIDGET_ATTENTION.to_string();
    }
    widget.color = widget.color.trim().to_ascii_lowercase();
    if !is_hex_color(&widget.color) {
        widget.color = DEFAULT_WIDGET_COLOR.to_string();
    }
    widget.todo_id = widget.todo_id.trim().to_string();
    if !widget.scale.is_finite() || widget.scale <= 0.0 {
        // Stores written before the size control have no scale; keep them at 100%.
        widget.scale = DEFAULT_WIDGET_SCALE;
    }
    widget.scale = widget.scale.clamp(WIDGET_SCALE_MIN, WIDGET_SCALE_MAX);
    // Zero is the "follow the app-wide opacity" marker, not an opacity of its own.
    if widget.opacity != 0 && !crate::settings::OPACITY_STEPS.contains(&widget.opacity) {
        widget.opacity = 0;
    }
}

fn is_hex_color(value: &str) -> bool {
    value.len() == 7 && value.starts_with('#') && value[1..].chars().all(|c| c.is_ascii_hexdigit())
}

/// Writes one style choice into a widget record. The same fields are the shared look of the
/// widgets on the desktop and the default a widget opened later starts from.
fn apply_widget_patch(widget: &mut TodoWidgetSettings, patch: &TodoWidgetPatch) {
    if let Some(color) = &patch.color {
        widget.color = color.trim().to_ascii_lowercase();
    }
    if let Some(neon) = patch.neon {
        widget.neon = neon;
    }
    if let Some(backdrop) = patch.backdrop {
        widget.backdrop = backdrop;
    }
    if let Some(scale) = patch.scale {
        widget.scale = scale.clamp(WIDGET_SCALE_MIN, WIDGET_SCALE_MAX);
    }
    if let Some(attention) = &patch.attention {
        widget.attention = attention.clone();
    }
}

pub fn persist(app: &AppHandle, config: &TodoConfig) {
    let store = match app.store(CONFIG_FILE) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("flock: could not open the todos config: {error}");
            return;
        }
    };
    match serde_json::to_value(config) {
        Ok(value) => store.set(CONFIG_KEY, value),
        Err(error) => {
            eprintln!("flock: could not serialize the todos config: {error}");
            return;
        }
    }
    if let Err(error) = store.save() {
        eprintln!("flock: could not save the todos config: {error}");
    }
}

fn broadcast(app: &AppHandle) {
    let snapshot = app.state::<TodosState>().snapshot();
    // The tray's opacity note names the widgets with an opacity of their own.
    tray::refresh(app);
    let _ = app.emit(TODOS_CHANGED, snapshot);
}

fn normalize_api_url(raw: &str) -> Result<String, TodoError> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(TodoError::validation("The API URL cannot be empty."));
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|error| TodoError::validation(format!("That is not a valid URL: {error}")))?;
    let is_loopback = matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if parsed.scheme() != "https" && !(parsed.scheme() == "http" && is_loopback) {
        return Err(TodoError::validation(
            "Use an https:// URL (http:// is only accepted for localhost during development).",
        ));
    }
    if parsed.host_str().is_none() {
        return Err(TodoError::validation("The API URL needs a host."));
    }
    Ok(trimmed.to_string())
}

/// Offsets a new widget from the saved position by the number already on the desktop, so a
/// pin and an automatic opening land in the same cascading pattern instead of overlapping.
fn cascade_widget(widget: &mut TodoWidgetSettings, taken: usize) {
    if taken == 0 {
        return;
    }
    if let (Some(x), Some(y)) = (widget.x, widget.y) {
        let offset = 26 * (taken as i32 % 10);
        widget.x = Some(x + offset);
        widget.y = Some(y + offset);
    }
}

/// Parsed `startAt`; a missing or unreadable value means “no start time configured”.
fn start_time(todo: &Todo) -> Option<DateTime<Utc>> {
    let raw = todo.start_at.as_deref()?.trim();
    if raw.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|parsed| parsed.with_timezone(&Utc))
}

/// The local weekdays a todo loops on; empty means it runs once.
fn days_in(repeats: &[TodoRepeat], todo_id: &str) -> Vec<u8> {
    repeats
        .iter()
        .find(|entry| entry.todo_id == todo_id)
        .map(|entry| entry.days.clone())
        .unwrap_or_default()
}

/// A weekday as the panel numbers its chips: `0` = Sunday … `6` = Saturday.
fn weekday_index(date: NaiveDate) -> u8 {
    date.weekday().num_days_from_sunday() as u8
}

/// `date` at `time` in the user's zone; the loop follows local clock time, like an alarm.
fn local_moment(date: NaiveDate, time: NaiveTime) -> Option<DateTime<Utc>> {
    match Local.from_local_datetime(&date.and_time(time)) {
        LocalResult::Single(at) => Some(at.with_timezone(&Utc)),
        // A DST overlap picks the first pass; a skipped time has no moment today.
        LocalResult::Ambiguous(first, _) => Some(first.with_timezone(&Utc)),
        LocalResult::None => None,
    }
}

/// Stable key for one occurrence, used to remember a per-occurrence dismissal.
fn occurrence_key(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// The latest moment this todo should have opened at, or `None` while it still waits:
/// `startAt` itself for a one-off, the last selected weekday at the same local time for a
/// loop (which never fires before its first `startAt`).
fn occurrence(todo: &Todo, days: &[u8], now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let start = start_time(todo)?;
    if days.is_empty() {
        return (start <= now).then_some(start);
    }
    let time = start.with_timezone(&Local).time();
    let today = now.with_timezone(&Local).date_naive();
    let mut latest: Option<DateTime<Utc>> = None;
    // A loop covers a week, so today and the six days before it hold its latest occurrence.
    for back in 0..=6u64 {
        let Some(date) = today.checked_sub_days(chrono::Days::new(back)) else {
            continue;
        };
        if !days.contains(&weekday_index(date)) {
            continue;
        }
        let Some(candidate) = local_moment(date, time) else {
            continue;
        };
        if candidate > now || candidate < start {
            continue;
        }
        if latest.is_none_or(|last| candidate > last) {
            latest = Some(candidate);
        }
    }
    latest
}

/// Whether a widget may be on screen: a todo without a start time shows whenever it is
/// pinned, one with a start time waits for it (or for the current day of its loop).
fn widget_allowed(todo: &Todo, days: &[u8], now: DateTime<Utc>) -> bool {
    start_time(todo).is_none() || occurrence(todo, days, now).is_some()
}

/// Whether this todo's current occurrence was already handled — its widget removed, or the
/// loop ticked off — so the check must leave it closed until the next selected day.
fn occurrence_dismissed(
    config: &TodoConfig,
    todo: &Todo,
    days: &[u8],
    now: DateTime<Utc>,
) -> bool {
    occurrence(todo, days, now).is_some_and(|at| {
        let key = occurrence_key(at);
        config
            .repeat_dismissed
            .iter()
            .any(|entry| entry.todo_id == todo.id && entry.occurrence == key)
    })
}

/// The first moment after `now` this todo should open by itself, the mirror of `occurrence`:
/// its `startAt` for a one-off, the next selected weekday at the same local time for a loop.
fn next_occurrence(todo: &Todo, days: &[u8], now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let start = start_time(todo)?;
    if days.is_empty() {
        return (start > now).then_some(start);
    }
    let time = start.with_timezone(&Local).time();
    let today = now.with_timezone(&Local).date_naive();
    let mut earliest: Option<DateTime<Utc>> = None;
    // A loop is weekly, so its next opening is today or one of the six days after it.
    for ahead in 0..=6u64 {
        let Some(date) = today.checked_add_days(chrono::Days::new(ahead)) else {
            continue;
        };
        if !days.contains(&weekday_index(date)) {
            continue;
        }
        let Some(candidate) = local_moment(date, time) else {
            continue;
        };
        if candidate <= now || candidate < start {
            continue;
        }
        if earliest.is_none_or(|first| candidate < first) {
            earliest = Some(candidate);
        }
    }
    earliest
}

/// The saved hours as times, or `None` when Work time is off or its window is unusable.
fn work_window(work_time: &TodoWorkTime) -> Option<(NaiveTime, NaiveTime)> {
    if !work_time.enabled || work_time.days.is_empty() {
        return None;
    }
    let from = NaiveTime::parse_from_str(work_time.start.trim(), "%H:%M").ok()?;
    let to = NaiveTime::parse_from_str(work_time.end.trim(), "%H:%M").ok()?;
    (from < to).then_some((from, to))
}

/// Whether the local clock is inside the saved working hours. Work time off means always in.
fn work_time_open(work_time: &TodoWorkTime, now: DateTime<Utc>) -> bool {
    let Some((from, to)) = work_window(work_time) else {
        return true;
    };
    let local = now.with_timezone(&Local);
    let weekday = local.weekday().num_days_from_sunday() as u8;
    work_time.days.contains(&weekday) && local.time() >= from && local.time() < to
}

/// The next moment the working hours open or close, so the watcher hides and shows the
/// widgets on time instead of on the next minute tick.
fn next_work_boundary(work_time: &TodoWorkTime, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let (from, to) = work_window(work_time)?;
    let today = now.with_timezone(&Local).date_naive();
    let mut next: Option<DateTime<Utc>> = None;
    for offset in 0..8 {
        let date = today + Days::new(offset);
        if !work_time
            .days
            .contains(&(date.weekday().num_days_from_sunday() as u8))
        {
            continue;
        }
        for time in [from, to] {
            let Some(at) = local_moment(date, time) else {
                continue;
            };
            if at > now && next.is_none_or(|first| at < first) {
                next = Some(at);
            }
        }
    }
    next
}

/// How long the watcher may sleep before the next todo is due, so a loop or a `startAt`
/// opens on time instead of on the next minute tick. Capped at `START_CHECK_INTERVAL`, so a
/// dismissal or an edit is still picked up as quickly as before.
fn next_check_delay(
    list: &[Todo],
    repeats: &[TodoRepeat],
    work_time: &TodoWorkTime,
    now: DateTime<Utc>,
) -> Duration {
    let next = list
        .iter()
        .filter(|todo| !todo.is_completed)
        .filter_map(|todo| next_occurrence(todo, &days_in(repeats, &todo.id), now))
        .chain(next_work_boundary(work_time, now))
        .min();
    match next {
        Some(at) => {
            let wait = (at - now).to_std().unwrap_or(Duration::ZERO) + START_CHECK_SLACK;
            wait.min(START_CHECK_INTERVAL)
        }
        None => START_CHECK_INTERVAL,
    }
}

fn valid_todo_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|character| character.is_ascii_alphanumeric())
}

fn client() -> Result<&'static Client, TodoError> {
    static CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
    match CLIENT.get_or_init(|| {
        Client::builder()
            .timeout(Duration::from_secs(20))
            .user_agent("Flock Desktop")
            .build()
            .map_err(|error| error.to_string())
    }) {
        Ok(client) => Ok(client),
        Err(error) => Err(TodoError::local(format!(
            "Could not create the HTTP client: {error}"
        ))),
    }
}

fn keyring_entry(account: &str) -> Result<Entry, String> {
    Entry::new(KEYRING_SERVICE, account).map_err(|error| error.to_string())
}

fn read_credentials() -> Result<Credentials, String> {
    let key_entry = keyring_entry(KEYRING_KEY)?;
    let secret_entry = keyring_entry(KEYRING_SECRET)?;
    let key = key_entry.get_password().map_err(|error| match error {
        keyring::Error::NoEntry => "no API key is saved".to_string(),
        other => other.to_string(),
    })?;
    let secret = secret_entry.get_password().map_err(|error| match error {
        keyring::Error::NoEntry => "no API secret is saved".to_string(),
        other => other.to_string(),
    })?;
    Ok(Credentials { key, secret })
}

fn write_credentials(key: &str, secret: &str) -> Result<(), String> {
    let key_entry = keyring_entry(KEYRING_KEY)?;
    let secret_entry = keyring_entry(KEYRING_SECRET)?;
    secret_entry
        .set_password(secret)
        .map_err(|error| error.to_string())?;
    if let Err(error) = key_entry.set_password(key) {
        // Never leave half a credential pair behind.
        let _ = secret_entry.delete_credential();
        return Err(error.to_string());
    }
    Ok(())
}

fn clear_credentials() {
    if let Ok(entry) = keyring_entry(KEYRING_KEY) {
        let _ = entry.delete_credential();
    }
    if let Ok(entry) = keyring_entry(KEYRING_SECRET) {
        let _ = entry.delete_credential();
    }
}

async fn credentials(app: &AppHandle) -> Result<(String, String), TodoError> {
    let state = app.state::<TodosState>();
    if let Some(cached) = state.cached_credentials() {
        return Ok(cached);
    }
    if !state.config().has_credentials {
        return Err(TodoError::unauthorized(
            "No API credentials are saved. Add the API key and secret under Settings → Todos.",
        ));
    }

    let result = tauri::async_runtime::spawn_blocking(read_credentials)
        .await
        .map_err(|error| {
            TodoError::local(format!("Could not read the saved credentials: {error}"))
        })?;

    match result {
        Ok(credentials) => {
            let pair = (credentials.key.clone(), credentials.secret.clone());
            state.set_credentials(Some(credentials));
            Ok(pair)
        }
        Err(error) => Err(TodoError::local(format!(
            "Could not read the API credentials from the OS credential store: {error}"
        ))),
    }
}

fn describe_response(status: u16, value: &Value) -> TodoError {
    let detail = ["message", "error", "detail"]
        .iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
        .map(str::to_string);

    let message = match status {
        400 => detail.unwrap_or_else(|| {
            "The API rejected the todo. Check the title, the duration and that a changed deadline is in the future.".to_string()
        }),
        401 => "The API did not accept the saved credentials (401). Check the API key and secret.".to_string(),
        403 => "This Application is not allowed to read or change todos (403). It needs the todos:* policies and an explicit delegated user (delegateUsn) on the server.".to_string(),
        404 => "That todo no longer exists for this user (404).".to_string(),
        503 => "The todos service is temporarily unavailable (503). Try again in a moment.".to_string(),
        _ => match detail {
            Some(detail) => format!("The todos API answered {status}: {detail}"),
            None => format!("The todos API answered {status}."),
        },
    };
    TodoError { status, message }
}

async fn request(
    url: &str,
    method: Method,
    body: Option<Value>,
    key: &str,
    secret: &str,
) -> Result<Value, TodoError> {
    let mut call = client()?
        .request(method, url)
        .header("accept", "application/json")
        .header("x-api-key", key)
        .header("x-api-secret", secret);
    if let Some(body) = body {
        call = call.json(&body);
    }

    let response = call.send().await.map_err(|error| {
        let detail = if error.is_timeout() {
            "the request timed out"
        } else if error.is_connect() {
            "the server could not be reached"
        } else {
            "the request failed"
        };
        TodoError::local(format!("Could not reach the todos API: {detail}."))
    })?;

    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);

    if !(200..300).contains(&status) {
        return Err(describe_response(status, &value));
    }
    Ok(value)
}

fn parse_list(value: &Value) -> Result<Vec<Todo>, TodoError> {
    let items = match value.get("data") {
        Some(Value::Array(items)) => items,
        _ => match value.as_array() {
            Some(items) => items,
            None => {
                return Err(TodoError::local(
                    "The todos API returned an unexpected response shape.",
                ))
            }
        },
    };
    Ok(items
        .iter()
        .filter_map(|item| serde_json::from_value::<Todo>(item.clone()).ok())
        .collect())
}

/// The create/update routes are not documented with a body, so accept either a wrapped
/// object or a bare one; `None` means the next list request is the source of truth.
fn single_todo(value: &Value) -> Option<Todo> {
    let candidate = value.get("data").unwrap_or(value);
    serde_json::from_value::<Todo>(candidate.clone())
        .ok()
        .filter(|todo| !todo.id.is_empty())
}

fn validate_title(raw: &str) -> Result<String, TodoError> {
    let title = raw.trim();
    let length = title.chars().count();
    if length == 0 {
        return Err(TodoError::validation("A todo needs a title."));
    }
    if length > MAX_TITLE_CHARS {
        return Err(TodoError::validation(format!(
            "The title is limited to {MAX_TITLE_CHARS} characters."
        )));
    }
    Ok(title.to_string())
}

/// Parsed deadline. Unlike `startAt` it is not required to be in the future here: the API only
/// demands that of a new or changed deadline, and accepts an unchanged one so an overdue todo
/// stays editable. The panel enforces the future rule when it derives a different deadline and
/// otherwise resends the stored value verbatim, so the server has the final say.
fn due_at_value(raw: Option<&str>) -> Result<String, TodoError> {
    let raw = raw
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| TodoError::validation("Pick a deadline for this schedule."))?;
    let parsed = DateTime::parse_from_rfc3339(raw)
        .map_err(|_| TodoError::validation("The deadline must be an ISO-8601 date and time."))?;
    Ok(parsed
        .with_timezone(&Utc)
        .to_rfc3339_opts(SecondsFormat::Millis, true))
}

/// Parsed optional `startAt`. Unlike the deadline it may lie in the past: a todo whose start
/// has passed is simply shown straight away.
fn optional_start_at(raw: Option<&str>) -> Result<Option<DateTime<Utc>>, TodoError> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let parsed = DateTime::parse_from_rfc3339(raw)
        .map_err(|_| TodoError::validation("The start time must be an ISO-8601 date and time."))?;
    Ok(Some(parsed.with_timezone(&Utc)))
}

/// Maps the panel's input onto the exact payload shape the API expects; `hms` becomes
/// integer seconds plus an absolute ISO deadline, as the server does not parse `HH:MM:SS`.
fn build_payload(input: &TodoInput) -> Result<Value, TodoError> {
    let title = validate_title(&input.title)?;
    let start = optional_start_at(input.start_at.as_deref())?;
    // `None` leaves the stored chain alone, `Some(None)` detaches it and `Some(Some(id))`
    // starts this todo after another one of the same owner.
    let chain = match &input.start_after_id {
        None => None,
        Some(None) => Some(None),
        Some(Some(raw)) => {
            let id = raw.trim();
            if id.is_empty() {
                Some(None)
            } else if !valid_todo_id(id) {
                return Err(TodoError::validation("That chained todo id is not valid."));
            } else {
                Some(Some(id.to_string()))
            }
        }
    };
    // A chained todo takes its start, and in the duration modes its deadline, from the todo
    // it follows: the server derives them and ignores what the client sends, so they are
    // left out of the payload entirely. An `at` todo keeps the deadline sent for it.
    let chained = matches!(chain, Some(Some(_)));
    let mode = input
        .schedule_mode
        .as_deref()
        .unwrap_or("none")
        .trim()
        .to_ascii_lowercase();

    let mut payload = match mode.as_str() {
        "none" => json!({
            "title": title,
            "scheduleMode": "none",
            "durationSeconds": Value::Null,
            "dueAt": Value::Null,
        }),
        "seconds" | "hms" => {
            let duration = input
                .duration_seconds
                .filter(|value| *value > 0)
                .ok_or_else(|| {
                    TodoError::validation("A timed todo needs a duration greater than zero.")
                })?;
            if duration > MAX_DURATION_SECONDS {
                return Err(TodoError::validation("That duration is too long."));
            }
            if chained {
                json!({
                    "title": title,
                    "scheduleMode": mode,
                    "durationSeconds": duration,
                })
            } else {
                let due_at = due_at_value(input.due_at.as_deref())?;
                json!({
                    "title": title,
                    "scheduleMode": mode,
                    "durationSeconds": duration,
                    "dueAt": due_at,
                })
            }
        }
        "at" => {
            let due_at = due_at_value(input.due_at.as_deref())?;
            json!({
                "title": title,
                "scheduleMode": "at",
                "durationSeconds": Value::Null,
                "dueAt": due_at,
            })
        }
        other => {
            return Err(TodoError::validation(format!(
                "Unknown schedule mode: {other}"
            )))
        }
    };

    // The server rejects a start later than the deadline; catch it here for a clearer message.
    // A chained todo has no start of its own to compare.
    if !chained {
        if let (Some(start), Some(due)) = (start, payload.get("dueAt").and_then(Value::as_str)) {
            let due = DateTime::parse_from_rfc3339(due)
                .map_err(|_| {
                    TodoError::validation("The deadline must be an ISO-8601 date and time.")
                })?
                .with_timezone(&Utc);
            if start > due {
                return Err(TodoError::validation(
                    "The start time must not be later than the deadline.",
                ));
            }
        }
    }
    if let Some(object) = payload.as_object_mut() {
        if let Some(chain) = chain {
            object.insert(
                "startAfterId".to_string(),
                match chain {
                    Some(id) => Value::String(id),
                    None => Value::Null,
                },
            );
        }
        if !chained {
            object.insert(
                "startAt".to_string(),
                match start {
                    Some(start) => {
                        Value::String(start.to_rfc3339_opts(SecondsFormat::Millis, true))
                    }
                    None => Value::Null,
                },
            );
        }
    }
    Ok(payload)
}

async fn refresh(app: &AppHandle, force: bool) -> Result<(), TodoError> {
    if !app.state::<TodosState>().claim_refresh(force) {
        return Ok(());
    }
    let result = fetch_todos(app).await;
    app.state::<TodosState>().finish_refresh(result.is_ok());
    result
}

async fn fetch_todos(app: &AppHandle) -> Result<(), TodoError> {
    let config = app.state::<TodosState>().config();
    let (key, secret) = credentials(app).await?;
    let value = request(&config.api_url, Method::GET, None, &key, &secret).await?;
    let todos = parse_list(&value)?;
    let state = app.state::<TodosState>();
    state.edit_todos(|list| *list = todos);
    state.mark_list_loaded();
    broadcast(app);
    reconcile_async(app);
    Ok(())
}

/// Runs the widget check on the main thread, which is where windows are created.
fn reconcile_async(app: &AppHandle) {
    let handle = app.clone();
    if let Err(error) = app.run_on_main_thread(move || reconcile_widget(&handle)) {
        eprintln!("flock: could not check the todo widget: {error}");
    }
}

/// Keeps the desktop widget in step with `startAt`, for both the user's pins and the
/// automatic ones: a todo with no start time waits for the user, a scheduled todo opens on
/// its own once `startAt` has passed (and stays after `dueAt`, showing it as overdue).
fn reconcile_widget(app: &AppHandle) {
    let state = app.state::<TodosState>();
    if !state.config().has_credentials {
        return;
    }
    if !state.list_loaded() {
        // Nothing has loaded the list in this session (no panel opened, no widget yet), so
        // there is no `startAt` to compare: fetch it, and the load's own check opens widgets.
        // `request_list` only logs the outcome of a load it actually starts, so the minute
        // check stays quiet while it waits.
        request_list(app);
        return;
    }

    let now = Utc::now();
    let list = state.list();
    let mut config = state.config();
    let repeats = config.repeats.clone();

    // A dismissal means "you opened this for me and I removed it", so it can only exist for
    // a todo that has started. Older builds recorded one for a *future* widget the user
    // merely unpinned, which then kept `startAt` from ever opening that widget: drop those.
    let dismissals_before = config.auto_dismissed.len();
    config.auto_dismissed.retain(|id| {
        list.iter()
            .find(|todo| &todo.id == id)
            .is_none_or(|todo| widget_allowed(todo, &days_in(&repeats, id), now))
    });
    // A loop's removal only covers the occurrence that was on screen: the next weekday opens
    // it again, and switching back to "once" drops the entry entirely.
    let repeat_dismissals_before = config.repeat_dismissed.len();
    config.repeat_dismissed.retain(|entry| {
        let Some(todo) = list.iter().find(|todo| todo.id == entry.todo_id) else {
            return false;
        };
        let days = days_in(&repeats, &todo.id);
        if days.is_empty() {
            return false;
        }
        // A ticked-off loop keeps the record of the occurrence it was ticked in: the API has
        // a single completion flag, so that record is how a later day is told apart from it.
        todo.is_completed
            || occurrence(todo, &days, now)
                .is_some_and(|at| occurrence_key(at) == entry.occurrence)
    });
    let mut changed = config.auto_dismissed.len() != dismissals_before
        || config.repeat_dismissed.len() != repeat_dismissals_before;

    let mut widgets = config.widgets.clone();

    // Drop widgets whose todo is gone, and automatic widgets whose todo was ticked off; a
    // manual pin keeps showing DONE until the user removes it. A loop is only done for the
    // occurrence it was ticked in, so its widget closes there and the next selected day opens
    // a fresh one. An empty list is only the not-yet-fetched startup cache, so nothing is
    // dropped there.
    widgets.retain(|widget| {
        if list.is_empty() {
            return true;
        }
        let Some(todo) = list.iter().find(|todo| todo.id == widget.todo_id) else {
            if let Some(window) = app.get_webview_window(&widget_label(&widget.todo_id)) {
                let _ = window.destroy();
            }
            changed = true;
            return false;
        };
        let days = days_in(&repeats, &todo.id);
        let done = if days.is_empty() {
            todo.is_completed
        } else {
            occurrence_dismissed(&config, todo, &days, now)
        };
        if widget.auto && done {
            if let Some(window) = app.get_webview_window(&widget_label(&widget.todo_id)) {
                let _ = window.destroy();
            }
            changed = true;
            return false;
        }
        true
    });

    // Every todo that has started gets its own widget, no matter how many overlap; a loop
    // opens again on each of its weekdays, like an alarm going off.
    if !list.is_empty() {
        for todo in &list {
            let days = days_in(&repeats, &todo.id);
            let Some(at) = occurrence(todo, &days, now) else {
                continue;
            };
            // A loop's tick only finishes the occurrence on screen. The API has one
            // completion flag, so remember the occurrence it was ticked in: that one stays
            // closed, and every later selected day opens the widget again.
            if todo.is_completed
                && !days.is_empty()
                && !config
                    .repeat_dismissed
                    .iter()
                    .any(|entry| entry.todo_id == todo.id)
            {
                config.repeat_dismissed.push(RepeatDismissal {
                    todo_id: todo.id.clone(),
                    occurrence: occurrence_key(at),
                });
                changed = true;
            }
            if (todo.is_completed && days.is_empty())
                || config.auto_dismissed.iter().any(|id| id == &todo.id)
                || occurrence_dismissed(&config, todo, &days, now)
                || widgets.iter().any(|widget| widget.todo_id == todo.id)
            {
                continue;
            }
            // Reuse the last colour/glow/backdrop/size instead of resetting.
            let mut widget = config
                .last_widget
                .clone()
                .map(|mut style| {
                    style.todo_id = todo.id.clone();
                    style.auto = true;
                    // Reusing the last look never reuses the hidden switch: this is an arrival.
                    style.hidden = false;
                    // Nor an opacity of its own: a new widget follows the app-wide one.
                    style.opacity = 0;
                    style
                })
                .unwrap_or_else(|| TodoWidgetSettings {
                    todo_id: todo.id.clone(),
                    auto: true,
                    ..TodoWidgetSettings::default()
                });
            // Arriving at its start time is what the opening animation is for.
            widget.attention_pending = widget.attention != "none";
            // Give the new window its own spot instead of stacking it on the last one.
            cascade_widget(&mut widget, widgets.len());
            widgets.push(widget);
            changed = true;
        }
    }

    if changed {
        let dismissals = config.auto_dismissed.clone();
        let repeat_dismissals = config.repeat_dismissed.clone();
        state.edit_config(|saved| {
            saved.widgets = widgets.clone();
            saved.auto_dismissed = dismissals;
            saved.repeat_dismissed = repeat_dismissals;
        });
        persist(app, &state.config());
        broadcast(app);
    }

    // Visibility follows the start time: a scheduled widget waits off the desktop.
    for widget in &widgets {
        let Some(todo) = list.iter().find(|todo| todo.id == widget.todo_id) else {
            continue;
        };
        let label = widget_label(&widget.todo_id);
        // A widget hidden from its own switch stays off the desktop: the start-time check must
        // not put it back on the next tick, and showing it is the switch's job.
        if widget.hidden {
            if let Some(window) = app.get_webview_window(&label) {
                if window.is_visible().unwrap_or(false) {
                    let _ = window.hide();
                }
            }
            continue;
        }
        // Work time keeps the widget off the desktop outside the working hours. The saved
        // hidden switch is untouched: the next working day puts the widget back.
        if !work_time_open(&config.work_time, now) {
            if let Some(window) = app.get_webview_window(&label) {
                if window.is_visible().unwrap_or(false) {
                    let _ = window.hide();
                }
            }
            continue;
        }
        if !widget_allowed(todo, &days_in(&repeats, &todo.id), now) {
            if let Some(window) = app.get_webview_window(&label) {
                if window.is_visible().unwrap_or(false) {
                    let _ = window.hide();
                }
            }
            continue;
        }
        if !desktop_visible() {
            // Hidden by the tray: nothing is shown or created until the next show.
            continue;
        }
        match app.get_webview_window(&label) {
            Some(window) => {
                if !window.is_visible().unwrap_or(false) {
                    match window.show() {
                        Ok(()) => eprintln!("flock: showed the todo widget for {}", widget.todo_id),
                        Err(error) => eprintln!(
                            "flock: could not show the todo widget for {}: {error}",
                            widget.todo_id
                        ),
                    }
                }
            }
            None =>             match create_widget_window(app, widget) {
                // Logged on the transition only: this runs once per widget, while the next
                // check finds it already open.
                Ok(_) => eprintln!("flock: opened the todo widget for {}", widget.todo_id),
                Err(error) => eprintln!(
                    "flock: could not open the todo widget for {}: {error}",
                    widget.todo_id
                ),
            },
        }
    }
}

/// Fetches the list in the background when this session has none yet, so a todo's `startAt`
/// can open its widget without the panel (or a widget) having been opened first.
pub fn request_list(app: &AppHandle) {
    let state = app.state::<TodosState>();
    if !state.config().has_credentials || !state.claim_list_load() {
        return;
    }
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        match refresh(&handle, true).await {
            Ok(()) => eprintln!(
                "flock: background todo list loaded: {} todos",
                handle.state::<TodosState>().list().len()
            ),
            Err(error) => eprintln!("flock: todo list load failed: {}", error.message),
        }
    });
}

/// Re-checks the cached list while credentials are saved, so a todo whose `startAt` has
/// arrived opens its widget on time. Each round sleeps until the next start time or loop day
/// (at most `START_CHECK_INTERVAL`), so an alarm is a quarter of a second late rather than up
/// to a minute. A loaded list is never re-fetched here: it keeps syncing exactly as before
/// (panel refresh, widget open, after a mutation).
pub fn start_watcher(app: &AppHandle) {
    let handle = app.clone();
    std::thread::spawn(move || loop {
        // Only a loaded list can say when the next todo is due; until then, keep the old pace
        // so the background load is retried on the same schedule as before.
        let wait = {
            let state = handle.state::<TodosState>();
            if state.config().has_credentials && state.list_loaded() {
                let config = state.config();
                next_check_delay(&state.list(), &config.repeats, &config.work_time, Utc::now())
            } else {
                START_CHECK_INTERVAL
            }
        };
        std::thread::sleep(wait);
        if handle.state::<TodosState>().config().has_credentials {
            reconcile_async(&handle);
        }
    });
}

/// After a successful mutation: reconcile from the server, but keep the local change if
/// the follow-up list request fails (offline flakiness must not look like a failed write).
async fn resync(app: &AppHandle) {
    if let Err(error) = refresh(app, true).await {
        eprintln!("flock: todo refresh failed: {}", error.message);
    }
}

#[tauri::command]
pub fn todos_snapshot(state: tauri::State<'_, TodosState>) -> TodosSnapshot {
    state.snapshot()
}

#[tauri::command]
pub async fn todos_set_config(
    app: AppHandle,
    patch: TodoConfigPatch,
) -> Result<TodosSnapshot, TodoError> {
    let state = app.state::<TodosState>();
    // The connection changed: the next list request must reach the API, not reuse a recent
    // one, and a load that failed against the old settings must not wait out its retry.
    state.invalidate_refresh();
    state.forget_list();

    // Validate everything before touching the keychain or the saved config, so a rejected
    // input cannot leave half-applied credentials behind.
    let api_url = match patch.api_url {
        Some(url) => Some(normalize_api_url(&url)?),
        None => None,
    };
    let key = patch.api_key.unwrap_or_default().trim().to_string();
    let secret = patch.api_secret.unwrap_or_default().trim().to_string();
    if !key.is_empty() || !secret.is_empty() {
        if key.is_empty() || secret.is_empty() {
            return Err(TodoError::validation(
                "The API key and the API secret have to be saved together.",
            ));
        }
    }

    if patch.clear_credentials {
        clear_credentials();
        state.set_credentials(None);
        state.edit_config(|config| {
            config.has_credentials = false;
            config.key_hint.clear();
            config.auto_dismissed.clear();
            config.repeats.clear();
            config.repeat_dismissed.clear();
        });
        // Disconnecting also takes the personal data off the desktop.
        state.edit_todos(|list| list.clear());
        state.forget_list();
        for window in widget_windows(&app) {
            let _ = window.destroy();
        }
        state.edit_config(|config| config.widgets.clear());
    }

    if let Some(url) = api_url {
        state.edit_config(|config| config.api_url = url);
    }

    if !key.is_empty() {
        let hint = format!(
            "…{}",
            key.chars()
                .rev()
                .take(4)
                .collect::<String>()
                .chars()
                .rev()
                .collect::<String>()
        );
        let save_key = key.clone();
        let save_secret = secret.clone();
        tauri::async_runtime::spawn_blocking(move || write_credentials(&save_key, &save_secret))
            .await
            .map_err(|error| {
                TodoError::local(format!("Could not save the API credentials: {error}"))
            })?
            .map_err(|error| {
                TodoError::local(format!(
                    "Could not save the API credentials in the OS credential store: {error}"
                ))
            })?;
        state.set_credentials(Some(Credentials { key, secret }));
        state.edit_config(|config| {
            config.has_credentials = true;
            config.key_hint = hint;
        });
        // A new identity can have a different list; never show the previous user's rows.
        state.edit_todos(|list| list.clear());
    }

    let config = state.config();
    persist(&app, &config);
    broadcast(&app);
    reconcile_async(&app);
    Ok(state.snapshot())
}

#[tauri::command]
pub async fn todos_refresh(
    app: AppHandle,
    force: Option<bool>,
) -> Result<TodosSnapshot, TodoError> {
    refresh(&app, force.unwrap_or(false)).await?;
    Ok(app.state::<TodosState>().snapshot())
}

#[tauri::command]
pub async fn todos_create(app: AppHandle, input: TodoInput) -> Result<TodosSnapshot, TodoError> {
    let config = app.state::<TodosState>().config();
    let (key, secret) = credentials(&app).await?;
    let payload = build_payload(&input)?;

    let value = request(&config.api_url, Method::POST, Some(payload), &key, &secret).await?;
    if let Some(todo) = single_todo(&value) {
        let created = todo;
        app.state::<TodosState>().edit_todos(|list| {
            if !list.iter().any(|todo| todo.id == created.id) {
                list.push(created);
            }
        });
        broadcast(&app);
    }
    resync(&app).await;
    Ok(app.state::<TodosState>().snapshot())
}

#[tauri::command]
pub async fn todos_update(
    app: AppHandle,
    id: String,
    input: TodoInput,
) -> Result<TodosSnapshot, TodoError> {
    if !valid_todo_id(&id) {
        return Err(TodoError::validation("That todo id is not valid."));
    }
    let config = app.state::<TodosState>().config();
    let (key, secret) = credentials(&app).await?;
    let payload = build_payload(&input)?;

    let url = format!("{}/{}", config.api_url, id);
    let value = request(&url, Method::PATCH, Some(payload), &key, &secret).await?;
    if let Some(updated) = single_todo(&value) {
        app.state::<TodosState>().edit_todos(|list| {
            if let Some(existing) = list.iter_mut().find(|todo| todo.id == updated.id) {
                *existing = updated;
            }
        });
        broadcast(&app);
    }
    resync(&app).await;
    Ok(app.state::<TodosState>().snapshot())
}

#[tauri::command]
pub async fn todos_set_completed(
    app: AppHandle,
    id: String,
    is_completed: bool,
) -> Result<TodosSnapshot, TodoError> {
    if !valid_todo_id(&id) {
        return Err(TodoError::validation("That todo id is not valid."));
    }
    let config = app.state::<TodosState>().config();
    let (key, secret) = credentials(&app).await?;

    let url = format!("{}/{}", config.api_url, id);
    let payload = json!({ "isCompleted": is_completed });
    let value = request(&url, Method::PATCH, Some(payload), &key, &secret).await?;

    let returned = single_todo(&value);
    app.state::<TodosState>().edit_todos(|list| {
        if let Some(todo) = list.iter_mut().find(|todo| todo.id == id) {
            match &returned {
                Some(updated) => *todo = updated.clone(),
                None => todo.is_completed = is_completed,
            }
        }
    });
    // Ticking off a loop finishes only the occurrence on screen: close its widget now, and
    // remember the occurrence so the next selected day opens a fresh one.
    if is_completed {
        let state = app.state::<TodosState>();
        let days = days_in(&state.config().repeats, &id);
        if !days.is_empty() {
            let now = Utc::now();
            let current = state
                .list()
                .iter()
                .find(|todo| todo.id == id)
                .and_then(|todo| occurrence(todo, &days, now));
            if let Some(at) = current {
                let key = occurrence_key(at);
                state.edit_config(|config| {
                    if !config
                        .repeat_dismissed
                        .iter()
                        .any(|entry| entry.todo_id == id && entry.occurrence == key)
                    {
                        config.repeat_dismissed.push(RepeatDismissal {
                            todo_id: id.clone(),
                            occurrence: key.clone(),
                        });
                    }
                });
                persist(&app, &state.config());
            }
        }
    }
    broadcast(&app);
    resync(&app).await;
    Ok(app.state::<TodosState>().snapshot())
}

#[tauri::command]
pub async fn todos_delete(app: AppHandle, id: String) -> Result<TodosSnapshot, TodoError> {
    if !valid_todo_id(&id) {
        return Err(TodoError::validation("That todo id is not valid."));
    }
    let config = app.state::<TodosState>().config();
    let (key, secret) = credentials(&app).await?;

    let url = format!("{}/{}", config.api_url, id);
    request(&url, Method::DELETE, None, &key, &secret).await?;

    app.state::<TodosState>()
        .edit_todos(|list| list.retain(|todo| todo.id != id));
    app.state::<TodosState>().edit_config(|config| {
        config.auto_dismissed.retain(|entry| entry != &id);
        config.repeats.retain(|entry| entry.todo_id != id);
        config
            .repeat_dismissed
            .retain(|entry| entry.todo_id != id);
    });
    // A deleted todo cannot keep a widget.
    if let Some(window) = app.get_webview_window(&widget_label(&id)) {
        let _ = window.destroy();
    }
    app.state::<TodosState>().edit_config(|config| {
        config.widgets.retain(|widget| widget.todo_id != id);
    });
    persist(&app, &app.state::<TodosState>().config());
    broadcast(&app);
    resync(&app).await;
    Ok(app.state::<TodosState>().snapshot())
}

#[tauri::command]
pub fn todo_widget_pin(app: AppHandle, todo_id: String) -> Result<TodosSnapshot, TodoError> {
    let state = app.state::<TodosState>();
    if !state.list().iter().any(|todo| todo.id == todo_id) {
        return Err(TodoError::not_found(
            "That todo is not in the list yet. Refresh the todos first.",
        ));
    }

    let current = state.config();
    let now = Utc::now();
    let started = state.list().iter().find(|todo| todo.id == todo_id).is_none_or(|todo| {
        widget_allowed(todo, &days_in(&current.repeats, &todo.id), now)
    });
    let existing = current
        .widgets
        .iter()
        .find(|widget| widget.todo_id == todo_id)
        .cloned();
    let widget = match existing {
        Some(mut widget) => {
            widget.auto = false;
            // Pinning is an explicit "put it on the desktop", so it also lifts a hide.
            widget.hidden = false;
            widget
        }
        None => {
            let taken = current.widgets.len();
            let mut widget = current.last_widget.unwrap_or_default();
            widget.todo_id = todo_id.clone();
            widget.auto = false;
            widget.hidden = false;
            // A new widget inherits the shared look, but never another widget's opacity:
            // it starts on the app-wide value and the user can fade it apart later.
            widget.opacity = 0;
            // A pin that opens when its start time arrives gets the same arrival animation.
            widget.attention_pending = !started && widget.attention != "none";
            cascade_widget(&mut widget, taken);
            widget
        }
    };
    state.edit_config(|config| {
        config.widgets.retain(|entry| entry.todo_id != todo_id);
        config.widgets.push(widget.clone());
        // Pinning is an explicit choice, so it lifts an earlier dismissal.
        config.auto_dismissed.retain(|entry| entry != &todo_id);
        config
            .repeat_dismissed
            .retain(|entry| entry.todo_id != todo_id);
    });
    persist(&app, &state.config());

    // A todo scheduled for later keeps its widget off the desktop until it starts, at
    // which point the start-time check opens it by itself.
    reconcile_widget(&app);
    if let Some(window) = app.get_webview_window(&widget_label(&todo_id)) {
        if window.is_visible().unwrap_or(false) {
            let _ = window.set_focus();
        }
    }

    broadcast(&app);
    Ok(state.snapshot())
}

#[tauri::command]
pub fn todo_widget_unpin(app: AppHandle, todo_id: String) -> TodosSnapshot {
    if let Some(window) = app.get_webview_window(&widget_label(&todo_id)) {
        let _ = window.destroy();
    }
    let state = app.state::<TodosState>();
    // Only a widget the start-time check would recreate needs remembering: one it opened by
    // itself, or a scheduled todo that has already started (removing it must stick, or the
    // next check would put it straight back). Unpinning a todo that has *not* started yet is
    // not a dismissal: it opens by itself at `startAt`, like every other scheduled todo.
    let now = Utc::now();
    let config = state.config();
    let days = days_in(&config.repeats, &todo_id);
    let current = state
        .list()
        .iter()
        .find(|todo| todo.id == todo_id)
        .and_then(|todo| occurrence(todo, &days, now));
    let dismissed = config
        .widgets
        .iter()
        .find(|widget| widget.todo_id == todo_id)
        .and_then(|widget| {
            let started = state
                .list()
                .iter()
                .find(|todo| todo.id == todo_id)
                .is_some_and(|todo| widget_allowed(todo, &days, now));
            (widget.auto || started).then_some(todo_id.clone())
        });
    let repeating = current.is_some() && !days.is_empty();
    state.edit_config(|config| {
        if let Some(id) = dismissed {
            match current.filter(|_| repeating) {
                // A loop comes back on its next weekday, so only this occurrence is skipped.
                Some(at) => config.repeat_dismissed.push(RepeatDismissal {
                    todo_id: id,
                    occurrence: occurrence_key(at),
                }),
                None => {
                    if !config.auto_dismissed.iter().any(|entry| entry == &id) {
                        config.auto_dismissed.push(id);
                    }
                }
            }
        }
        config.widgets.retain(|widget| widget.todo_id != todo_id);
    });
    persist(&app, &state.config());
    broadcast(&app);
    state.snapshot()
}

/// Hides or shows one widget without removing it. The entry stays in `todos.json` with its
/// look and its spot, and the start-time check never reopens a hidden widget.
#[tauri::command]
pub fn todo_widget_hidden(
    app: AppHandle,
    todo_id: String,
    hidden: bool,
) -> Result<TodosSnapshot, TodoError> {
    if !valid_todo_id(&todo_id) {
        return Err(TodoError::validation("That todo id is not valid."));
    }
    let state = app.state::<TodosState>();
    if !state
        .config()
        .widgets
        .iter()
        .any(|widget| widget.todo_id == todo_id)
    {
        return Err(TodoError::not_found(
            "That todo widget is not on the desktop.",
        ));
    }
    state.edit_config(|config| {
        if let Some(widget) = config
            .widgets
            .iter_mut()
            .find(|widget| widget.todo_id == todo_id)
        {
            widget.hidden = hidden;
        }
    });
    persist(&app, &state.config());

    let label = widget_label(&todo_id);
    if hidden {
        if let Some(window) = app.get_webview_window(&label) {
            let _ = window.hide();
        }
    } else {
        // Showing obeys the same rules as the start-time check: a widget whose start is still
        // ahead, or a desktop hidden from the tray, waits instead of appearing.
        let config = state.config();
        let allowed = state
            .list()
            .iter()
            .find(|todo| todo.id == todo_id)
            .is_none_or(|todo| {
                widget_allowed(todo, &days_in(&config.repeats, &todo_id), Utc::now())
            });
        if allowed && desktop_visible() && work_time_open(&config.work_time, Utc::now()) {
            match app.get_webview_window(&label) {
                Some(window) => {
                    let _ = window.show();
                }
                None => {
                    if let Some(widget) = config
                        .widgets
                        .iter()
                        .find(|widget| widget.todo_id == todo_id)
                    {
                        if let Err(error) = create_widget_window(&app, widget) {
                            eprintln!(
                                "flock: could not open the todo widget for {todo_id}: {error}"
                            );
                        }
                    }
                }
            }
        }
    }

    broadcast(&app);
    Ok(state.snapshot())
}

/// Sets the opacity of one widget. `0` puts it back on the app-wide opacity; any other
/// value has to be one of the steps the tray offers.
#[tauri::command]
pub fn todo_widget_opacity(
    app: AppHandle,
    todo_id: String,
    opacity: u8,
) -> Result<TodosSnapshot, TodoError> {
    if !valid_todo_id(&todo_id) {
        return Err(TodoError::validation("That todo id is not valid."));
    }
    if opacity != 0 && !crate::settings::OPACITY_STEPS.contains(&opacity) {
        return Err(TodoError::validation(
            "Opacity has to be one of 100, 80, 60 or 40 percent, or 0 for the app setting.",
        ));
    }
    let state = app.state::<TodosState>();
    if !state
        .config()
        .widgets
        .iter()
        .any(|widget| widget.todo_id == todo_id)
    {
        return Err(TodoError::not_found(
            "That todo widget is not on the desktop.",
        ));
    }
    state.edit_config(|config| {
        if let Some(widget) = config
            .widgets
            .iter_mut()
            .find(|widget| widget.todo_id == todo_id)
        {
            widget.opacity = opacity;
        }
    });
    persist(&app, &state.config());
    broadcast(&app);
    Ok(state.snapshot())
}

#[tauri::command]
pub fn todo_widget_style(
    app: AppHandle,
    patch: TodoWidgetPatch,
) -> Result<TodosSnapshot, TodoError> {
    let state = app.state::<TodosState>();
    if let Some(color) = &patch.color {
        let color = color.trim().to_ascii_lowercase();
        if !is_hex_color(&color) {
            return Err(TodoError::validation("That is not a valid hex colour."));
        }
    }
    if let Some(attention) = &patch.attention {
        if !matches!(attention.as_str(), "rubberBand" | "jello" | "none") {
            return Err(TodoError::validation("That is not a known widget animation."));
        }
    }
    // The look is shared: one change repaints every widget on the desktop, and is kept as
    // the default for widgets opened later, so the controls work with none open.
    state.edit_config(|config| {
        for widget in &mut config.widgets {
            apply_widget_patch(widget, &patch);
        }
        let defaults = config
            .last_widget
            .get_or_insert_with(TodoWidgetSettings::default);
        apply_widget_patch(defaults, &patch);
    });
    if let Some(scale) = patch
        .scale
        .map(|value| value.clamp(WIDGET_SCALE_MIN, WIDGET_SCALE_MAX))
    {
        // Each window follows the scale; the webview zooms its content to match. Move it to the
        // origin the new halo implies, then resize: every move the window reports is then
        // measured against the halo it already has, so the card stays on its saved spot and the
        // recorder writes that spot, not a half-resized one.
        for widget in state.config().widgets {
            let Some(window) = app.get_webview_window(&widget_label(&widget.todo_id)) else {
                continue;
            };
            if let Some(spot) = widget.x.zip(widget.y) {
                place_card(&window, spot, card_ratio(&window, spot.0, spot.1), scale);
            }
            let (width, height) = widget_window_size(scale);
            let _ = window.set_size(tauri::LogicalSize::new(width, height));
        }
    }
    persist(&app, &state.config());
    broadcast(&app);
    Ok(state.snapshot())
}

/// Sets which local weekdays a todo comes back on, or an empty list for “once”. Like an
/// alarm it opens on its start time each selected day, starting from that first `startAt`.
#[tauri::command]
pub fn todo_set_repeat(
    app: AppHandle,
    todo_id: String,
    days: Vec<u8>,
) -> Result<TodosSnapshot, TodoError> {
    if !valid_todo_id(&todo_id) {
        return Err(TodoError::validation("That todo id is not valid."));
    }
    let mut days = days;
    days.sort_unstable();
    days.dedup();
    if days.iter().any(|day| *day > 6) {
        return Err(TodoError::validation(
            "A weekday has to be between 0 (Sunday) and 6 (Saturday).",
        ));
    }
    let state = app.state::<TodosState>();
    let todo = state.list().into_iter().find(|todo| todo.id == todo_id);
    let Some(todo) = todo else {
        return Err(TodoError::not_found(
            "That todo is not in the list yet. Refresh the todos first.",
        ));
    };
    if !days.is_empty() && start_time(&todo).is_none() {
        return Err(TodoError::validation(
            "Set a start time before repeating a todo.",
        ));
    }

    state.edit_config(|config| {
        config.repeats.retain(|entry| entry.todo_id != todo_id);
        if !days.is_empty() {
            config.repeats.push(TodoRepeat {
                todo_id: todo_id.clone(),
                days: days.clone(),
            });
        }
        // A different loop starts clean: an older dismissal no longer applies.
        config.auto_dismissed.retain(|entry| entry != &todo_id);
        config
            .repeat_dismissed
            .retain(|entry| entry.todo_id != todo_id);
    });
    persist(&app, &state.config());
    // The loop may already include today, so the widget can open right away.
    reconcile_widget(&app);
    broadcast(&app);
    Ok(state.snapshot())
}

/// Saves the Work time switch, its hours and its weekdays; every widget repaints from it.
/// A window that ends before it starts is refused, so the countdown never falls back to the
/// whole day without the panel saying why.
#[tauri::command]
pub fn todos_set_work_time(
    app: AppHandle,
    mut work_time: TodoWorkTime,
) -> Result<TodosSnapshot, TodoError> {
    // A weekday that does not exist is dropped here, so the day check sees what is stored.
    work_time.days.retain(|day| *day < 7);
    if work_time.enabled {
        let from = NaiveTime::parse_from_str(work_time.start.trim(), "%H:%M");
        let to = NaiveTime::parse_from_str(work_time.end.trim(), "%H:%M");
        match (from, to) {
            (Ok(from), Ok(to)) if from < to => {}
            (Ok(_), Ok(_)) => {
                return Err(TodoError::validation({
                    "The work time must end after it starts."
                }))
            }
            _ => {
                return Err(TodoError::validation({
                    "Set both work time hours as HH:MM."
                }))
            }
        }
        if work_time.days.is_empty() {
            return Err(TodoError::validation("Pick at least one work day."));
        }
    }
    let state = app.state::<TodosState>();
    state.edit_config(|config| config.work_time = work_time);
    persist(&app, &state.config());
    // The new hours decide at once whether the widgets belong on the desktop.
    reconcile_widget(&app);
    broadcast(&app);
    Ok(state.snapshot())
}

/// Stops the opening animation of one widget once the user has hovered it.
#[tauri::command]
pub fn todo_widget_attention(app: AppHandle, todo_id: String) -> TodosSnapshot {
    let state = app.state::<TodosState>();
    let mut changed = false;
    state.edit_config(|config| {
        if let Some(widget) = config
            .widgets
            .iter_mut()
            .find(|widget| widget.todo_id == todo_id)
        {
            if widget.attention_pending {
                widget.attention_pending = false;
                changed = true;
            }
        }
    });
    if changed {
        persist(&app, &state.config());
        broadcast(&app);
    }
    state.snapshot()
}

/// Re-creates every saved widget on launch, so they are part of the desktop again.
pub fn restore_widgets(app: &AppHandle) -> tauri::Result<()> {
    let config = app.state::<TodosState>().config();
    // Outside the working hours the widgets wait: the watcher opens them when the day starts.
    if !work_time_open(&config.work_time, Utc::now()) {
        return Ok(());
    }
    for widget in &config.widgets {
        // A hidden widget keeps its saved slot and look without a window; its switch opens it.
        if widget.hidden {
            continue;
        }
        if app
            .get_webview_window(&widget_label(&widget.todo_id))
            .is_some()
        {
            continue;
        }
        if let Err(error) = create_widget_window(app, widget) {
            eprintln!("flock: could not restore the todo widget: {error}");
        }
    }
    Ok(())
}

/// The window box for a widget: the card's resting size plus the animation halo on both
/// sides, times the user's scale. The card itself keeps the size it always had.
fn widget_window_size(scale: f64) -> (f64, f64) {
    (
        (WIDGET_CARD_WIDTH + 2.0 * WIDGET_HALO) * scale,
        (WIDGET_CARD_HEIGHT + 2.0 * WIDGET_HALO) * scale,
    )
}

/// How far the card sits inside its window, in physical pixels: the halo in CSS pixels times
/// the widget's zoom and the screen's pixel ratio.
fn card_offset(ratio: f64, scale: f64) -> i32 {
    (WIDGET_HALO * scale * ratio).round() as i32
}

/// The pixel ratio of the screen at a physical point. A window reports 1.0 until it has been
/// shown on a Retina screen, which is exactly when a widget is being placed, so the monitor
/// is asked first.
fn card_ratio(window: &WebviewWindow, x: i32, y: i32) -> f64 {
    window
        .available_monitors()
        .unwrap_or_default()
        .iter()
        .find(|monitor| {
            let origin = monitor.position();
            let size = monitor.size();
            x >= origin.x
                && y >= origin.y
                && x < origin.x + size.width as i32
                && y < origin.y + size.height as i32
        })
        .map(|monitor| monitor.scale_factor())
        .or_else(|| window.scale_factor().ok())
        .or_else(|| {
            window
                .app_handle()
                .primary_monitor()
                .ok()
                .flatten()
                .map(|monitor| monitor.scale_factor())
        })
        .unwrap_or(1.0)
}

/// Puts the window around the card's corner `point` (physical pixels). The position goes in as
/// points, so a window that still reports 1.0 cannot scale the placement a second time.
fn place_card(window: &WebviewWindow, point: (i32, i32), ratio: f64, scale: f64) {
    let offset = card_offset(ratio, scale);
    let _ = window.set_position(tauri::LogicalPosition::new(
        (point.0 - offset) as f64 / ratio,
        (point.1 - offset) as f64 / ratio,
    ));
}

fn create_widget_window(
    app: &AppHandle,
    widget: &TodoWidgetSettings,
) -> tauri::Result<WebviewWindow> {
    let settings = app.state::<SettingsState>().snapshot();
    let (width, height) = widget_window_size(widget.scale);
    let mut builder =
        WebviewWindowBuilder::new(
            app,
            widget_label(&widget.todo_id),
            // The halo rides in the URL: Rust owns the number, and the card pads by it.
            WebviewUrl::App(format!("index.html?halo={WIDGET_HALO}").into()),
        )
            .title("Flock Todo")
            .inner_size(width, height)
            .resizable(false)
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .skip_taskbar(true)
            .always_on_top(settings.always_on_top)
            .visible(false)
            .focused(false);

    #[cfg(target_os = "macos")]
    {
        builder = builder.accept_first_mouse(true);
    }

    let window = builder.build()?;

    // `.shadow(false)` above is the OS default for this window; setting it again after the
    // build makes sure no compositor shadow (macOS/Windows) creeps back around the card.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let _ = window.set_shadow(false);
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = window.set_visible_on_all_workspaces(true);
    }
    let _ = window.set_ignore_cursor_events(settings.click_through);

    place_widget(&window, widget);
    install_widget_handlers(&window);
    // A hidden desktop (or a widget hidden from its own switch) keeps the new window hidden
    // too; it shows with the next tray toggle or its switch.
    if desktop_visible() && !widget.hidden {
        window.show()?;
    }
    Ok(window)
}

/// Physical card rectangles of the todo widgets already on the desktop. The cards, not the
/// windows: the transparent halo around each one is not something the user placed.
fn widget_rects(window: &WebviewWindow) -> Vec<(i32, i32, u32, u32)> {
    let app = window.app_handle();
    let config = app.state::<TodosState>().config();
    app.webview_windows()
        .into_iter()
        .filter(|(label, _)| {
            label.starts_with(TODO_WIDGET_PREFIX) && label != window.label()
        })
        .filter_map(|(_, other)| {
            let todo_id = other.label().strip_prefix(TODO_WIDGET_PREFIX)?;
            let scale = config
                .widgets
                .iter()
                .find(|widget| widget.todo_id == todo_id)
                .map(|widget| widget.scale)
                .unwrap_or(DEFAULT_WIDGET_SCALE);
            let position = other.outer_position().ok()?;
            let size = other.outer_size().ok()?;
            let offset = card_offset(card_ratio(&other, position.x, position.y), scale);
            let shrink = 2 * offset as u32;
            Some((
                position.x + offset,
                position.y + offset,
                size.width.saturating_sub(shrink),
                size.height.saturating_sub(shrink),
            ))
        })
        .collect()
}

/// The monitor that contains `x, y`, else the window's current one, else the first one.
fn monitor_bounds(window: &WebviewWindow, x: i32, y: i32) -> Option<(i32, i32, i32, i32)> {
    let bounds = |monitor: &tauri::Monitor| {
        let origin = monitor.position();
        let size = monitor.size();
        (
            origin.x,
            origin.y,
            size.width as i32,
            size.height as i32,
        )
    };
    let monitors = window.available_monitors().ok()?;
    if let Some(monitor) = monitors.iter().find(|monitor| {
        let (mx, my, mw, mh) = bounds(monitor);
        x >= mx && y >= my && x < mx + mw && y < my + mh
    }) {
        return Some(bounds(monitor));
    }
    if let Ok(Some(current)) = window.current_monitor() {
        return Some(bounds(&current));
    }
    monitors.first().map(bounds)
}

fn widget_fits(
    point: (i32, i32),
    size: (u32, u32),
    bounds: (i32, i32, i32, i32),
    taken: &[(i32, i32, u32, u32)],
) -> bool {
    let (x, y) = point;
    let (mx, my, mw, mh) = bounds;
    if x < mx || y < my || x + size.0 as i32 > mx + mw || y + size.1 as i32 > my + mh {
        return false;
    }
    !taken.iter().any(|&(tx, ty, tw, th)| {
        x < tx + tw as i32 && tx < x + size.0 as i32 && y < ty + th as i32 && ty < y + size.1 as i32
    })
}

/// Where a new widget should go: the cascade point when it is on-screen and free, otherwise
/// the first free slot of a grid on that monitor. `None` only when the monitor is full.
fn find_widget_slot(
    base: (i32, i32),
    size: (u32, u32),
    bounds: (i32, i32, i32, i32),
    taken: &[(i32, i32, u32, u32)],
) -> Option<(i32, i32)> {
    for step in 0..WIDGET_CASCADE_STEPS {
        let point = (
            base.0 + WIDGET_CASCADE_STEP * step,
            base.1 + WIDGET_CASCADE_STEP * step,
        );
        if widget_fits(point, size, bounds, taken) {
            return Some(point);
        }
    }

    let (mx, my, mw, mh) = bounds;
    let start_x = mx + WIDGET_SCREEN_MARGIN;
    let start_y = my + WIDGET_SCREEN_MARGIN;
    let max_x = mx + mw - size.0 as i32 - WIDGET_SCREEN_MARGIN;
    let max_y = my + mh - size.1 as i32 - WIDGET_SCREEN_MARGIN;
    let step_x = size.0 as i32 + 12;
    let step_y = size.1 as i32 + 12;
    let mut y = start_y;
    while y <= max_y {
        let mut x = start_x;
        while x <= max_x {
            if widget_fits((x, y), size, bounds, taken) {
                return Some((x, y));
            }
            x += step_x;
        }
        y += step_y;
    }
    None
}

fn place_widget(window: &WebviewWindow, widget: &TodoWidgetSettings) {
    // Everything here is in card space — the saved spot, the size, the monitor and the other
    // widgets' cards. Only `place_card` drops the halo to position the window around it.
    let Some(base) = widget.x.zip(widget.y) else {
        // First widget: there is no saved spot to cascade from.
        let _ = window.center();
        return;
    };
    let ratio = card_ratio(window, base.0, base.1);
    let offset = card_offset(ratio, widget.scale);
    let Ok(size) = window.outer_size() else {
        if win::is_on_screen(window, base.0 - offset, base.1 - offset) {
            place_card(window, base, ratio, widget.scale);
        } else {
            let _ = window.center();
        }
        return;
    };
    let shrink = 2 * offset as u32;
    let card = (
        size.width.saturating_sub(shrink),
        size.height.saturating_sub(shrink),
    );
    let Some(bounds) = monitor_bounds(window, base.0, base.1) else {
        place_card(window, base, ratio, widget.scale);
        return;
    };
    let taken = widget_rects(window);
    match find_widget_slot(base, card, bounds, &taken) {
        Some(point) => place_card(window, point, ratio, widget.scale),
        None => {
            // Every slot is taken: at least keep the card fully on that monitor.
            place_card(
                window,
                (
                    base.0.clamp(bounds.0, bounds.0 + bounds.2 - card.0 as i32),
                    base.1.clamp(bounds.1, bounds.1 + bounds.3 - card.1 as i32),
                ),
                ratio,
                widget.scale,
            );
        }
    }
}

fn install_widget_handlers(window: &WebviewWindow) {
    let target = window.clone();
    window.on_window_event(move |event| match event {
        WindowEvent::Moved(_) | WindowEvent::Resized(_) => record_widget_bounds(&target),
        WindowEvent::CloseRequested { api, .. } => {
            // Closing hides the widget; unpinning removes it for good.
            api.prevent_close();
            let _ = target.hide();
        }
        _ => {}
    });
}

fn record_widget_bounds(window: &WebviewWindow) {
    let Ok(position) = window.outer_position() else {
        return;
    };
    let Some(todo_id) = window.label().strip_prefix(TODO_WIDGET_PREFIX) else {
        return;
    };
    let app = window.app_handle();
    let state = app.state::<TodosState>();
    let Some(widget) = state
        .config()
        .widgets
        .into_iter()
        .find(|widget| widget.todo_id == todo_id)
    else {
        return;
    };
    // Save the card's corner, not the window's: the halo around it changes with the scale.
    let offset = card_offset(card_ratio(window, position.x, position.y), widget.scale);
    let (x, y) = (position.x + offset, position.y + offset);
    if widget.x == Some(x) && widget.y == Some(y) {
        return;
    }
    state.edit_config(|config| {
        if let Some(widget) = config
            .widgets
            .iter_mut()
            .find(|widget| widget.todo_id == todo_id)
        {
            widget.x = Some(x);
            widget.y = Some(y);
        }
    });
    if state.should_persist() {
        persist(app, &state.config());
    }
}
