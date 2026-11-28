//! `fastlane` v1: for big transfers the Mac joins the phone's Local-Only
//! Hotspot, so bytes take one direct (usually 5 GHz) hop instead of two
//! through the home router. Contract: PROTOCOL-NOTES.md § fastlane.
//!
//! On by default, shown in the UI as a Files option ("Fast transfer for big
//! files"). While a session runs, this Mac's Wi-Fi is on the phone's
//! hotspot, so its internet pauses. The phone's hotspot is the source of
//! truth: when it goes away, macOS auto-joins the user's usual network.
//! macOS 26 hides the current SSID without Location permission, so the Mac
//! never needs to know it. Every failure path ends in `restore`.
//!
//! Power: nothing runs between sessions. The 1 s network poll exists only
//! while a session is active.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, watch};
use uuid::Uuid;

use crate::core::frame::{Envelope, Plain};
use crate::core::power;
use crate::plugin::{Notice, PeerRef, Plugin, PluginHost};

pub const ID: &str = "fastlane";
/// Below this the ~5–10 s network switch costs more than it saves. Same
/// threshold as Android (decimal MB).
pub const THRESHOLD: u64 = 100_000_000;
/// Other (internet) traffic above this means the user is downloading
/// something: switching networks would interrupt it, so don't.
pub const INTERNET_BUSY_BYTES_PER_SEC: u64 = 512 * 1024;

#[derive(Clone, Debug)]
pub struct Timing {
    pub beacon_every: Duration,
    /// Give up if the phone hasn't connected over the hotspot by then.
    pub beacon_for: Duration,
    pub lease_wait: Duration,
    /// Mac-wanted sessions: send `end` after our transfers are idle this long.
    pub idle_end: Duration,
    /// Any session: leave after this much idle, even without an `end`.
    pub idle_max: Duration,
    /// After `end`, how long to wait for the hotspot to disappear.
    pub vanish_wait: Duration,
    /// The fast link dropped: how long to wait for the phone to reconnect.
    pub reconnect_grace: Duration,
    /// Mac → phone `request`: how long a big send waits for the fast link.
    pub request_wait: Duration,
    pub tick: Duration,
    /// After restoring, how long to wait for the usual network before
    /// power-cycling Wi-Fi once more.
    pub rejoin_wait: Duration,
    /// How long to measure other traffic before deciding to switch.
    pub busy_sample: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            beacon_every: Duration::from_millis(500),
            beacon_for: Duration::from_secs(30),
            lease_wait: Duration::from_secs(20),
            idle_end: Duration::from_secs(3),
            idle_max: Duration::from_secs(60),
            vanish_wait: Duration::from_secs(10),
            reconnect_grace: Duration::from_secs(10),
            request_wait: Duration::from_secs(45),
            tick: Duration::from_secs(1),
            rejoin_wait: Duration::from_secs(20),
            busy_sample: Duration::from_secs(1),
        }
    }
}

/// The few Wi-Fi operations fastlane needs. All calls block; they run on the
/// blocking pool.
pub trait Wifi: Send + Sync + 'static {
    /// The Wi-Fi interface (e.g. `en0`), if this Mac has one.
    fn interface(&self) -> Option<String>;
    fn powered(&self, dev: &str) -> bool;
    fn join(&self, dev: &str, ssid: &str, passphrase: Option<&str>) -> Result<()>;
    /// DHCP router (on a hotspot, that's the phone).
    fn router(&self, dev: &str) -> Option<Ipv4Addr>;
    fn address(&self, dev: &str) -> Option<Ipv4Addr>;
    /// Channel / width / rate of the current link, for the log.
    fn link_info(&self, dev: &str) -> Option<String>;
    /// Remove a network from the known list so macOS never auto-joins it.
    fn forget(&self, dev: &str, ssid: &str);
    /// Wi-Fi off and on, so macOS auto-joins its usual network.
    fn cycle(&self, dev: &str);
    /// Total bytes received on the interface since boot.
    fn rx_bytes(&self, dev: &str) -> Option<u64>;
}

