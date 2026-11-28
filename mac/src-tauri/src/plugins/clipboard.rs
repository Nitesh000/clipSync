//! `clipboard` v1: text sync with echo suppression and relay between peers.
//!
//! A dedicated thread polls the pasteboard's `changeCount` (there is no change
//! event on macOS) and performs writes, so every pasteboard call happens on
//! one thread inside an autorelease pool.
//!
//! Power: the thread only polls while at least one peer has clipboard active;
//! otherwise it blocks with no timer at all. It runs at utility QoS so the
//! kernel may coalesce its wakeups with others. A disabled plugin has no
//! thread.

use std::collections::HashSet;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::core::crypto::sha256_hex;
use crate::plugin::{PeerRef, Plugin, PluginHost};

pub const ID: &str = "clipboard";
pub const MAX_TEXT_BYTES: usize = 1 << 20;
pub const DEFAULT_POLL: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, PartialEq, Default)]
pub enum ClipRead {
    Text(String),
    /// Password managers mark copies concealed/transient: never sync those.
    Concealed,
    /// Nothing textual (an image, files…).
    #[default]
    NoText,
    /// Text is there but the OS refused to hand it over (pasteboard privacy).
    Denied,
}

pub trait ClipboardBackend: Send + Sync + 'static {
    fn change_count(&self) -> i64;
    fn read(&self) -> ClipRead;
    fn write(&self, text: &str) -> bool;
    /// A message for the tray if the OS is configured to deny access.
    fn access_hint(&self) -> Option<String> {
        None
    }
}

enum Cmd {
    Write(String),
    /// Poll only while some peer has the clipboard plugin active.
    Active(bool),
    Stop,
}

enum Watch {
    Text(String),
    Denied,
}

#[derive(Default)]
struct State {
    host: Option<Arc<dyn PluginHost>>,
    cmd: Option<std_mpsc::Sender<Cmd>>,
    forward: Option<tokio::task::JoinHandle<()>>,
    /// Hash of the text we last applied or sent. The watcher ignores it, and
    /// incoming text with this hash isn't re-applied: no echo loops.
    last_hash: Option<String>,
    denied_hinted: bool,
    /// (peer id, connection) pairs with clipboard active.
    peers: HashSet<(String, u64)>,
}

pub struct ClipboardPlugin {
    backend: Arc<dyn ClipboardBackend>,
    poll: Duration,
    state: Arc<Mutex<State>>,
}

impl ClipboardPlugin {
    pub fn new(backend: Arc<dyn ClipboardBackend>, poll: Duration) -> Self {
        Self { backend, poll, state: Arc::default() }
    }

    #[cfg(feature = "clipboard")]
    pub fn macos() -> Self {
        Self::new(Arc::new(macos::MacPasteboard), DEFAULT_POLL)
    }
}

/// Send `text` to every active peer except `exclude`. `force` skips the
/// duplicate check (explicit "send clipboard" from the user).
async fn share(state: &Arc<Mutex<State>>, text: String, exclude: Option<&PeerRef>, force: bool) -> usize {
    if text.is_empty() || text.len() > MAX_TEXT_BYTES {
        tracing::debug!(len = text.len(), "clipboard text empty or over 1 MB; not sharing");
        return 0;
    }
    let hash = sha256_hex(text.as_bytes());
    let host = {
        let mut st = state.lock().unwrap();
        if !force && st.last_hash.as_deref() == Some(hash.as_str()) {
            return 0;
        }
        st.last_hash = Some(hash.clone());
        st.host.clone()
    };
    let Some(host) = host else { return 0 };
    let body = json!({ "text": text, "hash": hash });
    let mut sent = 0;
    for peer in host.peers(ID) {
        if exclude.is_some_and(|e| e.id == peer.id) {
            continue;
        }
        match host.send(&peer, ID, "text", body.clone()).await {
            Ok(()) => sent += 1,
            Err(e) => tracing::debug!(peer = %peer.id, "clipboard send failed: {e:#}"),
        }
    }
    sent
}

