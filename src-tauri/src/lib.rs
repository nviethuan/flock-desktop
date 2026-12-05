mod settings;
mod sound;
mod todos;
mod tray;
mod updates;
mod win;

use tauri::{Manager, RunEvent};

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // The store is used from Rust only: one writer, no stale caches.
        .plugin(tauri_plugin_store::Builder::new().build())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        // The update endpoint, the signing pubkey and the artifact layout live in
        // tauri.conf.json; the check itself is in updates.rs.
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(updates::UpdatesState::default())
        .invoke_handler(tauri::generate_handler![
            settings::get_settings,
            settings::update_settings,
            settings::update_clock,
            settings::add_clock,
            settings::remove_clock,
            settings::time_zones,
            settings::read_skin_file,
            todos::todos_snapshot,
            todos::todos_set_config,
            todos::todos_refresh,
            todos::todos_create,
            todos::todos_update,
            todos::todos_set_completed,
            todos::todos_delete,
            todos::todo_widget_pin,
            todos::todo_widget_unpin,
            todos::todo_widget_style,
            todos::todo_set_repeat,
            todos::todo_widget_attention,
            updates::update_status,
            updates::check_updates,
            updates::install_update,
            sound::alert_sounds,
            sound::play_alert_sound,
            win::resize_clock_box,
            win::close_settings,
            win::show_settings,
            win::quit_app,
            win::platform,
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            let loaded = settings::load(&handle);

            app.manage(settings::SettingsState::new(loaded.clone()));
            // Todos are separate remote state: no todo field ever enters `settings.json`.
            app.manage(todos::TodosState::new(todos::load(&handle)));
            // A countdown that is still running after a relaunch keeps its alarm.
            settings::arm_alerts(&handle, &loaded);
            settings::apply_autostart(&handle, loaded.launch_at_login);
            // Before the first window exists, so the Dock icon never flashes on launch.
            win::apply_dock_visibility(&handle, loaded.hide_dock_icon);

            // Every clock is its own window, so none of them comes from tauri.conf.json.
            win::setup(&handle, &loaded)?;
            tray::build(&handle)?;

            // Every saved todo widget is part of the desktop layout.
            if let Err(error) = todos::restore_widgets(&handle) {
                eprintln!("flock: could not restore the todo widget: {error}");
            }
            // Once a minute, re-read the list so a todo's `startAt` can open its widget.
            todos::start_watcher(&handle);
            // The start-time check needs a list; load one without waiting for the panel.
            todos::request_list(&handle);

            if let Err(error) = settings::register_shortcut(&handle) {
                eprintln!("flock: global shortcut unavailable: {error}");
            }

            // Once per launch, after the windows exist: a new release installs itself and
            // the app restarts. Debug builds skip it (updates.rs).
            updates::start(&handle);

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Flock")
        .run(|app, event| {
            if let RunEvent::ExitRequested { .. } = event {
                settings::persist_now(app);
                if let Some(state) = app.try_state::<todos::TodosState>() {
                    todos::persist(app, &state.config_snapshot());
                }
            }
        });
}