/// Before the fast link is up: does this event call the session off?
fn calls_off(ev: Option<Ev>, mac_wants: &mut bool) -> Option<String> {
    match ev {
        Some(Ev::End) => Some("phone ended the session before it started".into()),
        Some(Ev::Rejected(r)) => Some(format!("phone called it off: {r}")),
        Some(Ev::Stop) | None => Some("plugin disabled".into()),
        Some(Ev::MacBusy) => {
            *mac_wants = true;
            None
        }
        Some(Ev::Connected(_) | Ev::Disconnected(_)) => None,
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f).await.expect("wifi task panicked")
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Offer {
    session_id: Uuid,
    ssid: String,
    #[serde(default)]
    passphrase: Option<String>,
    #[serde(default)]
    security: Option<String>,
    #[serde(default)]
    band: Option<String>,
    udp_port: u16,
    #[serde(default)]
    bytes: Option<u64>,
    /// "wifi-direct" | "local-only-hotspot" (informational).
    #[serde(default)]
    kind: Option<String>,
}

enum Ev {
    Connected(PeerRef),
    Disconnected(u64),
    End,
    /// The phone sent `reject` for this session (it gave up on it).
    Rejected(String),
    /// A Mac-side big send joined this session.
    MacBusy,
    Stop,
}

struct Active {
    id: Uuid,
    peer_id: String,
    tx: mpsc::UnboundedSender<Ev>,
    up: watch::Receiver<bool>,
}

struct Shared {
    wifi: Arc<dyn Wifi>,
    timing: Timing,
    host: Mutex<Option<Arc<dyn PluginHost>>>,
    /// Peer id → its current connection with fastlane active.
    peers: Mutex<HashMap<String, PeerRef>>,
    session: Mutex<Option<Active>>,
    /// Our `request`s waiting for the phone's offer to come up (or a reject).
    requests: Mutex<HashMap<Uuid, oneshot::Sender<Result<(), String>>>>,
}

pub struct FastlanePlugin(Arc<Shared>);

impl FastlanePlugin {
    pub fn macos() -> Self {
        Self::new(Arc::new(MacWifi), Timing::default())
    }

    pub fn new(wifi: Arc<dyn Wifi>, timing: Timing) -> Self {
        Self(Arc::new(Shared {
            wifi,
            timing,
            host: Mutex::new(None),
            peers: Mutex::new(HashMap::new()),
            session: Mutex::new(None),
            requests: Mutex::new(HashMap::new()),
        }))
    }
}

impl Shared {
    fn host(&self) -> Option<Arc<dyn PluginHost>> {
        self.host.lock().unwrap().clone()
    }

    fn forward(&self, peer_id: &str, ev: Ev) {
        if let Some(a) = self.session.lock().unwrap().as_ref() {
            if a.peer_id == peer_id {
                let _ = a.tx.send(ev);
            }
        }
    }

    fn peer(&self, id: &str) -> Option<PeerRef> {
        self.peers.lock().unwrap().get(id).cloned()
    }

    fn finish_request(&self, id: Uuid, res: Result<(), String>) {
        if let Some(tx) = self.requests.lock().unwrap().remove(&id) {
            let _ = tx.send(res);
        }
    }

    /// Why we can't run a session right now, if anything.
    fn unavailable(&self) -> Option<&'static str> {
        if self.session.lock().unwrap().is_some() {
            return Some("busy");
        }
        match self.wifi.interface() {
            Some(dev) if self.wifi.powered(&dev) => None,
            _ => Some("wifi-off"),
        }
    }

    /// Is something else (an internet download) using the network right now?
    /// One short sample, only when a switch is about to happen.
    async fn internet_busy(&self, dev: &str) -> bool {
        let sample = |w: Arc<dyn Wifi>, d: String| async move { blocking(move || w.rx_bytes(&d)).await };
        let (Some(a), ours_a) = (sample(self.wifi.clone(), dev.to_owned()).await, power::rx_total()) else { return false };
        tokio::time::sleep(self.timing.busy_sample).await;
        let (Some(b), ours_b) = (sample(self.wifi.clone(), dev.to_owned()).await, power::rx_total()) else { return false };
        let other = b.saturating_sub(a).saturating_sub(ours_b.saturating_sub(ours_a));
        let per_sec = (other as f64 / self.timing.busy_sample.as_secs_f64()) as u64;
        let busy = per_sec > INTERNET_BUSY_BYTES_PER_SEC;
        tracing::info!(other_kb_per_s = per_sec / 1024, busy, "fastlane: checked other traffic before switching");
        busy
    }

    fn tell_skipped(&self, host: &Arc<dyn PluginHost>) {
        host.notify(Notice {
            title: "Sending over Wi-Fi".into(),
            body: "This Mac is downloading from the internet, so Fast transfer was skipped to avoid interrupting it.".into(),
            open_transfers: true,
            ..Default::default()
        });
    }

    async fn on_offer(self: &Arc<Self>, peer: PeerRef, body: Value) {
        let Some(host) = self.host() else { return };
        let offer: Offer = match serde_json::from_value(body.clone()) {
            Ok(o) => o,
            Err(e) => {
                tracing::info!(peer = %peer.name, "fastlane: bad offer: {e}");
                let sid = body.get("sessionId").cloned().unwrap_or(Value::Null);
                let _ = host.send(&peer, ID, "reject", json!({ "sessionId": sid, "reason": format!("bad offer: {e}") })).await;
                return;
            }
        };
        if let Some(reason) = self.unavailable() {
            tracing::info!(peer = %peer.name, session = %offer.session_id, reason, "fastlane: rejecting offer");
            let _ = host.send(&peer, ID, "reject", json!({ "sessionId": offer.session_id, "reason": reason })).await;
            self.finish_request(offer.session_id, Err(reason.into()));
            return;
        }
        let dev = self.wifi.interface().expect("checked by unavailable");
        // Requests we sent were already checked in `prepare`.
        let ours = self.requests.lock().unwrap().contains_key(&offer.session_id);
        if !ours && self.internet_busy(&dev).await {
            let _ = host.send(&peer, ID, "reject", json!({ "sessionId": offer.session_id, "reason": "internet-busy" })).await;
            self.tell_skipped(&host);
            return;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let (up_tx, up_rx) = watch::channel(false);
        let mac_wants = self.requests.lock().unwrap().contains_key(&offer.session_id);
        let claimed = {
            let mut s = self.session.lock().unwrap();
            let free = s.is_none();
            if free {
                *s = Some(Active { id: offer.session_id, peer_id: peer.id.clone(), tx, up: up_rx });
            }
            free
        };
        if !claimed {
            let _ = host.send(&peer, ID, "reject", json!({ "sessionId": offer.session_id, "reason": "busy" })).await;
            return;
        }
        // Accept before switching: once we leave the home network, this
        // link is gone.
        let _ = host.send(&peer, ID, "accept", json!({ "sessionId": offer.session_id })).await;
        tracing::info!(
            peer = %peer.name, session = %offer.session_id, ssid = %offer.ssid,
            kind = offer.kind.as_deref().unwrap_or("?"),
            security = offer.security.as_deref().unwrap_or("?"), band = offer.band.as_deref().unwrap_or("?"),
            bytes = offer.bytes.unwrap_or(0), mac_wants, "fastlane: accepted, joining the phone's hotspot"
        );
        let me = self.clone();
        tokio::spawn(async move {
            let started = Instant::now();
            let (why, was_up) = me.run(&host, &dev, &peer, &offer, rx, up_tx, mac_wants).await;
            me.finish_request(offer.session_id, Err(why.clone()));
            *me.session.lock().unwrap() = None;
            tracing::info!(session = %offer.session_id, secs = started.elapsed().as_secs(), "fastlane: session over: {why}");
            if was_up {
                host.notify(Notice {
                    title: "Fast transfer finished".into(),
                    body: "Reconnecting to your usual Wi-Fi.".into(),
                    reveal: None,
                    ..Default::default()
                });
            }
        });
    }

    /// One session, start to restore. Returns why it ended and whether the
    /// fast link ever came up.
    #[allow(clippy::too_many_arguments)]
    async fn run(
        self: &Arc<Self>,
        host: &Arc<dyn PluginHost>,
        dev: &str,
        peer: &PeerRef,
        offer: &Offer,
        mut rx: mpsc::UnboundedReceiver<Ev>,
        up_tx: watch::Sender<bool>,
        mut mac_wants: bool,
    ) -> (String, bool) {
        let t = self.timing.clone();
        let wifi = self.wifi.clone();
        let w = wifi.clone();
        let d = dev.to_owned();
        let old_router = blocking(move || w.router(&d)).await;

        // Join. The phone may still be bringing the hotspot up, so a
        // "not found" gets a couple of retries. A `reject`/`end` from the
        // phone stops everything here at once.
        let mut joined = Err(anyhow!("not tried"));
        let mut called_off: Option<String> = None;
        for attempt in 0..3 {
            let (w, d, ssid, pass) = (wifi.clone(), dev.to_owned(), offer.ssid.clone(), offer.passphrase.clone());
            let join = blocking(move || w.join(&d, &ssid, pass.as_deref().filter(|p| !p.is_empty())));
            tokio::pin!(join);
            loop {
                tokio::select! {
                    r = &mut join => { joined = r; break; }
                    ev = rx.recv(), if called_off.is_none() => called_off = calls_off(ev, &mut mac_wants),
                }
            }
            // Even when called off, the networksetup call above was allowed
            // to finish, so restore can't race a late join.
            if called_off.is_some() || joined.is_ok() {
                break;
            }
            if let Err(e) = &joined {
                tracing::info!(attempt, "fastlane: join failed: {e:#}");
            }
            if attempt < 2 {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                    ev = rx.recv() => called_off = calls_off(ev, &mut mac_wants),
                }
                if called_off.is_some() {
                    break;
                }
            }
        }
        if let Some(why) = called_off {
            let hotspot = self.current_hotspot(dev, old_router).await;
            self.restore(dev, &offer.ssid, hotspot).await;
            return (why, false);
        }
        if let Err(e) = joined {
            let reason = format!("join failed: {e:#}");
            if let Some(p) = self.peer(&peer.id) {
                let _ = host.send(&p, ID, "reject", json!({ "sessionId": offer.session_id, "reason": reason })).await;
            }
            self.restore(dev, &offer.ssid, None).await;
            return (reason, false);
        }

        // Wait for a DHCP lease on the hotspot.
        let lease_deadline = Instant::now() + t.lease_wait;
        let since = Instant::now();
        let lease = loop {
            let (w, d) = (wifi.clone(), dev.to_owned());
            let (r, a) = blocking(move || (w.router(&d), w.address(&d))).await;
            if let (Some(r), Some(a)) = (r, a) {
                // The old router can linger for a moment after the switch.
                if Some(r) != old_router || since.elapsed() > Duration::from_secs(5) {
                    break Some((r, a));
                }
            }
            if Instant::now() > lease_deadline {
                break None;
            }
            tokio::select! {
                _ = tokio::time::sleep(t.tick / 4) => {}
                ev = rx.recv() => if let Some(why) = calls_off(ev, &mut mac_wants) {
                    let hotspot = self.current_hotspot(dev, old_router).await;
                    self.restore(dev, &offer.ssid, hotspot).await;
                    return (why, false);
                },
            }
        };
        let Some((gateway, local)) = lease else {
            if let Some(p) = self.peer(&peer.id) {
                let _ = host.send(&p, ID, "reject", json!({ "sessionId": offer.session_id, "reason": "no lease" })).await;
            }
            self.restore(dev, &offer.ssid, None).await;
            return ("no lease".into(), false);
        };
        tracing::info!(%gateway, %local, "fastlane: on the hotspot");
        {
            let (w, d) = (wifi.clone(), dev.to_owned());
            tokio::spawn(async move {
                match blocking(move || w.link_info(&d)).await {
                    Some(info) => tracing::info!("fastlane: link {info}"),
                    None => tracing::info!("fastlane: link details unavailable"),
                }
            });
        }

        // Beacon `here` to the phone until it connects over the hotspot.
        let sock = match tokio::net::UdpSocket::bind((local, 0)).await {
            Ok(s) => s,
            Err(e) => {
                self.restore(dev, &offer.ssid, Some(gateway)).await;
                return (format!("udp bind failed: {e}"), false);
            }
        };
        let dest = SocketAddr::from((gateway, offer.udp_port));
        let me_id = host.config().device_id;
        let deadline = Instant::now() + t.beacon_for;
        let mut beacon = tokio::time::interval(t.beacon_every);
        let mut sent = 0u32;
        let fast = loop {
            tokio::select! {
                _ = beacon.tick() => {
                    if Instant::now() > deadline {
                        break None;
                    }
                    let env = Envelope::new(ID, "here", json!({
                        "sessionId": offer.session_id, "deviceId": me_id, "port": host.server_port(),
                    }));
                    match host.seal_for(&peer.id, &Plain::Envelope(env)) {
                        Ok(frame) => {
                            if let Err(e) = sock.send_to(&frame, dest).await {
                                tracing::debug!("fastlane: beacon send failed: {e}");
                            }
                            sent += 1;
                        }
                        Err(e) => {
                            self.restore(dev, &offer.ssid, Some(gateway)).await;
                            return (format!("cannot seal beacon: {e:#}"), false);
                        }
                    }
                }
                ev = rx.recv() => match ev {
                    Some(Ev::Connected(p)) if p.conn != peer.conn => break Some(p),
                    other => if let Some(why) = calls_off(other, &mut mac_wants) {
                        self.restore(dev, &offer.ssid, Some(gateway)).await;
                        return (why, false);
                    },
                }
            }
        };
        drop(sock);
        let Some(mut fast) = fast else {
            self.restore(dev, &offer.ssid, Some(gateway)).await;
            return (format!("phone did not connect over the hotspot ({sent} beacons to {dest})"), false);
        };

        tracing::info!(peer = %fast.name, conn = fast.conn, beacons = sent, "fastlane: fast link up");
        let _ = up_tx.send(true);
        self.finish_request(offer.session_id, Ok(()));
        host.notify(Notice {
            title: "Fast transfer on".into(),
            body: format!("Connected directly to {}. This Mac’s internet is paused until the transfer finishes.", peer.name),
            open_transfers: true,
            ..Default::default()
        });

        // Watch the session until it's over.
        let mut idle_since = Instant::now();
        let mut ending_since: Option<Instant> = None;
        let mut gone_since: Option<Instant> = None;
        let mut tick = tokio::time::interval(t.tick);
        let why = loop {
            tokio::select! {
                ev = rx.recv() => match ev {
                    Some(Ev::Connected(p)) => {
                        fast = p;
                        gone_since = None;
                    }
                    Some(Ev::Disconnected(c)) if c == fast.conn => gone_since = Some(Instant::now()),
                    Some(Ev::Disconnected(_)) => {}
                    Some(Ev::End | Ev::Rejected(_)) => {
                        tracing::info!("fastlane: phone sent end");
                        ending_since.get_or_insert_with(Instant::now);
                    }
                    Some(Ev::MacBusy) => {
                        mac_wants = true;
                        idle_since = Instant::now();
                    }
                    Some(Ev::Stop) | None => {
                        if gone_since.is_none() {
                            let _ = host.send(&fast, ID, "end", json!({ "sessionId": offer.session_id })).await;
                        }
                        break "plugin disabled".to_owned();
                    }
                },
                _ = tick.tick() => {
                    let busy = power::busy();
                    if busy {
                        idle_since = Instant::now();
                        // Never pull the network from under a transfer;
                        // the phone ends it by stopping the hotspot.
                        if let Some(e) = ending_since.as_mut() {
                            *e = Instant::now();
                        }
                    }
                    let (w, d) = (wifi.clone(), dev.to_owned());
                    if blocking(move || w.router(&d)).await != Some(gateway) {
                        break "hotspot gone".into();
                    }
                    if gone_since.is_some_and(|g| g.elapsed() > t.reconnect_grace) {
                        break "phone left the fast link".into();
                    }
                    match ending_since {
                        Some(e) if e.elapsed() > t.vanish_wait => break "hotspot still up after end".into(),
                        Some(_) => {}
                        None if mac_wants && !busy && gone_since.is_none() && idle_since.elapsed() >= t.idle_end => {
                            tracing::info!("fastlane: our transfers are done, sending end");
                            let _ = host.send(&fast, ID, "end", json!({ "sessionId": offer.session_id })).await;
                            ending_since = Some(Instant::now());
                        }
                        None if idle_since.elapsed() >= t.idle_max => {
                            if gone_since.is_none() {
                                let _ = host.send(&fast, ID, "end", json!({ "sessionId": offer.session_id })).await;
                            }
                            break format!("idle for {}s", t.idle_max.as_secs());
                        }
                        None => {}
                    }
                }
            }
        };
        self.restore(dev, &offer.ssid, Some(gateway)).await;
        (why, true)
    }

    /// The router we're on now, if it isn't the usual one (i.e. the hotspot).
    async fn current_hotspot(&self, dev: &str, usual: Option<Ipv4Addr>) -> Option<Ipv4Addr> {
        let (w, d) = (self.wifi.clone(), dev.to_owned());
        let r = blocking(move || w.router(&d)).await;
        r.filter(|r| Some(*r) != usual)
    }

    /// Leave the hotspot for good and make sure the usual network comes back.
    async fn restore(&self, dev: &str, ssid: &str, hotspot: Option<Ipv4Addr>) {
        let (w, d, s) = (self.wifi.clone(), dev.to_owned(), ssid.to_owned());
        let still_there = blocking(move || {
            w.forget(&d, &s);
            let r = w.router(&d);
            r.is_none() || (hotspot.is_some() && r == hotspot)
        })
        .await;
        if still_there {
            tracing::info!("fastlane: cycling Wi-Fi to rejoin the usual network");
            let (w, d) = (self.wifi.clone(), dev.to_owned());
            blocking(move || w.cycle(&d)).await;
        }
        // Don't leave the Mac offline: check the usual network came back.
        let deadline = Instant::now() + self.timing.rejoin_wait;
        loop {
            let (w, d) = (self.wifi.clone(), dev.to_owned());
            let r = blocking(move || w.router(&d)).await;
            if r.is_some() && r != hotspot {
                tracing::info!(router = ?r, "fastlane: back on the usual network");
                return;
            }
            if Instant::now() > deadline {
                tracing::warn!("fastlane: still no usual network after {}s, cycling Wi-Fi once more", self.timing.rejoin_wait.as_secs());
                let (w, d) = (self.wifi.clone(), dev.to_owned());
                blocking(move || w.cycle(&d)).await;
                return;
            }
            tokio::time::sleep(self.timing.tick).await;
        }
    }

    /// Mac-side big send: get a fast link to `peer_id` if we can.
    /// Ok(true) = the fast link is up.
    async fn prepare(self: &Arc<Self>, peer_id: &str, bytes: u64) -> Result<(bool, String)> {
        if bytes < THRESHOLD {
            return Ok((false, "small file".into()));
        }
        let host = self.host().ok_or_else(|| anyhow!("fastlane is disabled"))?;
        // Already in (or entering) a session with this phone: ride along.
        let joining = {
            let s = self.session.lock().unwrap();
            match s.as_ref() {
                Some(a) if a.peer_id == peer_id => {
                    let _ = a.tx.send(Ev::MacBusy);
                    Some(a.up.clone())
                }
                Some(_) => return Ok((false, "busy with another device".into())),
                None => None,
            }
        };
        if let Some(mut up) = joining {
            let ok = tokio::time::timeout(self.timing.request_wait, up.wait_for(|u| *u)).await.is_ok_and(|r| r.is_ok());
            return Ok((ok, if ok { "joined the running session" } else { "session did not come up" }.into()));
        }
        let Some(peer) = self.peer(peer_id) else {
            return Ok((false, "device has fast transfer off".into()));
        };
        if let Some(reason) = self.unavailable() {
            return Ok((false, reason.into()));
        }
        if let Some(dev) = self.wifi.interface() {
            if self.internet_busy(&dev).await {
                self.tell_skipped(&host);
                return Ok((false, "internet-busy".into()));
            }
        }
        let id = Uuid::new_v4();
        let (tx, rx) = oneshot::channel();
        self.requests.lock().unwrap().insert(id, tx);
        tracing::info!(peer = %peer.name, session = %id, bytes, "fastlane: requesting a fast link");
        if let Err(e) = host.send(&peer, ID, "request", json!({ "sessionId": id, "bytes": bytes })).await {
            self.requests.lock().unwrap().remove(&id);
            return Ok((false, format!("{e:#}")));
        }
        match tokio::time::timeout(self.timing.request_wait, rx).await {
            Ok(Ok(Ok(()))) => Ok((true, "fast link up".into())),
            Ok(Ok(Err(reason))) => Ok((false, reason)),
            Ok(Err(_)) => Ok((false, "cancelled".into())),
            Err(_) => {
                self.requests.lock().unwrap().remove(&id);
                Ok((false, "timed out".into()))
            }
        }
    }
}