fn spawn_watcher(
    backend: Arc<dyn ClipboardBackend>,
    poll: Duration,
) -> (std_mpsc::Sender<Cmd>, mpsc::UnboundedReceiver<Watch>) {
    let (cmd_tx, cmd_rx) = std_mpsc::channel::<Cmd>();
    let (evt_tx, evt_rx) = mpsc::unbounded_channel();
    std::thread::Builder::new()
        .name("clipboard-watcher".into())
        .spawn(move || {
            set_utility_qos();
            let mut active = false;
            let mut last = backend.change_count();
            loop {
                let msg = if active {
                    cmd_rx.recv_timeout(poll)
                } else {
                    cmd_rx.recv().map_err(|_| std_mpsc::RecvTimeoutError::Disconnected)
                };
                match msg {
                    Ok(Cmd::Active(on)) => {
                        if on && !active {
                            // Copies made while nobody was connected aren't sent.
                            last = backend.change_count();
                        }
                        active = on;
                        tracing::debug!(active, "clipboard polling");
                        continue;
                    }
                    Ok(Cmd::Write(text)) => {
                        if !backend.write(&text) {
                            tracing::warn!("writing to the pasteboard failed");
                        }
                        // Our own write isn't a user copy.
                        last = backend.change_count();
                        continue;
                    }
                    Ok(Cmd::Stop) | Err(std_mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(std_mpsc::RecvTimeoutError::Timeout) => {}
                }
                let count = backend.change_count();
                if count == last {
                    continue;
                }
                last = count;
                let ev = match backend.read() {
                    ClipRead::Text(t) => Watch::Text(t),
                    ClipRead::Denied => Watch::Denied,
                    ClipRead::Concealed => {
                        tracing::debug!("skipping concealed/transient copy");
                        continue;
                    }
                    ClipRead::NoText => continue,
                };
                if evt_tx.send(ev).is_err() {
                    break;
                }
            }
            tracing::debug!("clipboard watcher stopped");
        })
        .expect("spawn clipboard thread");
    (cmd_tx, evt_rx)
}

fn set_utility_qos() {
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
        }
        const QOS_CLASS_UTILITY: u32 = 0x11;
        // SAFETY: only changes the calling thread's scheduling class.
        unsafe { pthread_set_qos_class_self_np(QOS_CLASS_UTILITY, 0) };
    }
}

#[async_trait]
impl Plugin for ClipboardPlugin {
    fn id(&self) -> &str {
        ID
    }
    fn version(&self) -> u32 {
        1
    }
    fn title(&self) -> &str {
        "Clipboard"
    }
    fn description(&self) -> &str {
        "Copy on one device, paste on the other. Text up to 1 MB. Passwords copied from password managers are never shared."
    }

    async fn on_attach(&self, host: Arc<dyn PluginHost>) {
        if let Some(hint) = self.backend.access_hint() {
            host.emit(ID, "hint", json!({ "message": hint }));
        }
        let (cmd, mut events) = spawn_watcher(self.backend.clone(), self.poll);
        let state = self.state.clone();
        let host2 = host.clone();
        let forward = tokio::spawn(async move {
            while let Some(ev) = events.recv().await {
                match ev {
                    Watch::Text(text) => {
                        share(&state, text, None, false).await;
                    }
                    Watch::Denied => {
                        let first = !std::mem::replace(&mut state.lock().unwrap().denied_hinted, true);
                        if first {
                            host2.emit(ID, "hint", json!({
                                "message": "macOS is blocking clipboard access. Allow ClipSync in System Settings → Privacy & Security → Paste from Other Apps."
                            }));
                        }
                    }
                }
            }
        });
        let present: HashSet<_> = host.peers(ID).into_iter().map(|p| (p.id, p.conn)).collect();
        if !present.is_empty() {
            let _ = cmd.send(Cmd::Active(true));
        }
        let mut st = self.state.lock().unwrap();
        st.peers = present;
        st.host = Some(host);
        st.cmd = Some(cmd);
        st.forward = Some(forward);
    }

    async fn on_peer_connected(&self, peer: &PeerRef) {
        let mut st = self.state.lock().unwrap();
        if st.peers.insert((peer.id.clone(), peer.conn)) && st.peers.len() == 1 {
            if let Some(cmd) = &st.cmd {
                let _ = cmd.send(Cmd::Active(true));
            }
        }
    }

    async fn on_peer_disconnected(&self, peer: &PeerRef) {
        let mut st = self.state.lock().unwrap();
        if st.peers.remove(&(peer.id.clone(), peer.conn)) && st.peers.is_empty() {
            if let Some(cmd) = &st.cmd {
                let _ = cmd.send(Cmd::Active(false));
            }
        }
    }

    async fn on_detach(&self) {
        let mut st = self.state.lock().unwrap();
        if let Some(cmd) = st.cmd.take() {
            let _ = cmd.send(Cmd::Stop);
        }
        if let Some(f) = st.forward.take() {
            f.abort();
        }
        st.host = None;
        st.peers.clear();
    }

    async fn on_message(&self, peer: &PeerRef, ty: &str, body: Value) {
        if ty != "text" {
            tracing::debug!(peer = %peer.id, "ignoring clipboard.{ty}");
            return;
        }
        let Some(text) = body.get("text").and_then(Value::as_str) else { return };
        if text.is_empty() || text.len() > MAX_TEXT_BYTES {
            return;
        }
        let hash = sha256_hex(text.as_bytes());
        if body.get("hash").and_then(Value::as_str).is_some_and(|h| !h.eq_ignore_ascii_case(&hash)) {
            tracing::debug!(peer = %peer.id, "clipboard hash mismatch; using computed hash");
        }
        let cmd = {
            let mut st = self.state.lock().unwrap();
            if st.last_hash.as_deref() == Some(hash.as_str()) {
                return; // We already have it: this is an echo.
            }
            st.last_hash = Some(hash);
            st.cmd.clone()
        };
        if let Some(cmd) = cmd {
            let _ = cmd.send(Cmd::Write(text.to_owned()));
        }
        // Relay phone A → phones B, C. `force` because we just set last_hash.
        share(&self.state, text.to_owned(), Some(peer), true).await;
    }

