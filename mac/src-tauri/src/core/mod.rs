//! The core: peers, plugin registry, server, pairing, discovery.
//! Has no Tauri dependency; the shell talks to it through [`UiBridge`] and
//! [`CoreEvent`]s.

pub mod crypto;
pub mod discovery;
pub mod frame;
pub mod identity;
pub mod pairing;
pub mod peer;
pub mod power;
pub mod server;

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use bytes::Bytes;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc};
use uuid::Uuid;

use self::discovery::Discovery;
use self::frame::{Envelope, Plain};
use self::identity::{Config, Identity, KeyStore};
use self::pairing::{PairingInfo, PairingSession};
use self::peer::Conn;
use crate::plugin::{intersect, Notice, PeerRef, Plugin, PluginDecl, PluginHost, PluginInfo, Registry};

pub const PROTOCOL_VERSION: u32 = 1;
pub const PLATFORM: &str = "macos";

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum CoreEvent {
    PeersChanged,
    PluginsChanged,
    #[serde(rename_all = "camelCase")]
    PairingFinished { ok: bool, name: String },
    Plugin { plugin: String, topic: String, payload: Value },
    Hint { message: String },
}

/// What the core needs from a UI. The Tauri shell implements this with
/// dialogs and macOS notifications; tests use [`AutoUi`].
#[async_trait]
pub trait UiBridge: Send + Sync {
    async fn confirm(&self, title: &str, message: &str) -> bool;
    fn notify(&self, notice: Notice);
}

/// Headless UI: answers every question with `accept`, logs notifications.
pub struct AutoUi {
    pub accept: bool,
}