#[async_trait]
impl Plugin for FastlanePlugin {
    fn id(&self) -> &str {
        ID
    }
    fn version(&self) -> u32 {
        1
    }
    fn title(&self) -> &str {
        "Fast transfer"
    }
    fn description(&self) -> &str {
        "For files over 100 MB, connects straight to your phone’s hotspot instead of going through your router. This Mac’s internet pauses until the transfer finishes."
    }
    async fn on_attach(&self, host: Arc<dyn PluginHost>) {
        *self.0.host.lock().unwrap() = Some(host);
    }

    async fn on_peer_connected(&self, peer: &PeerRef) {
        self.0.peers.lock().unwrap().insert(peer.id.clone(), peer.clone());
        self.0.forward(&peer.id, Ev::Connected(peer.clone()));
    }

    async fn on_peer_disconnected(&self, peer: &PeerRef) {
        {
            let mut peers = self.0.peers.lock().unwrap();
            if peers.get(&peer.id).is_some_and(|p| p.conn == peer.conn) {
                peers.remove(&peer.id);
            }
        }
        self.0.forward(&peer.id, Ev::Disconnected(peer.conn));
    }

    async fn on_message(&self, peer: &PeerRef, ty: &str, body: Value) {
        let sid = body.get("sessionId").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
        match ty {
            "offer" => {
                let me = self.0.clone();
                let peer = peer.clone();
                // Off the dispatcher: joining takes seconds.
                tokio::spawn(async move { me.on_offer(peer, body).await });
            }
            "reject" => {
                let reason = body.get("reason").and_then(Value::as_str).unwrap_or("rejected").to_owned();
                tracing::info!(peer = %peer.name, session = ?sid, %reason, "fastlane: phone rejected");
                if let Some(id) = sid {
                    let current = self.0.session.lock().unwrap().as_ref().map(|a| a.id);
                    if current == Some(id) {
                        self.0.forward(&peer.id, Ev::Rejected(reason.clone()));
                    }
                    self.0.finish_request(id, Err(reason));
                }
            }
            "end" => {
                let current = self.0.session.lock().unwrap().as_ref().map(|a| a.id);
                if sid.is_some() && sid == current {
                    self.0.forward(&peer.id, Ev::End);
                }
            }
            other => tracing::debug!("fastlane: ignoring {other}"),
        }
    }

