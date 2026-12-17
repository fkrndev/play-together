//! Launcher shell: owns the engine process lifecycle and exposes session
//! control + config persistence to the Svelte frontend.

mod engine;
mod host;

use std::sync::Mutex;

use engine::EngineState;
use host::HostState;
use pt_ipc::proto::{SessionConfig, ToEngine};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, State};

/// A saved connection profile shown on the home screen.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedHost {
    pub label: String,
    pub host: String,
}

/// The only rendezvous the product talks to. Hardcoded so shipped
/// clients can't be pointed at a third-party signaling server.
const SIGNALING: &str = "signal.id-chess.my.id:9776";

/// Share codes are 8 lowercase base32 chars; tolerate `pt-` prefixes,
/// dashes, spaces and uppercase from whatever the user typed.
fn normalize_code(s: &str) -> String {
    s.to_lowercase()
        .trim_start_matches("pt-")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

fn yes() -> bool {
    true
}

fn default_quality() -> String {
    "seimbang".to_string()
}

/// What the user lets guests do while this PC is shared, remembered
/// between launches.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct HostSettings {
    #[serde(default = "yes")]
    allow_mouse: bool,
    #[serde(default = "yes")]
    allow_kbd: bool,
    #[serde(default = "yes")]
    allow_pad: bool,
    #[serde(default = "yes")]
    allow_clipboard: bool,
    /// Sync the clipboard when joining someone else's PC.
    #[serde(default = "yes")]
    join_clipboard: bool,
    #[serde(default = "default_quality")]
    quality: String,
    #[serde(default)]
    mute_app: String,
}