#[async_trait]
impl UiBridge for AutoUi {
    async fn confirm(&self, title: &str, _message: &str) -> bool {
        tracing::info!("auto-{} {title:?}", if self.accept { "accepting" } else { "declining" });
        self.accept
    }
    fn notify(&self, n: Notice) {
        tracing::info!(title = %n.title, "notification");
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceStatus {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub paired_at: i64,
    pub connected: bool,
    pub address: Option<String>,
    pub active_plugins: Vec<String>,
}

pub struct CoreOptions {
    pub dir: PathBuf,
    pub keys: Arc<dyn KeyStore>,
    pub ui: Arc<dyn UiBridge>,
    /// Advertise over Bonjour (off in tests).
    pub advertise: bool,
    pub bind: IpAddr,
    /// Overrides the remembered port. `Some(0)` = random.
    pub port: Option<u16>,
}

impl CoreOptions {
    pub fn new(ui: Arc<dyn UiBridge>) -> Self {
        let dir = identity::data_dir();
        Self { keys: Identity::default_keystore(&dir), dir, ui, advertise: true, bind: Ipv4Addr::UNSPECIFIED.into(), port: None }
    }
}

#[derive(Clone)]
pub struct Core {
    inner: Arc<Inner>,
}

pub(crate) struct Inner {
    pub identity: Identity,
    pub registry: Registry,
    conns: Mutex<HashMap<String, Arc<Conn>>>,
    events: broadcast::Sender<CoreEvent>,
    pub ui: Arc<dyn UiBridge>,
    pub pairing: Mutex<Option<PairingSession>>,
    port: AtomicU16,
    next_conn: AtomicU64,
    discovery: Mutex<Option<Arc<Discovery>>>,
    host: Arc<dyn PluginHost>,
    opts_advertise: bool,
    opts_bind: IpAddr,
    opts_port: Option<u16>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl Core {
    pub fn new(opts: CoreOptions) -> Result<Self> {
        let identity = Identity::load(opts.dir, opts.keys)?;
        let (events, _) = broadcast::channel(256);
        let inner = Arc::new_cyclic(|weak: &Weak<Inner>| Inner {
            identity,
            registry: Registry::default(),
            conns: Mutex::default(),
            events,
            ui: opts.ui,
            pairing: Mutex::new(None),
            port: AtomicU16::new(0),
            next_conn: AtomicU64::new(1),
            discovery: Mutex::new(None),
            host: Arc::new(Host(weak.clone())),
            opts_advertise: opts.advertise,
            opts_bind: opts.bind,
            opts_port: opts.port,
            tasks: Mutex::default(),
        });
        Ok(Self { inner })
    }

    /// Register a plugin. Call before [`Core::start`] for built-ins; external
    /// plugins may be added later and are disabled until toggled on.
    pub async fn add_plugin(&self, plugin: Arc<dyn Plugin>, builtin: bool) -> bool {
        let id = plugin.id().to_owned();
        let enabled = match &self.inner.identity.config().enabled_plugins {
            Some(list) => list.contains(&id),
            None => builtin && plugin.enabled_by_default(),
        };
        if !self.inner.registry.add(plugin.clone(), builtin, enabled) {
            tracing::warn!("plugin id {id:?} rejected (reserved or taken by a built-in)");
            return false;
        }
        let started = !self.inner.tasks.lock().unwrap().is_empty();
        if enabled && started {
            plugin.on_attach(self.inner.host.clone()).await;
            self.inner.renegotiate_all().await;
        }
        self.inner.emit(CoreEvent::PluginsChanged);
        true
    }

    /// Remove a (non-built-in) plugin entirely, e.g. its folder was deleted.
    pub async fn remove_plugin(&self, id: &str) {
        let was_enabled = self.inner.registry.enabled(id).is_some();
        if let Some(p) = self.inner.registry.remove(id) {
            if was_enabled {
                self.inner.renegotiate_all().await;
                p.on_detach().await;
            }
            self.inner.emit(CoreEvent::PluginsChanged);
        }
    }

    /// Bind, attach enabled plugins, start serving and advertising.
    /// Returns the port.
    pub async fn start(&self) -> Result<u16> {
        let inner = &self.inner;
        for p in inner.registry.all_enabled() {
            p.on_attach(inner.host.clone()).await;
        }
        let preferred = inner.opts_port.unwrap_or_else(|| inner.identity.config().last_port);
        let listener = server::bind(inner.opts_bind, preferred).await?;
        let port = listener.local_addr()?.port();
        inner.port.store(port, Ordering::SeqCst);
        if inner.opts_port.is_none() {
            inner.identity.update(|c| c.last_port = port)?;
        }
        tracing::info!(port, "listening");

        let mut tasks = vec![tokio::spawn(server::accept_loop(inner.clone(), listener))];
        // Listening on every IPv4 address: take IPv6 too, same port.
        if inner.opts_bind == IpAddr::V4(Ipv4Addr::UNSPECIFIED) {
            if let Some(v6) = server::bind_v6(port) {
                tracing::info!(port, "listening on IPv6 too");
                tasks.push(tokio::spawn(server::accept_loop(inner.clone(), v6)));
            }
        }
        if inner.opts_advertise {
            match Discovery::start(&inner.identity.device_id(), &inner.identity.name(), port) {
                Ok(d) => *inner.discovery.lock().unwrap() = Some(Arc::new(d)),
                Err(e) => {
                    tracing::error!("Bonjour advertisement failed: {e:#}");
                    inner.emit(CoreEvent::Hint { message: "Your phone may not find this Mac on its own. Pair with the QR code, or connect by IP.".into() });
                }
            }
            tasks.push(tokio::spawn(network_monitor(Arc::downgrade(inner))));
        }
        inner.tasks.lock().unwrap().extend(tasks);
        Ok(port)
    }

    pub async fn shutdown(&self) {
        for t in self.inner.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
        let conns: Vec<_> = self.inner.conns.lock().unwrap().values().cloned().collect();
        for c in conns {
            c.close(1001, "shutting down");
        }
        if let Some(d) = self.inner.discovery.lock().unwrap().take() {
            d.shutdown();
        }
        for p in self.inner.registry.all_enabled() {
            p.on_detach().await;
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CoreEvent> {
        self.inner.events.subscribe()
    }

    pub fn identity(&self) -> &Identity {
        &self.inner.identity
    }

    pub fn host(&self) -> Arc<dyn PluginHost> {
        self.inner.host.clone()
    }

    pub fn port(&self) -> u16 {
        self.inner.port.load(Ordering::SeqCst)
    }

    /// `ip:port` for every LAN address, for "connect by IP".
    pub fn addresses(&self) -> Vec<String> {
        let port = self.port();
        discovery::local_ipv4s().into_iter().map(|ip| format!("{ip}:{port}")).collect()
    }

    /// Re-announce on Bonjour (wake, network change, rename).
    pub fn reannounce(&self) {
        if let Some(d) = self.inner.discovery.lock().unwrap().clone() {
            if let Err(e) = d.reregister() {
                tracing::warn!("re-advertise failed: {e:#}");
            }
        }
    }

    // -- devices --------------------------------------------------------------

    pub fn devices(&self) -> Vec<DeviceStatus> {
        let cfg = self.inner.identity.snapshot();
        let conns = self.inner.conns.lock().unwrap();
        cfg.peers
            .iter()
            .map(|p| {
                let c = conns.get(&p.id);
                DeviceStatus {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    platform: p.platform.clone(),
                    paired_at: p.paired_at,
                    connected: c.is_some(),
                    address: c.map(|c| c.addr.ip().to_string()),
                    active_plugins: c.map(|c| c.active()).unwrap_or_default(),
                }
            })
            .collect()
    }

    pub fn connected_count(&self) -> usize {
        self.inner.conns.lock().unwrap().len()
    }

    pub fn rename_device(&self, id: &str, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            bail!("Enter a name.");
        }
        if !self.inner.identity.rename_peer(id, name)? {
            bail!("That device is no longer paired.");
        }
        self.inner.emit(CoreEvent::PeersChanged);
        Ok(())
    }

    /// Rename this Mac (re-advertises; peers see it on their next hello).
    pub async fn rename_self(&self, name: &str) -> Result<()> {
        let name = name.trim().to_owned();
        if name.is_empty() {
            bail!("Enter a name.");
        }
        self.inner.identity.update(|c| c.name = name.clone())?;
        if let Some(d) = self.inner.discovery.lock().unwrap().clone() {
            d.rename(&name)?;
        }
        self.inner.renegotiate_all().await;
        Ok(())
    }

    pub async fn unpair(&self, id: &str) -> Result<()> {
        let conn = self.inner.conns.lock().unwrap().get(id).cloned();
        if let Some(conn) = conn {
            let _ = conn.send_envelope(Envelope::new("core", "unpair", json!({}))).await;
            conn.close(1000, "unpaired");
        }
        self.inner.identity.remove_peer(id)?;
        self.inner.emit(CoreEvent::PeersChanged);
        Ok(())
    }

    // -- pairing --------------------------------------------------------------

    /// Open a 2-minute pairing window. The QR includes `h`/`p` for direct
    /// connection: this Mac's LAN address, or `host` if given (e.g. 10.0.2.2
    /// for the Android emulator).
    pub fn start_pairing(&self) -> PairingInfo {
        self.start_pairing_with_host(None)
    }

    pub fn start_pairing_with_host(&self, host: Option<&str>) -> PairingInfo {
        let ip = discovery::primary_ipv4().map(|ip| ip.to_string());
        let host = host.map(str::to_owned).or(ip);
        let direct = host.as_deref().map(|h| (h, self.port()));
        let session = PairingSession::new(&self.inner.identity.device_id(), &self.inner.identity.name(), direct)
            .with_v6(discovery::primary_ipv6_link_local());
        let info = PairingInfo { uri: session.uri.clone(), expires_at: session.expires_at, addresses: self.addresses() };
        *self.inner.pairing.lock().unwrap() = Some(session);
        info
    }

    pub fn cancel_pairing(&self) {
        self.inner.pairing.lock().unwrap().take();
    }

    // -- plugins --------------------------------------------------------------

    pub fn plugins(&self) -> Vec<PluginInfo> {
        self.inner.registry.list()
    }

    pub async fn set_plugin_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let inner = &self.inner;
        let plugin = inner.registry.get(id).ok_or_else(|| anyhow!("no plugin {id:?}"))?;
        let prev = inner.registry.set_enabled(id, enabled).expect("exists");
        if prev == enabled {
            return Ok(());
        }
        let ids = inner.registry.enabled_ids();
        inner.identity.update(|c| c.enabled_plugins = Some(ids))?;
        tracing::info!(plugin = id, enabled, "plugin toggled");
        if enabled {
            plugin.on_attach(inner.host.clone()).await;
            inner.renegotiate_all().await;
        } else {
            // Tell peers first so they stop sending, then stop the plugin.
            inner.renegotiate_all().await;
            plugin.on_detach().await;
        }
        inner.emit(CoreEvent::PluginsChanged);
        inner.emit(CoreEvent::PeersChanged);
        Ok(())
    }

    /// Run a local command on an enabled plugin (tray, UI, API socket).
    pub async fn plugin_command(&self, id: &str, cmd: &str, args: Value) -> Result<Value> {
        let p = self.inner.registry.enabled(id).ok_or_else(|| anyhow!("plugin {id:?} is not enabled"))?;
        p.command(cmd, args).await
    }
}

impl Inner {
    pub(crate) fn emit(&self, e: CoreEvent) {
        let _ = self.events.send(e);
    }

    pub(crate) fn next_conn_id(&self) -> u64 {
        self.next_conn.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn hello_envelope(&self) -> Envelope {
        Envelope::new(
            "core",
            "hello",
            json!({
                "deviceId": self.identity.device_id(),
                "name": self.identity.name(),
                "platform": PLATFORM,
                "protocol": PROTOCOL_VERSION,
                "plugins": self.registry.declarations(),
            }),
        )
    }

    pub(crate) fn attach_conn(&self, conn: Arc<Conn>) {
        let old = self.conns.lock().unwrap().insert(conn.peer.id.clone(), conn.clone());
        if let Some(old) = old {
            tracing::info!(peer = %old.peer.id, old_conn = old.peer.conn, new_conn = conn.peer.conn, "replacing older connection (latest wins)");
            old.close(1000, "replaced by a newer connection");
        }
        self.emit(CoreEvent::PeersChanged);
    }

    pub(crate) async fn detach_conn(&self, conn: &Arc<Conn>) {
        {
            let mut conns = self.conns.lock().unwrap();
            if conns.get(&conn.peer.id).is_some_and(|c| Arc::ptr_eq(c, conn)) {
                conns.remove(&conn.peer.id);
            }
        }
        let active = std::mem::take(&mut conn.state.lock().unwrap().active);
        for id in active {
            if let Some(p) = self.registry.enabled(&id) {
                p.on_peer_disconnected(&conn.peer).await;
            }
        }
        self.emit(CoreEvent::PeersChanged);
    }

    /// Recompute the active set for one connection and fire lifecycle hooks.
    async fn recompute(&self, conn: &Arc<Conn>) {
        let ours = self.registry.declarations();
        let (added, removed) = {
            let mut st = conn.state.lock().unwrap();
            if !st.hello_received {
                return;
            }
            let next: HashSet<String> = intersect(&ours, &st.remote_plugins).into_iter().collect();
            let added: Vec<_> = next.difference(&st.active).cloned().collect();
            let removed: Vec<_> = st.active.difference(&next).cloned().collect();
            st.active = next;
            (added, removed)
        };
        for id in removed {
            if let Some(p) = self.registry.enabled(&id) {
                p.on_peer_disconnected(&conn.peer).await;
            }
        }
        for id in added {
            if let Some(p) = self.registry.enabled(&id) {
                p.on_peer_connected(&conn.peer).await;
            }
        }
    }

    /// Our plugin set changed: re-send hello to everyone and recompute.
    async fn renegotiate_all(&self) {
        let conns: Vec<_> = self.conns.lock().unwrap().values().cloned().collect();
        for c in conns {
            let _ = c.send_envelope(self.hello_envelope()).await;
            self.recompute(&c).await;
        }
    }

    async fn handle_core(self: &Arc<Self>, conn: &Arc<Conn>, env: Envelope) {
        match env.ty.as_str() {
            "hello" => {
                let plugins: Vec<PluginDecl> =
                    serde_json::from_value(env.body.get("plugins").cloned().unwrap_or(Value::Null)).unwrap_or_default();
                let protocol = env.body.get("protocol").and_then(Value::as_u64).unwrap_or(0);
                if protocol != PROTOCOL_VERSION as u64 {
                    tracing::warn!(peer = %conn.peer.id, protocol, "unsupported protocol version");
                    conn.close(server::CLOSE_BAD_REQUEST, "unsupported protocol");
                    return;
                }
                if env.body.get("deviceId").and_then(Value::as_str) != Some(conn.peer.id.as_str()) {
                    tracing::warn!(peer = %conn.peer.id, "hello deviceId doesn't match the paired id");
                    conn.close(server::CLOSE_DECRYPT_FAILED, "device id mismatch");
                    return;
                }
                tracing::info!(peer = %conn.peer.id, ?plugins, "hello");
                {
                    let mut st = conn.state.lock().unwrap();
                    st.hello_received = true;
                    st.remote_plugins = plugins;
                }
                if let Some(platform) = env.body.get("platform").and_then(Value::as_str) {
                    let _ = self.identity.update(|c| {
                        if let Some(p) = c.peers.iter_mut().find(|p| p.id == conn.peer.id) {
                            p.platform = platform.to_owned();
                        }
                    });
                }
                self.recompute(conn).await;
                self.emit(CoreEvent::PeersChanged);
            }
            "unpair" => {
                tracing::info!(peer = %conn.peer.id, "peer unpaired us");
                let _ = self.identity.remove_peer(&conn.peer.id);
                conn.close(1000, "unpaired");
                self.ui.notify(Notice {
                    title: "Device unpaired".into(),
                    body: format!("{} removed this Mac. Pair again to reconnect.", conn.peer.name),
                    reveal: None,
                    ..Default::default()
                });
            }
            "error" => tracing::warn!(peer = %conn.peer.id, body = %env.body, "core.error from peer"),
            "ping" => {}
            other => tracing::debug!(peer = %conn.peer.id, "ignoring core.{other}"),
        }
    }
}

/// Send panics to the log: a GUI app's stderr goes nowhere, and a panicking
/// task would otherwise just look like a silent disconnect.
pub fn log_panics() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "<non-string panic>".into());
        let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let thread = std::thread::current().name().unwrap_or("?").to_owned();
        tracing::error!(%at, %thread, "PANIC: {msg}\n{}", std::backtrace::Backtrace::force_capture());
        default(info);
    }));
}