    async fn on_detach(&self) {
        *self.0.host.lock().unwrap() = None;
        self.0.peers.lock().unwrap().clear();
        if let Some(a) = self.0.session.lock().unwrap().as_ref() {
            let _ = a.tx.send(Ev::Stop);
        }
        for (_, tx) in self.0.requests.lock().unwrap().drain() {
            let _ = tx.send(Err("fastlane disabled".into()));
        }
    }

    async fn command(&self, cmd: &str, args: Value) -> Result<Value> {
        match cmd {
            "prepare" => {
                let peer = args.get("peer").and_then(Value::as_str).ok_or_else(|| anyhow!("peer is required"))?;
                let bytes = args.get("bytes").and_then(Value::as_u64).unwrap_or(0);
                let (fast, reason) = self.0.prepare(peer, bytes).await?;
                Ok(json!({ "fast": fast, "reason": reason }))
            }
            "status" => {
                let s = self.0.session.lock().unwrap();
                Ok(match s.as_ref() {
                    Some(a) => json!({ "active": true, "sessionId": a.id, "peer": a.peer_id, "up": *a.up.borrow() }),
                    None => json!({ "active": false }),
                })
            }
            _ => bail!("fastlane has no command {cmd:?}"),
        }
    }
}

/// The real thing: `networksetup` and `ipconfig`, which need no Location
/// permission (unlike CoreWLAN SSID access on macOS 14+).
pub struct MacWifi;

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&out.stderr));
    out.status.success().then_some(s)
}