    async fn command(&self, cmd: &str, args: Value) -> anyhow::Result<Value> {
        match cmd {
            // Send explicit text, or the current Mac clipboard if none given.
            "send" => {
                let text = match args.get("text").and_then(Value::as_str) {
                    Some(t) => t.to_owned(),
                    None => {
                        let backend = self.backend.clone();
                        match tokio::task::spawn_blocking(move || backend.read()).await? {
                            ClipRead::Text(t) => t,
                            ClipRead::Denied => anyhow::bail!("macOS blocked ClipSync from reading the clipboard."),
                            _ => anyhow::bail!("The clipboard doesn’t contain any text."),
                        }
                    }
                };
                if text.len() > MAX_TEXT_BYTES {
                    anyhow::bail!("That text is too long to send (the limit is 1 MB).");
                }
                let sent = share(&self.state, text, None, true).await;
                Ok(json!({ "sent": sent }))
            }
            _ => anyhow::bail!("clipboard has no command {cmd:?}"),
        }
    }
}

// ---------------------------------------------------------------------------

/// In-memory pasteboard for tests and headless runs.
#[derive(Default)]
pub struct MemoryClipboard {
    inner: Mutex<(i64, ClipRead)>,
}

impl MemoryClipboard {
    /// Simulate the user copying something.
    pub fn user_copy(&self, read: ClipRead) {
        let mut g = self.inner.lock().unwrap();
        g.0 += 1;
        g.1 = read;
    }
    pub fn text(&self) -> Option<String> {
        match &self.inner.lock().unwrap().1 {
            ClipRead::Text(t) => Some(t.clone()),
            _ => None,
        }
    }
}

impl ClipboardBackend for MemoryClipboard {
    fn change_count(&self) -> i64 {
        self.inner.lock().unwrap().0
    }
    fn read(&self) -> ClipRead {
        let g = self.inner.lock().unwrap();
        if g.0 == 0 {
            ClipRead::NoText
        } else {
            g.1.clone()
        }
    }
    fn write(&self, text: &str) -> bool {
        self.user_copy(ClipRead::Text(text.to_owned()));
        true
    }
}

#[cfg(feature = "clipboard")]
mod macos {
    use objc2::rc::autoreleasepool;
    use objc2::runtime::NSObjectProtocol;
    use objc2::sel;
    use objc2_app_kit::{NSPasteboard, NSPasteboardAccessBehavior, NSPasteboardTypeString};
    use objc2_foundation::NSString;

    use super::{ClipRead, ClipboardBackend};

    /// nspasteboard.org markers set by password managers.
    const SKIP_TYPES: [&str; 2] = ["org.nspasteboard.ConcealedType", "org.nspasteboard.TransientType"];
    const TEXT_TYPES: [&str; 2] = ["public.utf8-plain-text", "NSStringPboardType"];

    /// Stateless: fetches `generalPasteboard` per call, so no Objective-C
    /// object outlives its autorelease pool or crosses threads.
    pub struct MacPasteboard;

    impl ClipboardBackend for MacPasteboard {
        fn change_count(&self) -> i64 {
            autoreleasepool(|_| NSPasteboard::generalPasteboard().changeCount() as i64)
        }

        fn read(&self) -> ClipRead {
            autoreleasepool(|_| {
                let pb = NSPasteboard::generalPasteboard();
                let mut has_text = false;
                if let Some(types) = pb.types() {
                    for t in types.iter() {
                        let t = t.to_string();
                        if SKIP_TYPES.contains(&t.as_str()) {
                            return ClipRead::Concealed;
                        }
                        has_text |= TEXT_TYPES.contains(&t.as_str());
                    }
                }
                if !has_text {
                    return ClipRead::NoText;
                }
                // SAFETY: NSPasteboardTypeString is an immutable AppKit constant.
                match pb.stringForType(unsafe { NSPasteboardTypeString }) {
                    Some(s) => ClipRead::Text(s.to_string()),
                    None => ClipRead::Denied,
                }
            })
        }

        fn write(&self, text: &str) -> bool {
            autoreleasepool(|_| {
                let pb = NSPasteboard::generalPasteboard();
                pb.clearContents();
                // SAFETY: as above.
                pb.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString })
            })
        }

        fn access_hint(&self) -> Option<String> {
            autoreleasepool(|_| {
                let pb = NSPasteboard::generalPasteboard();
                // `accessBehavior` exists from macOS 15.4.
                if !pb.respondsToSelector(sel!(accessBehavior)) {
                    return None;
                }
                (pb.accessBehavior() == NSPasteboardAccessBehavior::AlwaysDeny).then(|| {
                    "Clipboard access for ClipSync is set to Deny. Change it in System Settings → Privacy & Security → Paste from Other Apps.".into()
                })
            })
        }
    }
}
