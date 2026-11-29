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
        share_summary,
        send_share,
        cancel_share,
        show_window,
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

/// Files or folders dropped on the Transfers window, sent to its selected device.
#[tauri::command]
async fn send_files(app: AppHandle, paths: Vec<PathBuf>, peer: Option<String>) -> Res<()> {
    super::send_paths(&app, paths, peer).await
}

/// "Choose…" in the Transfers window: send straight to its selected device.
#[tauri::command]
fn pick_files(app: AppHandle, peer: Option<String>) {
    pick(&app, move |app, paths| {
        tauri::async_runtime::spawn(async move {
            if let Err(e) = super::send_paths(&app, paths, peer).await {
                super::ui::alert(&app, "Couldn’t send", &e);
            }
        });
    });
}

/// Tray "Send Files or Folders…": pick, then choose the device.
pub fn pick_and_share(app: AppHandle) {
    pick(&app, |app, paths| super::choose_device(&app, paths));
}

/// One Open panel for files and folders together (the dialog plugin can
/// only do one or the other), then `then` with what was chosen.
fn pick(app: &AppHandle, then: impl FnOnce(AppHandle, Vec<PathBuf>) + Send + 'static) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let paths = choose_files_and_folders();
        if !paths.is_empty() {
            then(handle, paths);
        }
    });
}

/// Runs the macOS Open panel modally. Main thread only.
fn choose_files_and_folders() -> Vec<PathBuf> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::NSString;

    let Some(mtm) = MainThreadMarker::new() else { return Vec::new() };
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(true);
    panel.setAllowsMultipleSelection(true);
    panel.setMessage(Some(&NSString::from_str("Choose files or folders to send")));
    panel.setPrompt(Some(&NSString::from_str("Choose")));
    // A menu-bar app isn't frontmost; bring the panel to the front.
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    if panel.runModal() != NSModalResponseOK {
        return Vec::new();
    }
    panel.URLs().iter().filter_map(|u| u.path()).map(|p| PathBuf::from(p.to_string())).collect()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ShareSummary {
    /// "Photos", "report.pdf" or "3 items".
    label: String,
    files: usize,
    bytes: u64,
    has_folder: bool,
    /// Why it can't be sent (an empty folder, too many files…).
    error: Option<String>,
}

/// What the "Send to…" picker is about to send. Walks folders, so it runs
/// on a blocking thread.
#[tauri::command]
async fn share_summary(state: State<'_, AppState>) -> Res<ShareSummary> {
    let paths = state.share.lock().unwrap().clone();
    if paths.is_empty() {
        return Err("Nothing to send.".into());
    }
    let first = paths[0].file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let label = if paths.len() == 1 { first } else { format!("{} items", paths.len()) };
    let res = tauri::async_runtime::spawn_blocking(move || crate::plugins::files::collect(&paths)).await.map_err(err)?;
    Ok(match res {
        Ok(c) => ShareSummary { label: c.label, files: c.entries.len(), bytes: c.bytes, has_folder: c.has_folder, error: None },
        Err(e) => ShareSummary { label, files: 0, bytes: 0, has_folder: false, error: Some(format!("{e:#}")) },
    })
}

/// The device was picked: send, close the picker, show the Transfers window.
#[tauri::command]
async fn send_share(app: AppHandle, state: State<'_, AppState>, peer: String) -> Res<()> {
    let paths = state.share.lock().unwrap().clone();
    if paths.is_empty() {
        return Err("Nothing to send.".into());
    }
    super::send_paths(&app, paths, Some(peer)).await?;
    state.share.lock().unwrap().clear();
    let a = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(w) = tauri::Manager::get_webview_window(&a, "send") {
            let _ = w.close();
        }
        super::open_window(&a, "drop");
    });
    Ok(())
}

#[tauri::command]
fn cancel_share(app: AppHandle, state: State<'_, AppState>) {
    state.share.lock().unwrap().clear();
    if let Some(w) = tauri::Manager::get_webview_window(&app, "send") {
        let _ = w.close();
    }
}

/// Open one of our own windows (unknown labels are ignored).
#[tauri::command]
fn show_window(app: AppHandle, label: String) {
    super::open_window(&app, &label);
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