const NETWORKSETUP: &str = "/usr/sbin/networksetup";
const IPCONFIG: &str = "/usr/sbin/ipconfig";

impl Wifi for MacWifi {
    fn interface(&self) -> Option<String> {
        let out = run(NETWORKSETUP, &["-listallhardwareports"])?;
        let mut lines = out.lines();
        while let Some(l) = lines.next() {
            if l.trim() == "Hardware Port: Wi-Fi" || l.trim() == "Hardware Port: AirPort" {
                return lines.next()?.trim().strip_prefix("Device:").map(|d| d.trim().to_owned());
            }
        }
        None
    }

    fn powered(&self, dev: &str) -> bool {
        run(NETWORKSETUP, &["-getairportpower", dev]).is_some_and(|s| s.trim_end().ends_with("On"))
    }

    fn join(&self, dev: &str, ssid: &str, passphrase: Option<&str>) -> Result<()> {
        let mut args = vec!["-setairportnetwork", dev, ssid];
        if let Some(p) = passphrase {
            args.push(p);
        }
        let out = Command::new(NETWORKSETUP).args(&args).output()?;
        // networksetup often exits 0 on failure and explains on stdout.
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        let text = text.trim();
        if !out.status.success() || text.contains("Failed") || text.contains("Could not") || text.contains("Error") {
            bail!("{}", if text.is_empty() { "networksetup failed" } else { text });
        }
        Ok(())
    }

