//! [`UiBridge`] for the desktop: native dialogs and clickable notifications.

use std::path::Path;
use std::sync::OnceLock;

use async_trait::async_trait;
use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

use crate::core::UiBridge;
use crate::plugin::Notice;

#[derive(Default)]
pub struct TauriUi {
    app: OnceLock<AppHandle>,
}

impl TauriUi {
    pub fn set_app(&self, app: AppHandle) {
        let _ = self.app.set(app);
        init_notifications();
    }
}

#[async_trait]
impl UiBridge for TauriUi {
    async fn confirm(&self, title: &str, message: &str) -> bool {
        let Some(app) = self.app.get() else { return false };
        #[cfg(target_os = "macos")]
        let _ = app.show();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut dlg = app
            .dialog()
            .message(message)
            .title(title)
            .kind(MessageDialogKind::Info)
            .buttons(MessageDialogButtons::OkCancelCustom("Allow".into(), "Deny".into()));
        // Attach as a sheet to the pairing window when it's open.
        if let Some(w) = app.get_webview_window("pair") {
            dlg = dlg.parent(&w);
        }
        dlg.show(move |ok| {
            let _ = tx.send(ok);
        });
        rx.await.unwrap_or(false)
    }

    fn notify(&self, n: Notice) {
        // mac-notification-sys blocks until the notification is handled when
        // waiting for a click, so give each one its own thread.
        let app = self.app.get().cloned();
        std::thread::spawn(move || {
            let mut opts = mac_notification_sys::Notification::new();
            opts.wait_for_click(n.reveal.is_some() || n.open_transfers);
            let res = mac_notification_sys::send_notification(&n.title, None, &n.body, Some(&opts));
            if !matches!(res, Ok(mac_notification_sys::NotificationResponse::Click)) {
                return;
            }
            if let Some(path) = n.reveal {
                reveal_in_finder(&path);
            } else if let (true, Some(app)) = (n.open_transfers, app) {
                let a = app.clone();
                let _ = app.run_on_main_thread(move || super::open_window(&a, "drop"));
            }
        });
    }
}

fn init_notifications() {
    // Inside the .app bundle this is our own id; under `tauri dev` it falls
    // back to a system app so notifications still show.
    let id = mac_notification_sys::get_bundle_identifier_or_default("ClipSync");
    let _ = mac_notification_sys::set_application(&id);
}

pub fn reveal_in_finder(path: &Path) {
    let _ = std::process::Command::new("/usr/bin/open").arg("-R").arg(path).spawn();
}

pub fn alert(app: &AppHandle, title: &str, message: &str) {
    #[cfg(target_os = "macos")]
    let _ = app.show();
    app.dialog().message(message).title(title).kind(MessageDialogKind::Warning).show(|_| {});
}
