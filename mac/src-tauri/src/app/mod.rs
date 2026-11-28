//! The Tauri shell: menu-bar tray, small on-demand windows, dialogs and
//! notifications. All protocol logic lives in [`crate::core`].

mod commands;
mod ui;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tauri::menu::{CheckMenuItem, Menu, MenuBuilder, MenuItem, PredefinedMenuItem};
use tauri::tray::{TrayIcon, TrayIconBuilder};
use tauri::{AppHandle, Emitter, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, Wry};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};

use crate::core::{Core, CoreEvent, CoreOptions};
use crate::plugin::external;

pub struct AppState {
    pub core: Core,
    tray: Mutex<Option<TrayParts>>,
    pub last_received: Mutex<Option<PathBuf>>,
    pub hint: Mutex<Option<String>>,
    /// We bound the API socket, so we may remove it on exit. Never delete a
    /// socket another (running) instance owns.
    owns_socket: std::sync::atomic::AtomicBool,
}

struct TrayParts {
    icon: TrayIcon,
    status: MenuItem<Wry>,
    reveal: MenuItem<Wry>,
    hint: MenuItem<Wry>,
    autostart: CheckMenuItem<Wry>,
}

const TRAY_ICON: &[u8] = include_bytes!("../../icons/tray-template@2x.png");

pub fn run() {
    init_logging();
    crate::core::log_panics();
    // Single instance: if one is already serving the API socket, leave before
    // creating a tray icon, a Bonjour advert or a server.
    let sock = crate::api::socket_path();
    if std::os::unix::net::UnixStream::connect(&sock).is_ok() {
        tracing::info!("ClipSync is already running ({}); exiting", sock.display());
        return;
    }
    fix_path_env();

    let ui = Arc::new(ui::TauriUi::default());
    let core = match Core::new(CoreOptions::new(ui.clone())) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("can't start: {e:#}");
            eprintln!("ClipSync can't start: {e:#}");
            std::process::exit(1);
        }
    };

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_autostart::init(MacosLauncher::LaunchAgent, None))
        .manage(AppState {
            core: core.clone(),
            tray: Mutex::new(None),
            last_received: Mutex::new(None),
            hint: Mutex::new(None),
            owns_socket: Default::default(),
        })
        .invoke_handler(commands::handler())
        .setup(move |app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            ui.set_app(app.handle().clone());
            build_tray(app.handle())?;
            let handle = app.handle().clone();
            let core = core.clone();
            tauri::async_runtime::spawn(async move { start_core(handle, core).await });
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("building the Tauri app");

    app.run(|app, event| match event {
        // Closing the last window must not quit a menu-bar app.
        RunEvent::ExitRequested { api, code: None, .. } => api.prevent_exit(),
        // Files from the Share menu (our Share extension) or "Open With".
        RunEvent::Opened { urls } => {
            let paths: Vec<PathBuf> = urls.iter().filter_map(|u| u.to_file_path().ok()).collect();
            if !paths.is_empty() {
                let app = app.clone();
                tauri::async_runtime::spawn(async move { send_shared(app, paths).await });
            }
        }
        RunEvent::Exit => {
            let state = app.state::<AppState>();
            tauri::async_runtime::block_on(state.core.shutdown());
            if state.owns_socket.load(std::sync::atomic::Ordering::SeqCst) {
                let _ = std::fs::remove_file(crate::api::socket_path());
            }
        }
        _ => {}
    });
}

async fn start_core(app: AppHandle, core: Core) {
    for p in crate::plugins::builtins() {
        core.add_plugin(p, true).await;
    }
    external::sync(&core, &external::plugins_dir()).await;
    match crate::api::serve(core.clone(), &crate::api::socket_path()) {
        Ok(_) => app.state::<AppState>().owns_socket.store(true, std::sync::atomic::Ordering::SeqCst),
        // Lost a startup race with another instance.
        Err(e) if e.to_string().contains("already serving") => {
            tracing::info!("{e:#}; exiting");
            app.exit(0);
            return;
        }
        Err(e) => tracing::warn!("API socket disabled: {e:#}"),
    }
    if let Err(e) = core.start().await {
        tracing::error!("core failed to start: {e:#}");
        ui::alert(&app, "ClipSync couldn’t start", &format!("{e:#}"));
        return;
    }
    refresh_tray(&app);

    let mut events = core.subscribe();
    loop {
        let ev = match events.recv().await {
            Ok(ev) => ev,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(_) => break,
        };
        match &ev {
            CoreEvent::PeersChanged => refresh_tray(&app),
            CoreEvent::Plugin { plugin, topic, payload } if plugin == "files" && topic == "finished" => {
                if let Some(p) = payload.pointer("/detail/path").and_then(|v| v.as_str()) {
                    *app.state::<AppState>().last_received.lock().unwrap() = Some(p.into());
                    refresh_tray(&app);
                }
            }
            CoreEvent::Plugin { topic, payload, .. } if topic == "hint" => {
                *app.state::<AppState>().hint.lock().unwrap() = payload["message"].as_str().map(str::to_owned);
                refresh_tray(&app);
            }
            CoreEvent::Hint { message } => {
                *app.state::<AppState>().hint.lock().unwrap() = Some(message.clone());
                refresh_tray(&app);
            }
            _ => {}
        }
        let _ = app.emit("core", &ev);
    }
}