    fn router(&self, dev: &str) -> Option<Ipv4Addr> {
        run(IPCONFIG, &["getoption", dev, "router"])?.trim().parse().ok()
    }

    fn address(&self, dev: &str) -> Option<Ipv4Addr> {
        run(IPCONFIG, &["getifaddr", dev])?.trim().parse().ok()
    }

    fn link_info(&self, _dev: &str) -> Option<String> {
        let out = run("/usr/sbin/system_profiler", &["SPAirPortDataType"])?;
        let cur = out.split("Current Network Information:").nth(1)?;
        let cur = cur.split("Other Local Wi-Fi Networks:").next().unwrap_or(cur);
        let want = ["PHY Mode:", "Channel:", "Transmit Rate:", "MCS Index:", "Security:"];
        let parts: Vec<String> = cur
            .lines()
            .map(str::trim)
            .filter(|l| want.iter().any(|w| l.starts_with(w)))
            .map(str::to_owned)
            .collect();
        (!parts.is_empty()).then(|| parts.join(", "))
    }

    fn forget(&self, dev: &str, ssid: &str) {
        if let Some(out) = run(NETWORKSETUP, &["-removepreferredwirelessnetwork", dev, ssid]) {
            tracing::debug!("fastlane: forget: {}", out.trim());
        }
    }