/// Per-session dispatcher: `core.*` here, everything else to plugins.
pub(crate) async fn dispatch(inner: Arc<Inner>, conn: Arc<Conn>, mut rx: mpsc::Receiver<Plain>) {
    while let Some(p) = rx.recv().await {
        match p {
            Plain::Envelope(env) if env.ns == "core" => inner.handle_core(&conn, env).await,
            Plain::Envelope(env) => {
                if !conn.is_active(&env.ns) {
                    tracing::debug!(peer = %conn.peer.id, ns = %env.ns, "dropping message for inactive plugin");
                    continue;
                }
                if let Some(plugin) = inner.registry.enabled(&env.ns) {
                    plugin.on_message(&conn.peer, &env.ty, env.body).await;
                }
            }
            Plain::Chunk { stream, seq, data } => {
                for id in conn.active() {
                    if let Some(plugin) = inner.registry.enabled(&id) {
                        plugin.on_chunk(&conn.peer, stream, seq, data.clone()).await;
                    }
                }
            }
        }
    }
}

/// Re-advertise after sleep/wake or when the set of local IPs changes.
/// Wake is detected as wall-clock time jumping ahead of monotonic time
/// (macOS's monotonic clock stops during sleep).
async fn network_monitor(inner: Weak<Inner>) {
    // 30 s: the only periodic work besides pings. mdns-sd tracks IP changes
    // itself; this is mostly for wake (no ticks happen while asleep).
    let mut tick = tokio::time::interval(Duration::from_secs(30));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_wall = SystemTime::now();
    let mut last_mono = Instant::now();
    let mut last_ips = discovery::local_ipv4s();
    loop {
        tick.tick().await;
        let Some(inner) = inner.upgrade() else { return };
        let wall = SystemTime::now().duration_since(last_wall).unwrap_or_default();
        let mono = last_mono.elapsed();
        let ips = discovery::local_ipv4s();
        let woke = wall > mono + Duration::from_secs(10);
        if woke || ips != last_ips {
            tracing::info!(woke, "network changed; re-advertising");
            if let Some(d) = inner.discovery.lock().unwrap().clone() {
                if let Err(e) = d.reregister() {
                    tracing::warn!("re-advertise failed: {e:#}");
                }
            }
        }
        last_wall = SystemTime::now();
        last_mono = Instant::now();
        last_ips = ips;
    }
}

