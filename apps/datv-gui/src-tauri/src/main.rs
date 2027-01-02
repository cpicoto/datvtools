// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 cpicoto

//! The desktop application (docs/GUI-PLAN.md). This side finds the receivers, runs them with
//! `datv-supervisor`, and tells the windows what happens; the windows are in `../src`.

// no console window behind the application on Windows
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod settings;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use datv_supervisor::{args, tools, Event, LogLine, Radio, Receiver, Supervisor, Tool};
use serde::Serialize;
use tauri::async_runtime::spawn_blocking;
use tauri::{
    AppHandle, Emitter, Manager, RunEvent, State, WebviewUrl, WebviewWindowBuilder, WindowEvent,
};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

use settings::Settings;

/// The event that carries every [`Event`] of the supervisor to the windows.
const RECEIVER_EVENT: &str = "receiver-event";

struct App {
    supervisor: Supervisor,
    /// The programs found last: only these are ever started.
    tools: Mutex<Vec<Tool>>,
    settings: Mutex<Settings>,
    settings_file: PathBuf,
    /// Why the settings could not be read, until they are saved again.
    settings_error: Mutex<Option<String>>,
    /// Whether the user is being asked to stop the receivers.
    asking: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl App {
    fn tool(&self, name: &str) -> Result<Tool, String> {
        lock(&self.tools)
            .iter()
            .find(|t| t.name == name)
            .cloned()
            .ok_or_else(|| format!("{name} was not found"))
    }
}

/// What the Receivers window shows of the programs.
#[derive(Serialize)]
struct Found {
    tools: Vec<Tool>,
    /// The folder the user chose.
    tools_folder: Option<PathBuf>,
    settings_error: Option<String>,
}

/// Where receivers are looked for: `DATVTOOLS_DIR` (for development), the folder the user chose,
/// the application's own, and the `PATH`.
fn folders(chosen: Option<PathBuf>) -> Vec<PathBuf> {
    let own = std::env::current_exe()
        .ok()
        .and_then(|p| Some(p.parent()?.to_owned()));
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::var_os("DATVTOOLS_DIR")
        .map(PathBuf::from)
        .into_iter()
        .chain(chosen)
        .chain(own)
        // a relative entry would mean whatever folder the application was started in
        .chain(std::env::split_paths(&path).filter(|p| p.is_absolute()))
        .collect()
}

/// Looks for the receivers again.
#[tauri::command]
async fn find_tools(app: AppHandle) -> Result<Found, String> {
    let work = move || {
        let state: State<'_, App> = app.state();
        let tools_folder = lock(&state.settings).tools_folder.clone();
        let tools = tools::find(&folders(tools_folder.clone()));
        lock(&state.tools).clone_from(&tools);
        let settings_error = lock(&state.settings_error).clone();
        Found {
            tools,
            tools_folder,
            settings_error,
        }
    };
    spawn_blocking(work).await.map_err(|e| e.to_string())
}

/// Lets the user choose the folder with the receivers. False if they chose none.
#[tauri::command]
async fn choose_tools_folder(app: AppHandle) -> Result<bool, String> {
    let work = move || {
        let state: State<'_, App> = app.state();
        let title = "Folder with the datvtools receivers";
        let Some(folder) = app.dialog().file().set_title(title).blocking_pick_folder() else {
            return Ok(false);
        };
        let folder = folder.into_path().map_err(|e| e.to_string())?;
        let mut settings = lock(&state.settings);
        let mut new = settings.clone();
        new.tools_folder = Some(folder);
        new.save(&state.settings_file)?;
        *settings = new;
        *lock(&state.settings_error) = None;
        Ok(true)
    };
    spawn_blocking(work).await.map_err(|e| e.to_string())?
}

/// The radios a receiver sees, looked for with the arguments typed for it.
#[tauri::command]
async fn list_radios(
    state: State<'_, App>,
    tool: String,
    arguments: String,
) -> Result<Vec<Radio>, String> {
    let tool = state.tool(&tool)?;
    let arguments = args::split(&arguments)?;
    spawn_blocking(move || tools::radios(&tool.path, &arguments))
        .await
        .map_err(|e| e.to_string())?
}

/// Starts a receiver, on the radio with this serial number if one is given.
#[tauri::command]
async fn start_receiver(
    state: State<'_, App>,
    tool: String,
    arguments: String,
    serial: Option<String>,
) -> Result<u32, String> {
    let tool = state.tool(&tool)?;
    let mut arguments = args::split(&arguments)?;
    if let Some(serial) = serial.filter(|_| tool.takes("--serial")) {
        // what the user typed comes first
        if !args::has(&arguments, "--serial") {
            arguments.extend(["--serial".into(), serial]);
        }
    }
    state.supervisor.start(&tool.path, &arguments)
}

#[tauri::command]
async fn stop_receiver(state: State<'_, App>, id: u32) -> Result<(), String> {
    state.supervisor.stop(id);
    Ok(())
}

#[tauri::command]
async fn restart_receiver(state: State<'_, App>, id: u32) -> Result<(), String> {
    state.supervisor.restart(id)
}

#[tauri::command]
async fn remove_receiver(app: AppHandle, state: State<'_, App>, id: u32) -> Result<(), String> {
    state.supervisor.remove(id)?;
    if let Some(w) = app.get_webview_window(&log_label(id)) {
        w.close().map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
async fn receivers(state: State<'_, App>) -> Result<Vec<Receiver>, String> {
    Ok(state.supervisor.receivers())
}

#[tauri::command]
async fn receiver_log(state: State<'_, App>, id: u32) -> Result<Vec<LogLine>, String> {
    Ok(state.supervisor.log(id))
}

fn log_label(id: u32) -> String {
    format!("log-{id}")
}

/// Opens the Log window of a receiver, or brings it to the front.
// async: on Windows, making a window in a command that is not would hang
#[tauri::command]
async fn open_log(app: AppHandle, state: State<'_, App>, id: u32) -> Result<(), String> {
    let label = log_label(id);
    if let Some(w) = app.get_webview_window(&label) {
        let shown = w.unminimize().and_then(|()| w.set_focus());
        return shown.map_err(|e| e.to_string());
    }
    let all = state.supervisor.receivers();
    let r = all.iter().find(|r| r.id == id).ok_or("no such receiver")?;
    WebviewWindowBuilder::new(
        &app,
        label,
        WebviewUrl::App(format!("index.html?log={id}").into()),
    )
    .title(format!("Log: {} ({id})", r.name))
    .inner_size(820.0, 460.0)
    .min_inner_size(420.0, 240.0)
    .build()
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// The Receivers window is the application: closing it stops the receivers and quits. With
/// receivers running, the user is asked first.
fn on_window_event(window: &tauri::Window, event: &WindowEvent) {
    let WindowEvent::CloseRequested { api, .. } = event else {
        return;
    };
    if window.label() != "main" {
        return;
    }
    api.prevent_close();
    let app = window.app_handle().clone();
    let state: State<'_, App> = window.state();
    if !state.supervisor.any_running() {
        app.exit(0);
        return;
    }
    // the taskbar can ask again to close the window while the question is open
    if state.asking.swap(true, Ordering::Relaxed) {
        return;
    }
    window
        .dialog()
        .message("Receivers are running. Closing this window stops them.")
        .title("Stop the receivers?")
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Stop and quit".into(),
            "Cancel".into(),
        ))
        .parent(window)
        .show(move |quit| {
            app.state::<App>().asking.store(false, Ordering::Relaxed);
            if quit {
                app.exit(0);
            }
        });
}

fn main() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let settings_file = app.path().app_config_dir()?.join("settings.json");
            let (settings, error) = match Settings::load(&settings_file) {
                Ok(s) => (s, None),
                Err(e) => (Settings::default(), Some(e)),
            };
            let handle = app.handle().clone();
            let supervisor = Supervisor::new(move |event: Event| {
                // fails only while the application is closing
                let _ = handle.emit(RECEIVER_EVENT, event);
            });
            app.manage(App {
                supervisor,
                tools: Mutex::default(),
                settings: Mutex::new(settings),
                settings_file,
                settings_error: Mutex::new(error),
                asking: AtomicBool::new(false),
            });
            Ok(())
        })
        .on_window_event(on_window_event)
        .invoke_handler(tauri::generate_handler![
            find_tools,
            choose_tools_folder,
            list_radios,
            start_receiver,
            stop_receiver,
            restart_receiver,
            remove_receiver,
            receivers,
            receiver_log,
            open_log,
        ])
        .build(tauri::generate_context!())
        .expect("the application's own configuration is valid");
    app.run(|app, event| {
        if let RunEvent::Exit = event {
            // however the application ends, the radios are stopped before it is gone
            app.state::<App>().supervisor.shutdown();
        }
    });
}