    fn rx_bytes(&self, dev: &str) -> Option<u64> {
        // `netstat -ib -I en0`: the <Link#n> row's 7th column is Ibytes.
        let out = run("/usr/sbin/netstat", &["-ib", "-I", dev])?;
        out.lines()
            .find(|l| l.split_whitespace().nth(2).is_some_and(|c| c.starts_with("<Link")))
            .and_then(|l| l.split_whitespace().nth(6)?.parse().ok())
    }

    fn cycle(&self, dev: &str) {
        let _ = run(NETWORKSETUP, &["-setairportpower", dev, "off"]);
        std::thread::sleep(Duration::from_millis(500));
        let _ = run(NETWORKSETUP, &["-setairportpower", dev, "on"]);
    }
}

/// Test double: a "hotspot" that is just loopback.
pub mod fake {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Default)]
    pub struct FakeWifi {
        pub on_hotspot: AtomicBool,
        /// Joins take 300 ms and fail with "not found" (hotspot already gone).
        pub hotspot_missing: AtomicBool,
        /// Bytes "downloaded from the internet": bump it to look busy.
        pub internet_rx: std::sync::atomic::AtomicU64,
        pub log: Mutex<Vec<String>>,
    }

    impl FakeWifi {
        pub fn events(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
        /// The phone stops its hotspot.
        pub fn hotspot_off(&self) {
            self.on_hotspot.store(false, Ordering::SeqCst);
        }
    }

    impl Wifi for FakeWifi {
        fn interface(&self) -> Option<String> {
            Some("en0".into())
        }
        fn powered(&self, _: &str) -> bool {
            true
        }
        fn join(&self, _: &str, ssid: &str, pass: Option<&str>) -> Result<()> {
            self.log.lock().unwrap().push(format!("join {ssid} {}", pass.unwrap_or("-")));
            if self.hotspot_missing.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(300));
                bail!("Could not find network {ssid}.");
            }
            self.on_hotspot.store(true, Ordering::SeqCst);
            Ok(())
        }
        fn router(&self, _: &str) -> Option<Ipv4Addr> {
            Some(if self.on_hotspot.load(Ordering::SeqCst) { Ipv4Addr::LOCALHOST } else { Ipv4Addr::new(192, 0, 2, 1) })
        }
        fn address(&self, _: &str) -> Option<Ipv4Addr> {
            Some(Ipv4Addr::LOCALHOST)
        }
        fn link_info(&self, _: &str) -> Option<String> {
            Some("fake".into())
        }
        fn forget(&self, _: &str, ssid: &str) {
            self.log.lock().unwrap().push(format!("forget {ssid}"));
        }
        fn rx_bytes(&self, _: &str) -> Option<u64> {
            Some(self.internet_rx.load(Ordering::SeqCst))
        }
        fn cycle(&self, _: &str) {
            self.log.lock().unwrap().push("cycle".into());
            self.on_hotspot.store(false, Ordering::SeqCst);
        }
    }
}