impl Default for HostSettings {
    fn default() -> Self {
        Self {
            allow_mouse: true,
            allow_kbd: true,
            allow_pad: true,
            allow_clipboard: true,
            join_clipboard: true,
            quality: default_quality(),
            mute_app: String::new(),
        }
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct LauncherConfig {
    #[serde(default)]
    hosts: Vec<SavedHost>,
    #[serde(default)]
    last_host: Option<String>,
    #[serde(default)]
    player_name: String,
    #[serde(default)]
    settings: HostSettings,
}

fn config_path(app: &AppHandle) -> std::path::PathBuf {
    app.path()
        .app_config_dir()
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
        .join("launcher.json")
}

fn load_config(app: &AppHandle) -> LauncherConfig {
    std::fs::read_to_string(config_path(app))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_config(app: &AppHandle, cfg: &LauncherConfig) {
    let p = config_path(app);
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_string_pretty(cfg) {
        let _ = std::fs::write(p, json);
    }
}

/// Wrapper: launcher UI persists last-host + player name on every start.
#[derive(Default)]
struct UiState {
    cfg: Mutex<LauncherConfig>,
}

#[tauri::command]
fn get_config(state: State<'_, UiState>) -> LauncherConfig {
    state.cfg.lock().unwrap().clone()
}

#[tauri::command]
fn save_ui_config(app: AppHandle, state: State<'_, UiState>, config: LauncherConfig) {
    *state.cfg.lock().unwrap() = config.clone();
    save_config(&app, &config);
}

#[tauri::command]
fn engine_start(app: AppHandle, state: State<'_, EngineState>) -> Result<(), String> {
    state.ensure(&app).map_err(|e| e.to_string())
}

#[tauri::command]
fn engine_stop(state: State<'_, EngineState>) -> Result<(), String> {
    state.kill().map_err(|e| e.to_string())
}

#[tauri::command]
fn session_start(
    app: AppHandle,
    state: State<'_, EngineState>,
    mut config: SessionConfig,
) -> Result<(), String> {
    // `host:port` entries are direct dials; anything else is a share
    // code that rendezvouses through our server — the frontend never
    // picks one. Codes are normalized (dashes/`pt-`/case tolerated).
    if let Some(h) = config.host.take() {
        if h.contains(':') {
            config.direct = Some(h);
        } else {
            config.host = Some(normalize_code(&h));
            config.signaling = Some(SIGNALING.to_string());
        }
    }
    config.validate().map_err(|e| e.to_string())?;
    state
        .send(&app, &ToEngine::StartSession { config })
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn session_stop(app: AppHandle, state: State<'_, EngineState>) -> Result<(), String> {
    state
        .send(&app, &ToEngine::StopSession)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn get_status(app: AppHandle, state: State<'_, EngineState>) -> Result<(), String> {
    state
        .send(&app, &ToEngine::GetStatus)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn discover(app: AppHandle, state: State<'_, EngineState>) -> Result<(), String> {
    state
        .send(&app, &ToEngine::Discover)
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[allow(unused_variables)] // tauri arg names must match the JS call
fn host_start(
    app: AppHandle,
    state: State<'_, HostState>,
    pin: String,
    name: String,
    allow_mouse: bool,
    allow_kbd: bool,
    allow_pad: bool,
    allow_clipboard: Option<bool>,
    mute_app: Option<String>,
    quality: Option<String>,
) -> Result<(), String> {
    // The LAN/mDNS display name is the PC's own name — the `name`
    // field is the *player* identity, not the machine's.
    let pc_name = pt_discovery::computer_name();
    state
        .start(
            &app,
            &pin,
            &pc_name,
            SIGNALING,
            allow_mouse,
            allow_kbd,
            allow_pad,
            allow_clipboard.unwrap_or(true),
            mute_app.as_deref(),
            quality.as_deref(),
        )
        .map_err(|e| e.to_string())
}

/// Processes currently holding an audio session — feeds the
/// "block voice from" picker in the share card.
#[tauri::command]
fn audio_apps() -> Vec<pt_audio::capture::AudioApp> {
    #[cfg(windows)]
    {
        pt_audio::capture::audio_apps().unwrap_or_default()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Forget every pinned host certificate (`known_hosts.txt` of the
/// engine's default identity dir). Needed when a friend reinstalls and
/// their host identity legitimately changes.
#[tauri::command]
fn forget_hosts(app: AppHandle) -> Result<(), String> {
    let path = app
        .path()
        .config_dir()
        .map_err(|e| e.to_string())?
        .join("play-together")
        .join("client")
        .join("known_hosts.txt");
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

#[tauri::command]
fn host_stop(state: State<'_, HostState>) -> Result<(), String> {
    state.stop().map_err(|e| e.to_string())
}

/// Hide the launcher while streaming so WebView2 stops painting; the
/// engine's native window owns the screen during a session.
#[tauri::command]
async fn set_streaming(app: AppHandle, streaming: bool) -> Result<(), String> {
    let win = app
        .get_webview_window("main")
        .ok_or_else(|| "no main window".to_string())?;
    if streaming {
        win.hide().map_err(|e| e.to_string())
    } else {
        win.unminimize().map_err(|e| e.to_string())?;
        win.show().map_err(|e| e.to_string())?;
        win.set_focus().map_err(|e| e.to_string())
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,pt_launcher=debug".into()),
        )
        .init();

    tauri::Builder::default()
        .manage(EngineState::default())
        .manage(HostState::default())
        .manage(UiState::default())
        .invoke_handler(tauri::generate_handler![
            get_config,
            save_ui_config,
            engine_start,
            engine_stop,
            session_start,
            session_stop,
            get_status,
            discover,
            set_streaming,
            host_start,
            host_stop,
            forget_hosts,
            audio_apps,
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            let cfg = load_config(&handle);
            app.state::<UiState>().cfg.lock().unwrap().clone_from(&cfg);
            // Engine is spawned lazily on first use, not at launch.
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("launcher run")
        .run(|app, event| {
            if let tauri::RunEvent::ExitRequested { .. } | tauri::RunEvent::Exit = event {
                // The kill-on-close Job already guarantees the children
                // die even on a crash; this polite pass lets pt-host
                // send its Goodbye and the engine tear its session
                // down in order.
                let _ = app.state::<HostState>().stop();
                let _ = app.state::<EngineState>().kill();
            }
        });
}