// ---------------------------------------------------------------------------

struct Host(Weak<Inner>);

impl Host {
    fn inner(&self) -> Result<Arc<Inner>> {
        self.0.upgrade().ok_or_else(|| anyhow!("core shut down"))
    }
    fn conn_for(&self, peer: &PeerRef) -> Result<Arc<Conn>> {
        let inner = self.inner()?;
        let conns = inner.conns.lock().unwrap();
        match conns.get(&peer.id) {
            Some(c) if c.peer.conn == peer.conn => Ok(c.clone()),
            _ => Err(anyhow!("peer {} is not connected", peer.id)),
        }
    }
}

#[async_trait]
impl PluginHost for Host {
    fn peers(&self, plugin_id: &str) -> Vec<PeerRef> {
        let Ok(inner) = self.inner() else { return vec![] };
        let conns = inner.conns.lock().unwrap();
        let mut v: Vec<_> = conns.values().filter(|c| c.is_active(plugin_id)).map(|c| c.peer.clone()).collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    async fn send(&self, peer: &PeerRef, ns: &str, ty: &str, body: Value) -> Result<()> {
        let conn = self.conn_for(peer)?;
        if !conn.is_active(ns) {
            bail!("plugin {ns} is not active for {}", peer.name);
        }
        conn.send_envelope(Envelope::new(ns, ty, body)).await
    }

    async fn send_chunk(&self, peer: &PeerRef, stream: Uuid, seq: u32, data: Bytes) -> Result<()> {
        self.conn_for(peer)?.send(Plain::Chunk { stream, seq, data }).await
    }

    fn notify(&self, notice: Notice) {
        if let Ok(inner) = self.inner() {
            inner.ui.notify(notice);
        }
    }

    async fn confirm(&self, title: &str, message: &str) -> bool {
        match self.inner() {
            Ok(inner) => inner.ui.confirm(title, message).await,
            Err(_) => false,
        }
    }

    fn emit(&self, plugin_id: &str, topic: &str, payload: Value) {
        if let Ok(inner) = self.inner() {
            inner.emit(CoreEvent::Plugin { plugin: plugin_id.into(), topic: topic.into(), payload });
        }
    }

    fn config(&self) -> Config {
        self.inner().map(|i| i.identity.snapshot()).unwrap_or_default()
    }

    fn seal_for(&self, peer_id: &str, plain: &Plain) -> Result<Vec<u8>> {
        let key = self.inner()?.identity.peer_key(peer_id).ok_or_else(|| anyhow!("{peer_id} is not paired"))?;
        Ok(crypto::Cipher::new(&key).seal_plain(plain))
    }

    fn server_port(&self) -> u16 {
        self.inner().map(|i| i.port.load(Ordering::SeqCst)).unwrap_or(0)
    }

    fn data_dir(&self) -> std::path::PathBuf {
        self.inner().map(|i| i.identity.dir().to_path_buf()).unwrap_or_else(|_| identity::data_dir())
    }

    async fn call_plugin(&self, plugin_id: &str, cmd: &str, args: Value) -> Result<Value> {
        let p = self.inner()?.registry.enabled(plugin_id).ok_or_else(|| anyhow!("plugin {plugin_id:?} is not enabled"))?;
        p.command(cmd, args).await
    }
}
