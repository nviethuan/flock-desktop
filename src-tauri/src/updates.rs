//! Auto-update, driven from Rust rather than from each window.
//!
//! Every clock is its own webview, so a check started from JavaScript would run once per
//! window and download the same installer several times. One check per launch lives here
//! instead; the tray menu is the only update control and mirrors the state of this module.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use serde::Serialize;
use tauri::{AppHandle, Manager};
use tauri_plugin_updater::UpdaterExt;

use crate::settings::UpdateMode;
use crate::tray;

/// What the tray item reports. `state` is a small stable vocabulary: idle / checking /
/// current / available / downloading / installing / restarting / error / disabled.
/// `available` means an update was found but the user has to accept it (`update_mode = check`).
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

/// The last status (so the tray can label itself) and the one-check-at-a-time flag.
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
    // The tray menu is the only update control, so it mirrors the state as it changes.
    tray::refresh_updates(app, Some(&status));
}

/// The last status: the tray label and its click behaviour both read it.
pub fn current_status(app: &AppHandle) -> Option<UpdateStatus> {
    app.try_state::<UpdatesState>()
        .and_then(|state| state.status.lock().ok().and_then(|slot| slot.clone()))
}

/// The tray item's text and whether it can be clicked right now.
pub fn tray_item(status: Option<&UpdateStatus>) -> (String, bool) {
    let Some(status) = status else {
        return ("Check for updates…".to_string(), true);
    };
    let version = status.version.as_deref().unwrap_or("the new version");
    match status.state {
        "disabled" => ("Updates unavailable in this build".to_string(), false),
        "checking" => ("Checking for updates…".to_string(), false),
        "current" => ("Up to date".to_string(), true),
        "available" => (format!("Update to {version}"), true),
        "downloading" => {
            let percent = status
                .progress
                .map(|progress| format!(" {}%", progress.round() as i64))
                .unwrap_or_default();
            (format!("Downloading {version}{percent}…"), false)
        }
        "installing" => (format!("Installing {version}…"), false),
        "restarting" => ("Restarting…".to_string(), false),
        "error" => ("Update check failed — try again".to_string(), true),
        _ => ("Check for updates…".to_string(), true),
    }
}

/// Tray entry point: check, or accept an update that is already offered.
pub fn tray_click(app: &AppHandle) {
    let offered = current_status(app)
        .is_some_and(|status| status.state == "available");
    if offered {
        install_update(app.clone());
    } else {
        check_updates(app.clone());
    }
}

/// The tray's update item when no update is on offer: check now.
pub fn check_updates(app: AppHandle) {
    // In `auto` mode a click behaves exactly like the launch check; otherwise it only
    // looks, and the found update waits in the tray menu for the user to accept it.
    spawn(&app, crate::settings::update_mode(&app) == UpdateMode::Auto);
}

/// The tray's "Update to <version>" item: download, install and restart, whatever the mode.
pub fn install_update(app: AppHandle) {
    spawn(&app, true);
}

/// The launch check. `update_mode` decides whether it runs at all and whether it installs.
pub fn start(app: &AppHandle) {
    let app = app.clone();

    // A debug build must never replace itself with a released installer, and the tray item
    // says so instead of checking.
    if cfg!(debug_assertions) {
        publish(&app, UpdateStatus::disabled());
        return;
    }

    let mode = crate::settings::update_mode(&app);
    if mode == UpdateMode::Never {
        // Nothing happens on launch; the tray item still checks when asked.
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
