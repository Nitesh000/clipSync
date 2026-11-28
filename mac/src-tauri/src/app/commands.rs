//! `invoke` commands for the windows. Errors are returned as strings.

use std::path::PathBuf;

use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, State};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_dialog::DialogExt;

use super::AppState;
use crate::core::DeviceStatus;
use crate::plugin::{external, PluginInfo};

type Res<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub fn handler() -> impl Fn(tauri::ipc::Invoke) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        start_pairing,
        cancel_pairing,
        devices,
        rename_device,
        rename_self,
        unpair,
        plugins,
        set_plugin,
        settings,
        set_setting,
        choose_download_dir,
        send_files,
        pick_files,
        cancel_transfer,
        open_plugins_folder,
        reveal,
        transfers,
        about,
        open_link,
    ]
}

pub const WEBSITE: &str = "https://clipsync.thecodingant.in";
pub const PRIVACY: &str = "https://clipsync.thecodingant.in/privacy";
pub const KOFI: &str = "https://ko-fi.com/nitesh000";

#[tauri::command]
fn about(app: AppHandle) -> Value {
    json!({ "version": app.package_info().version.to_string(), "website": WEBSITE, "privacy": PRIVACY, "kofi": KOFI })
}

/// Opens one of our own links in the default browser. Only these three:
/// the webview must never be able to open arbitrary URLs.
#[tauri::command]
fn open_link(which: String) -> Res<()> {
    let url = match which.as_str() {
        "website" => WEBSITE,
        "privacy" => PRIVACY,
        "kofi" => KOFI,
        other => return Err(format!("unknown link {other}")),
    };
    super::open_url(url);
    Ok(())
}

/// Recent and running transfers, for a Transfers window opened mid-way.
#[tauri::command]
async fn transfers(state: State<'_, AppState>) -> Res<Value> {
    Ok(state.core.plugin_command("files", "transfers", json!({})).await.unwrap_or_else(|_| json!([])))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Pairing {
    uri: String,
    svg: String,
    expires_at: i64,
    addresses: Vec<String>,
}

#[tauri::command]
fn start_pairing(state: State<'_, AppState>) -> Res<Pairing> {
    let info = state.core.start_pairing();
    let svg = qrcode::QrCode::new(info.uri.as_bytes())
        .map_err(err)?
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(240, 240)
        .quiet_zone(true)
        .dark_color(qrcode::render::svg::Color("#000000"))
        .light_color(qrcode::render::svg::Color("#ffffff"))
        .build();
    Ok(Pairing { uri: info.uri, svg, expires_at: info.expires_at, addresses: info.addresses })
}

#[tauri::command]
fn cancel_pairing(state: State<'_, AppState>) {
    state.core.cancel_pairing();
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DevicesView {
    name: String,
    addresses: Vec<String>,
    devices: Vec<DeviceStatus>,
}

#[tauri::command]
fn devices(state: State<'_, AppState>) -> DevicesView {
    DevicesView { name: state.core.identity().name(), addresses: state.core.addresses(), devices: state.core.devices() }
}

#[tauri::command]
fn rename_device(state: State<'_, AppState>, id: String, name: String) -> Res<()> {
    state.core.rename_device(&id, &name).map_err(err)
}

#[tauri::command]
async fn rename_self(state: State<'_, AppState>, name: String) -> Res<()> {
    state.core.rename_self(&name).await.map_err(err)
}

#[tauri::command]
async fn unpair(state: State<'_, AppState>, id: String) -> Res<()> {
    state.core.unpair(&id).await.map_err(err)
}

#[tauri::command]
async fn plugins(state: State<'_, AppState>) -> Res<Vec<PluginInfo>> {
    // Rescan so a folder dropped into plugins/ shows up right away.
    external::sync(&state.core, &external::plugins_dir()).await;
    // Fast transfer is shown as a Files option, not as its own feature.
    Ok(state.core.plugins().into_iter().filter(|p| p.id != "fastlane").collect())
}

#[tauri::command]
async fn set_plugin(state: State<'_, AppState>, id: String, enabled: bool) -> Res<()> {
    state.core.set_plugin_enabled(&id, enabled).await.map_err(err)
}

#[tauri::command]
fn settings(app: AppHandle, state: State<'_, AppState>) -> Value {
    let cfg = state.core.identity().snapshot();
    json!({
        "filesAutoAccept": cfg.files_auto_accept,
        "fastTransfer": state.core.plugins().iter().any(|p| p.id == "fastlane" && p.enabled),
        "downloadDir": cfg.download_dir.unwrap_or_else(crate::core::identity::downloads_dir),
        "launchAtLogin": app.autolaunch().is_enabled().unwrap_or(false),
        "pluginsDir": external::plugins_dir(),
    })
}

#[tauri::command]
fn set_setting(app: AppHandle, state: State<'_, AppState>, key: String, value: Value) -> Res<()> {
    match key.as_str() {
        "filesAutoAccept" => {
            let on = value.as_bool().ok_or("expected a boolean")?;
            state.core.identity().update(|c| c.files_auto_accept = on).map_err(err)?;
        }
        "launchAtLogin" => {
            let al = app.autolaunch();
            if value.as_bool() == Some(true) { al.enable() } else { al.disable() }.map_err(err)?;
            super::refresh_tray(&app);
        }
        other => return Err(format!("unknown setting {other}")),
    }
    Ok(())
}

#[tauri::command]
fn choose_download_dir(app: AppHandle) {
    let handle = app.clone();
    app.dialog().file().set_title("Save received files in…").pick_folder(move |dir| {
        if let Some(Ok(dir)) = dir.map(|d| d.into_path()) {
            let state = tauri::Manager::state::<AppState>(&handle);
            let _ = state.core.identity().update(|c| c.download_dir = Some(dir));
            let _ = tauri::Emitter::emit(&handle, "settings-changed", ());
        }
    });
}

#[tauri::command]
async fn send_files(app: AppHandle, paths: Vec<PathBuf>, peer: Option<String>) -> Res<()> {
    super::send_paths(&app, paths, peer).await;
    Ok(())
}

#[tauri::command]
fn pick_files(app: AppHandle, peer: Option<String>) {
    pick_and_send(app, peer);
}

pub fn pick_and_send(app: AppHandle, peer: Option<String>) {
    #[cfg(target_os = "macos")]
    let _ = app.show();
    let handle = app.clone();
    app.dialog().file().set_title("Send to your devices").pick_files(move |files| {
        let paths: Vec<PathBuf> = files.unwrap_or_default().into_iter().filter_map(|f| f.into_path().ok()).collect();
        if !paths.is_empty() {
            super::open_window(&handle, "drop");
            tauri::async_runtime::spawn(async move { super::send_paths(&handle, paths, peer).await });
        }
    });
}

#[tauri::command]
async fn cancel_transfer(state: State<'_, AppState>, stream_id: String) -> Res<()> {
    state.core.plugin_command("files", "cancel", json!({ "streamId": stream_id })).await.map(|_| ()).map_err(err)
}

#[tauri::command]
fn open_plugins_folder() -> Res<()> {
    let dir = external::plugins_dir();
    std::fs::create_dir_all(&dir).map_err(err)?;
    std::process::Command::new("/usr/bin/open").arg(&dir).spawn().map_err(err)?;
    Ok(())
}

#[tauri::command]
fn reveal(path: PathBuf) {
    super::ui::reveal_in_finder(&path);
}