/// Files shared from Finder or another app. If ClipSync was just launched by
/// the share, give the phone a moment to (re)connect before sending.
async fn send_shared(app: AppHandle, paths: Vec<PathBuf>) {
    tracing::info!(files = paths.len(), "files shared to ClipSync");
    let core = app.state::<AppState>().core.clone();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while core.connected_count() == 0 && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    if core.connected_count() == 0 {
        ui::alert(&app, "No device connected", "Open ClipSync on your phone, on the same Wi-Fi as this Mac, then share the files again.");
        return;
    }
    let a = app.clone();
    let _ = app.run_on_main_thread(move || open_window(&a, "drop"));
    send_paths(&app, paths, None).await;
}

pub async fn send_paths(app: &AppHandle, paths: Vec<PathBuf>, peer: Option<String>) {
    let core = app.state::<AppState>().core.clone();
    for path in paths {
        let mut args = serde_json::json!({ "path": path });
        if let Some(p) = &peer {
            args["peer"] = p.clone().into();
        }
        if let Err(e) = core.plugin_command("files", "send", args).await {
            ui::alert(app, "Couldn’t send the file", &format!("{}: {e:#}", path.display()));
            break;
        }
    }
}

// -- tray ----------------------------------------------------------------------

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let status = MenuItem::with_id(app, "status", "Starting…", false, None::<&str>)?;
    let hint = MenuItem::with_id(app, "hint", "", true, None::<&str>)?;
    let reveal = MenuItem::with_id(app, "reveal", "Show Last Received File", false, None::<&str>)?;
    let autostart_on = app.autolaunch().is_enabled().unwrap_or(false);
    let autostart = CheckMenuItem::with_id(app, "autostart", "Open at Login", true, autostart_on, None::<&str>)?;
    let menu = tray_menu(app, &status, &hint, &reveal, &autostart, false)?;

    let icon = TrayIconBuilder::with_id("main")
        .icon(tauri::image::Image::from_bytes(TRAY_ICON)?)
        .icon_as_template(true)
        .tooltip("ClipSync")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| on_menu(app, event.id.as_ref()))
        .build(app)?;
    *app.state::<AppState>().tray.lock().unwrap() = Some(TrayParts { icon, status, reveal, hint, autostart });
    Ok(())
}

fn tray_menu(
    app: &AppHandle,
    status: &MenuItem<Wry>,
    hint: &MenuItem<Wry>,
    reveal: &MenuItem<Wry>,
    autostart: &CheckMenuItem<Wry>,
    with_hint: bool,
) -> tauri::Result<Menu<Wry>> {
    let mut b = MenuBuilder::new(app).item(status);
    if with_hint {
        b = b.item(hint);
    }
    b.separator()
        .text("send_file", "Send File…")
        .text("send_clip", "Send Clipboard")
        .text("drop", "Transfers…")
        .item(reveal)
        .separator()
        .text("pair", "Pair New Device…")
        .text("devices", "Devices…")
        .text("plugins", "Settings…")
        .separator()
        .text("website", "ClipSync Website")
        .text("kofi", "Support on Ko-fi ♥")
        .separator()
        .item(autostart)
        .item(&PredefinedMenuItem::separator(app)?)
        .item(&MenuItem::with_id(app, "quit", "Quit ClipSync", true, Some("CmdOrCtrl+Q"))?)
        .build()
}

pub fn refresh_tray(app: &AppHandle) {
    let state = app.state::<AppState>();
    let n = state.core.connected_count();
    let label = match n {
        0 => "No devices connected".to_owned(),
        1 => {
            let name = state.core.devices().into_iter().find(|d| d.connected).map(|d| d.name).unwrap_or_default();
            format!("Connected to {name}")
        }
        n => format!("{n} devices connected"),
    };
    let hint = state.hint.lock().unwrap().clone();
    let has_reveal = state.last_received.lock().unwrap().is_some();
    let tray = state.tray.lock().unwrap();
    if let Some(t) = tray.as_ref() {
        let _ = t.status.set_text(&label);
        let _ = t.icon.set_tooltip(Some(format!("ClipSync · {label}")));
        let _ = t.reveal.set_enabled(has_reveal);
        if let Some(h) = &hint {
            let _ = t.hint.set_text(format!("⚠︎ {}", ellipsize(h, 60)));
        }
        if let Ok(menu) = tray_menu(app, &t.status, &t.hint, &t.reveal, &t.autostart, hint.is_some()) {
            let _ = t.icon.set_menu(Some(menu));
        }
    }
}

