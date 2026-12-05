//! Auto-update, driven from Rust rather than from each window.
//!
//! Every clock is its own webview, so a check started from JavaScript would run once per
//! window and download the same installer several times. One check per launch lives here
//! instead; the windows only render the status this module publishes.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::UpdaterExt;

use crate::settings::UpdateMode;

/// Sent to every window whenever the updater state changes.
pub const STATUS_EVENT: &str = "updates://status";

/// What the settings panel shows. `state` is a small stable vocabulary the UI switches on:
/// idle / checking / current / available / downloading / installing / restarting / error /
/// disabled. `available` means an update was found but the user has to accept it
/// (`update_mode = check`).
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    pub state: &'static str,
    /// The version being downloaded/installed (the release's version, not the running one).
    pub version: Option<String>,
    /// Download progress in percent, when the server sends a content length.
    pub progress: Option<f64>,
    pub message: Option<String>,
}

impl UpdateStatus {
    fn plain(state: &'static str) -> Self {
        Self {
            state,
            version: None,
            progress: None,
            message: None,
        }
    }

    fn with_version(state: &'static str, version: &str) -> Self {
        Self {
            state,
            version: Some(version.to_string()),
            progress: None,
            message: None,
        }
    }

    /// Debug builds have no updater UI: a dev build must never offer to replace itself.
    fn disabled() -> Self {
        Self {
            state: "disabled",
            version: None,
            progress: None,
            message: None,
        }
    }

    fn error(message: String) -> Self {
        Self {
            state: "error",
            version: None,
            progress: None,
            message: Some(message),
        }
    }
}

/// The last status (so a panel opened later can catch up) and the one-check-at-a-time flag.
#[derive(Default)]
pub struct UpdatesState {
    status: Mutex<Option<UpdateStatus>>,
    running: AtomicBool,
}

fn publish(app: &AppHandle, status: UpdateStatus) {
    if let Some(state) = app.try_state::<UpdatesState>() {
        if let Ok(mut slot) = state.status.lock() {
            *slot = Some(status.clone());
        }
    }
    if let Err(error) = app.emit(STATUS_EVENT, &status) {
        eprintln!("flock: could not announce the update status: {error}");
    }
}

/// The panel asks for the current status when it opens, then listens for changes.
#[tauri::command]
pub fn update_status(state: tauri::State<'_, UpdatesState>) -> Option<UpdateStatus> {
    state.status.lock().ok().and_then(|slot| slot.clone())
}

/// The panel's "Check for updates" button.
#[tauri::command]
pub fn check_updates(app: AppHandle) {
    // In `auto` mode a click behaves exactly like the launch check; otherwise it only
    // looks, and the found update waits in the panel for the user to accept it.
    spawn(&app, crate::settings::update_mode(&app) == UpdateMode::Auto);
}

/// The panel's "Update to <version>" button: download, install and restart, whatever the mode.
#[tauri::command]
pub fn install_update(app: AppHandle) {
    spawn(&app, true);
}

/// The launch check. `update_mode` decides whether it runs at all and whether it installs.
pub fn start(app: &AppHandle) {
    let app = app.clone();

    // A debug build must never replace itself with a released installer, and the panel
    // hides the update line entirely when there is nothing it could do.
    if cfg!(debug_assertions) {
        publish(&app, UpdateStatus::disabled());
        return;
    }

    let mode = crate::settings::update_mode(&app);
    if mode == UpdateMode::Never {
        // Nothing happens on launch; the panel button still checks when asked.
        publish(&app, UpdateStatus::plain("idle"));
        return;
    }

    spawn(&app, mode == UpdateMode::Auto);
}

fn spawn(app: &AppHandle, install: bool) {
    let app = app.clone();
    let Some(state) = app.try_state::<UpdatesState>() else {
        return;
    };
    // A second click (or the startup check racing the button) must not start a second download.
    if state.running.swap(true, Ordering::SeqCst) {
        return;
    }

    publish(&app, UpdateStatus::plain("checking"));
    tauri::async_runtime::spawn(async move {
        run(&app, install).await;
        if let Some(state) = app.try_state::<UpdatesState>() {
            state.running.store(false, Ordering::SeqCst);
        }
    });
}

async fn run(app: &AppHandle, install: bool) {
    let updater = match app.updater() {
        Ok(updater) => updater,
        Err(error) => return publish(app, UpdateStatus::error(error.to_string())),
    };

    let update = match updater.check().await {
        Ok(Some(update)) => update,
        Ok(None) => return publish(app, UpdateStatus::plain("current")),
        Err(error) => return publish(app, UpdateStatus::error(error.to_string())),
    };

    let version = update.version.clone();

    // `check` mode stops here: the panel shows the offered version and waits for a click.
    if !install {
        return publish(app, UpdateStatus::with_version("available", &version));
    }

    let downloading = version.clone();
    let installing = version.clone();

    publish(app, UpdateStatus::with_version("downloading", &version));

    let progress_app = app.clone();
    let mut downloaded: u64 = 0;
    let mut last_bucket: i64 = -1;

    let installed = update
        .download_and_install(
            move |chunk_length, content_length| {
                downloaded += chunk_length as u64;
                let percent = content_length
                    .filter(|total| *total > 0)
                    .map(|total| (downloaded as f64 / total as f64) * 100.0);
                // Repainting on every chunk would flood the windows; ten buckets is plenty.
                if let Some(percent) = percent {
                    let bucket = (percent / 10.0).round() as i64;
                    if bucket == last_bucket {
                        return;
                    }
                    last_bucket = bucket;
                }
                publish(
                    &progress_app,
                    UpdateStatus {
                        state: "downloading",
                        version: Some(downloading.clone()),
                        progress: percent,
                        message: None,
                    },
                );
            },
            move || {
                publish(app, UpdateStatus::with_version("installing", &installing));
            },
        )
        .await;

    if let Err(error) = installed {
        return publish(app, UpdateStatus::error(error.to_string()));
    }

    // The new bundle is in place; a relaunch is what actually runs it.
    publish(app, UpdateStatus::with_version("restarting", &version));
    app.restart();
}