fn ellipsize(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_owned()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

fn on_menu(app: &AppHandle, id: &str) {
    let state = app.state::<AppState>();
    match id {
        "pair" => open_window(app, "pair"),
        "devices" => open_window(app, "devices"),
        "plugins" => open_window(app, "plugins"),
        "drop" => open_window(app, "drop"),
        "send_file" => commands::pick_and_send(app.clone(), None),
        "send_clip" => {
            let core = state.core.clone();
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = core.plugin_command("clipboard", "send", serde_json::json!({})).await {
                    ui::alert(&app, "Couldn’t send the clipboard", &format!("{e:#}"));
                }
            });
        }
        "reveal" => {
            if let Some(p) = state.last_received.lock().unwrap().clone() {
                ui::reveal_in_finder(&p);
            }
        }
        "website" => open_url(commands::WEBSITE),
        "kofi" => open_url(commands::KOFI),
        "hint" => {
            let _ = std::process::Command::new("open").arg("x-apple.systempreferences:com.apple.preference.security").spawn();
        }
        "autostart" => {
            let al = app.autolaunch();
            let on = !al.is_enabled().unwrap_or(false);
            let res = if on { al.enable() } else { al.disable() };
            if let Err(e) = res {
                ui::alert(app, "Couldn’t change Open at Login", &e.to_string());
            }
            let tray = state.tray.lock().unwrap();
            if let Some(t) = tray.as_ref() {
                let _ = t.autostart.set_checked(al.is_enabled().unwrap_or(false));
            }
        }
        "quit" => app.exit(0),
        _ => {}
    }
}

// -- windows -------------------------------------------------------------------

pub fn open_url(url: &str) {
    let _ = std::process::Command::new("/usr/bin/open").arg(url).spawn();
}

pub fn open_window(app: &AppHandle, label: &str) {
    #[cfg(target_os = "macos")]
    let _ = app.show();
    if let Some(w) = app.get_webview_window(label) {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    let (title, w, h) = match label {
        "pair" => ("Pair New Device", 380.0, 560.0),
        "devices" => ("Devices", 460.0, 520.0),
        "plugins" => ("Settings", 460.0, 760.0),
        "drop" => ("Send Files", 360.0, 440.0),
        _ => return,
    };
    let built = WebviewWindowBuilder::new(app, label, WebviewUrl::App(format!("{label}.html").into()))
        .title(title)
        .inner_size(w, h)
        .resizable(label != "pair")
        .always_on_top(label == "drop")
        .focused(true)
        .build();
    match built {
        Ok(w) => {
            let _ = w.set_focus();
        }
        Err(e) => tracing::error!("opening {label} window: {e}"),
    }
}

// -- process setup -------------------------------------------------------------

fn init_logging() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    let dir = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join("Library/Logs");
    let path = dir.join("ClipSync.log");
    if std::fs::metadata(&path).map(|m| m.len() > 5 << 20).unwrap_or(false) {
        let _ = std::fs::rename(&path, dir.join("ClipSync.old.log"));
    }
    let file = std::fs::OpenOptions::new().create(true).append(true).open(&path);
    match file {
        // In `tauri dev` (a terminal attached) log to stderr; otherwise to the file.
        Ok(f) if !std::io::IsTerminal::is_terminal(&std::io::stderr()) => {
            tracing_subscriber::fmt().with_env_filter(filter).with_ansi(false).with_writer(Mutex::new(f)).init()
        }
        _ => tracing_subscriber::fmt().with_env_filter(filter).init(),
    }
}

/// Apps launched from Finder/launchd get a bare `PATH`, so external plugins
/// like `node` (Homebrew, nvm, volta…) wouldn't be found. Borrow the login
/// shell's `PATH`, with a timeout.
fn fix_path_env() {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let out = std::process::Command::new(shell)
            .args(["-ilc", "printf '\\n__CLIPSYNC_PATH__%s' \"$PATH\""])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output();
        let _ = tx.send(out);
    });
    if let Ok(Ok(out)) = rx.recv_timeout(std::time::Duration::from_secs(3)) {
        let s = String::from_utf8_lossy(&out.stdout);
        if let Some((_, path)) = s.rsplit_once("__CLIPSYNC_PATH__").filter(|(_, p)| p.contains('/')) {
            std::env::set_var("PATH", path.trim());
        }
    }
}
