//! WebSocket listener: `/v1?device=<id>` (session) or `/v1?pair=1` (pairing).
//!
//! Each session has two tasks:
//! - the **I/O task** owns the socket: decrypts, replay-checks, encrypts,
//!   pings. It never calls plugin code.
//! - the **dispatcher** handles `core.*` and routes the rest to plugins.
//!
//! The split matters: a plugin that awaits `send` (backpressure) must not
//! block the loop that drains the send queue.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use super::crypto::{self, Cipher, KeyBytes};
use super::frame::{now_ms, Envelope, Plain};
use super::identity::PeerRecord;
use super::peer::{Conn, Outgoing, ReplayGuard, MAX_CLOCK_SKEW_MS};
use super::{CoreEvent, Inner};
use crate::plugin::PeerRef;

pub const CLOSE_UNKNOWN_DEVICE: u16 = 4401;
pub const CLOSE_DECRYPT_FAILED: u16 = 4403;
pub const CLOSE_BAD_REQUEST: u16 = 4400;

/// Agreed with Android for battery life: each ping wakes the phone's radio.
/// Dead links are still found in ≤3 min, and both sides react to network
/// changes immediately.
const PING_EVERY: Duration = Duration::from_secs(60);
const MAX_MISSED_PONGS: u32 = 2;
/// Frames in flight per connection (~2 MB of 64 KB chunks): deep enough to
/// keep a fast Wi-Fi link busy, small enough to bound memory.
const OUT_QUEUE: usize = 32;
const WRITE_BATCH: usize = 16;
const IN_QUEUE: usize = 64;
const PAIR_READ_TIMEOUT: Duration = Duration::from_secs(30);
const PAIR_CONFIRM_TIMEOUT: Duration = Duration::from_secs(90);

type Ws = WebSocketStream<TcpStream>;

fn ws_config() -> WebSocketConfig {
    // 64 KB chunks and ≤1 MB clipboard text; leave room for JSON escaping.
    WebSocketConfig::default().max_message_size(Some(8 << 20)).max_frame_size(Some(8 << 20))
}

pub(crate) async fn bind(ip: IpAddr, preferred: u16) -> std::io::Result<TcpListener> {
    if preferred != 0 {
        match TcpListener::bind((ip, preferred)).await {
            Ok(l) => return Ok(l),
            Err(e) => tracing::info!("port {preferred} unavailable ({e}), picking a random one"),
        }
    }
    TcpListener::bind((ip, 0)).await
}

/// An IPv6-only listener on `port`, next to the IPv4 one. Phones fall back
/// to IPv6 when IPv4 between the two devices doesn't work (some routers and
/// phones break IPv4 between Wi-Fi clients while IPv6 still flows). None if
/// this Mac has no IPv6.
pub(crate) fn bind_v6(port: u16) -> Option<TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};
    let addr: SocketAddr = (std::net::Ipv6Addr::UNSPECIFIED, port).into();
    let make = || -> std::io::Result<TcpListener> {
        let s = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
        s.set_only_v6(true)?;
        s.set_reuse_address(true)?;
        s.set_nonblocking(true)?;
        s.bind(&addr.into())?;
        s.listen(128)?;
        TcpListener::from_std(s.into())
    };
    match make() {
        Ok(l) => Some(l),
        Err(e) => {
            tracing::info!("no IPv6 listener on port {port}: {e}");
            None
        }
    }
}

pub(crate) async fn accept_loop(inner: Arc<Inner>, listener: TcpListener) {
    loop {
        match listener.accept().await {
            Ok((stream, addr)) => {
                // Every attempt is logged, so "the phone can't connect" can
                // always be told apart from "nothing ever arrived".
                tracing::info!(%addr, "incoming connection");
                let _ = stream.set_nodelay(true);
                tokio::spawn(handle_socket(inner.clone(), stream, addr));
            }
            Err(e) => {
                tracing::warn!("accept failed: {e}");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
}

enum Route {
    Device(String),
    Pair,
    Bad,
}

fn route(uri: Option<&tokio_tungstenite::tungstenite::http::Uri>) -> Route {
    let Some(uri) = uri else { return Route::Bad };
    if uri.path() != "/v1" {
        return Route::Bad;
    }
    let mut device = None;
    let mut pair = false;
    for (k, v) in url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()) {
        match &*k {
            "device" if !v.is_empty() => device = Some(v.into_owned()),
            "pair" if v == "1" => pair = true,
            _ => {}
        }
    }
    match (device, pair) {
        (Some(d), _) => Route::Device(d),
        (None, true) => Route::Pair,
        _ => Route::Bad,
    }
}

async fn handle_socket(inner: Arc<Inner>, stream: TcpStream, addr: SocketAddr) {
    let mut uri = None;
    // The large Err type is tungstenite's callback signature, not ours.
    #[allow(clippy::result_large_err)]
    let cb = |req: &Request, resp: Response| {
        uri = Some(req.uri().clone());
        Ok(resp)
    };
    let ws = match tokio_tungstenite::accept_hdr_async_with_config(stream, cb, Some(ws_config())).await {
        Ok(ws) => ws,
        Err(e) => {
            tracing::info!(%addr, "websocket handshake failed: {e}");
            return;
        }
    };
    match route(uri.as_ref()) {
        Route::Device(id) => match (inner.identity.peer(&id), inner.identity.peer_key(&id)) {
            (Some(record), Some(key)) => run_session(inner, ws, record, key, addr).await,
            _ => {
                tracing::info!(%addr, "rejecting unknown device");
                close(ws, CLOSE_UNKNOWN_DEVICE, "unknown device").await;
            }
        },
        Route::Pair => run_pairing(inner, ws, addr).await,
        Route::Bad => close(ws, CLOSE_BAD_REQUEST, "expected /v1?device= or /v1?pair=1").await,
    }
}

async fn close(mut ws: Ws, code: u16, reason: &str) {
    let frame = CloseFrame { code: CloseCode::from(code), reason: reason.into() };
    let _ = ws.close(Some(frame)).await;
    // Wait briefly for the peer's close echo so the code is delivered.
    let _ = tokio::time::timeout(Duration::from_secs(2), async { while ws.next().await.is_some() {} }).await;
}

fn sealed(cipher: &Cipher, plain: &Plain) -> Message {
    Message::Binary(cipher.seal_plain(plain).into())
}

// ---------------------------------------------------------------------------
// Pairing

struct PairFail {
    code: u16,
    reason: &'static str,
    /// Burn the QR code (e.g. the user declined).
    consume: bool,
}

impl PairFail {
    fn new(code: u16, reason: &'static str) -> Self {
        Self { code, reason, consume: false }
    }
}

async fn run_pairing(inner: Arc<Inner>, mut ws: Ws, addr: SocketAddr) {
    let key = {
        let mut slot = inner.pairing.lock().unwrap();
        match slot.as_mut() {
            Some(s) if !s.expired() && !s.busy => {
                s.busy = true;
                Some(s.key)
            }
            _ => None,
        }
    };
    let Some(key) = key else {
        tracing::info!(%addr, "pair attempt with no pairing window open");
        return close(ws, CLOSE_UNKNOWN_DEVICE, "no pairing in progress").await;
    };

    match pair_handshake(&inner, &mut ws, &key).await {
        Ok(record) => {
            inner.pairing.lock().unwrap().take();
            tracing::info!(peer = %record.id, "paired");
            close(ws, 1000, "paired").await;
            inner.emit(CoreEvent::PairingFinished { ok: true, name: record.name });
            inner.emit(CoreEvent::PeersChanged);
        }
        Err(fail) => {
            {
                let mut slot = inner.pairing.lock().unwrap();
                if fail.consume {
                    slot.take();
                } else if let Some(s) = slot.as_mut() {
                    s.busy = false;
                }
            }
            tracing::info!(%addr, "pairing failed: {}", fail.reason);
            if fail.consume {
                inner.emit(CoreEvent::PairingFinished { ok: false, name: String::new() });
            }
            close(ws, fail.code, fail.reason).await;
        }
    }
}

async fn pair_handshake(inner: &Arc<Inner>, ws: &mut Ws, key: &KeyBytes) -> Result<PeerRecord, PairFail> {
    let key = &Cipher::new(key);
    let frame = tokio::time::timeout(PAIR_READ_TIMEOUT, async {
        while let Some(msg) = ws.next().await {
            match msg {
                Ok(Message::Binary(b)) => return Some(b),
                Ok(Message::Close(_)) | Err(_) => return None,
                Ok(_) => continue,
            }
        }
        None
    })
    .await
    .ok()
    .flatten()
    .ok_or_else(|| PairFail::new(CLOSE_BAD_REQUEST, "no pair_request"))?;

    let plain = key.open_bytes(frame).map_err(|_| PairFail::new(CLOSE_DECRYPT_FAILED, "decrypt failed"))?;
    let env = match Plain::decode_bytes(plain) {
        Ok(Plain::Envelope(env)) if env.ns == "core" && env.ty == "pair_request" => env,
        _ => return Err(PairFail::new(CLOSE_BAD_REQUEST, "expected core.pair_request")),
    };
    if (env.ts - now_ms()).abs() > MAX_CLOCK_SKEW_MS {
        return Err(PairFail::new(CLOSE_BAD_REQUEST, "clock skew"));
    }
    let field = |k: &str| env.body.get(k).and_then(|v| v.as_str()).map(|s| s.trim().to_owned());
    let device_id = field("deviceId").filter(|s| !s.is_empty() && s.len() <= 128);
    let name = field("name").filter(|s| !s.is_empty()).map(|s| s.chars().take(64).collect::<String>());
    let platform = field("platform").unwrap_or_else(|| "unknown".into());
    let (Some(device_id), Some(name)) = (device_id, name) else {
        return Err(PairFail::new(CLOSE_BAD_REQUEST, "pair_request missing deviceId/name"));
    };

    let kind = match platform.as_str() { "android" => "Android device", "ios" => "iPhone", "macos" => "Mac", _ => "device" };
    let question = format!("This {kind} will be able to share its clipboard and send files with this Mac. Only allow devices you own.");
    let title = format!("Pair with “{name}”?");
    let ok = tokio::time::timeout(PAIR_CONFIRM_TIMEOUT, inner.ui.confirm(&title, &question))
        .await
        .unwrap_or(false);
    if !ok {
        let err = Plain::Envelope(Envelope::new("core", "error", json!({"code": "declined", "message": "pairing declined"})));
        let _ = ws.send(sealed(key, &err)).await;
        return Err(PairFail { code: CLOSE_UNKNOWN_DEVICE, reason: "declined", consume: true });
    }

    let device_key = crypto::random_key();
    let record = PeerRecord { id: device_id, name, platform, paired_at: now_ms() };
    inner
        .identity
        .add_peer(record.clone(), &device_key)
        .map_err(|e| {
            tracing::error!("saving paired device failed: {e:#}");
            PairFail::new(1011, "could not store key")
        })?;
    let ok = Plain::Envelope(Envelope::new("core", "pair_ok", json!({ "deviceKey": crypto::b64url(&device_key) })));
    if ws.send(sealed(key, &ok)).await.is_err() {
        // The phone never got its key; undo so it can retry cleanly.
        let _ = inner.identity.remove_peer(&record.id);
        return Err(PairFail::new(1011, "send failed"));
    }
    Ok(record)
}

// ---------------------------------------------------------------------------
// Sessions

async fn run_session(inner: Arc<Inner>, mut ws: Ws, record: PeerRecord, key: KeyBytes, addr: SocketAddr) {
    let (out_tx, mut out_rx) = mpsc::channel::<Outgoing>(OUT_QUEUE);
    let (in_tx, in_rx) = mpsc::channel::<Plain>(IN_QUEUE);
    let peer = PeerRef {
        id: record.id.clone(),
        name: record.name.clone(),
        platform: record.platform.clone(),
        conn: inner.next_conn_id(),
    };
    let cipher = Arc::new(Cipher::new(&key));
    let conn = Arc::new(Conn::new(peer.clone(), addr, out_tx, cipher.clone()));
    tracing::info!(peer = %peer.id, conn = peer.conn, %addr, "connected");

    inner.attach_conn(conn.clone());
    let _ = conn.send_envelope(inner.hello_envelope()).await;
    let dispatcher = tokio::spawn(super::dispatch(inner.clone(), conn.clone(), in_rx));

    let mut replay = ReplayGuard::default();
    let mut missed_pongs = 0u32;
    let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + PING_EVERY, PING_EVERY);
    // Read only when the dispatcher has room: backpressure flows to TCP
    // instead of buffering without bound.
    let mut permit: Option<mpsc::OwnedPermit<Plain>> = None;
    let mut close_with: Option<(u16, &'static str)> = None;
    // Why the session ended, for the log. Declared uninitialized so the
    // compiler proves every exit path sets it.
    let why: String;
    let started = std::time::Instant::now();
    let (mut frames_in, mut bytes_in, mut frames_out, mut bytes_out) = (0u64, 0u64, 0u64, 0u64);

    loop {
        tokio::select! {
            p = in_tx.clone().reserve_owned(), if permit.is_none() => match p {
                Ok(p) => permit = Some(p),
                Err(_) => {
                    why = "local: dispatcher stopped (internal error, see log above)".into();
                    close_with = Some((1011, "internal error"));
                    break;
                }
            },
            msg = ws.next(), if permit.is_some() => match msg {
                Some(Ok(Message::Binary(data))) => {
                    frames_in += 1;
                    bytes_in += data.len() as u64;
                    crate::core::power::note_rx(data.len());
                    let Ok(plain) = cipher.open_bytes(data) else {
                        why = format!("local: frame #{frames_in} failed to decrypt");
                        close_with = Some((CLOSE_DECRYPT_FAILED, "decrypt failed"));
                        break;
                    };
                    match Plain::decode_bytes(plain) {
                        Ok(Plain::Envelope(env)) if !replay.accept(&env) => {
                            tracing::info!(peer = %peer.id, ns = %env.ns, ty = %env.ty, skew_ms = env.ts - crate::core::frame::now_ms(),
                                "dropping stale or replayed envelope");
                        }
                        Ok(p) => {
                            let _ = permit.take().expect("guarded").send(p);
                        }
                        Err(e) => tracing::warn!(peer = %peer.id, "undecodable frame #{frames_in}: {e}"),
                    }
                }
                Some(Ok(Message::Pong(_))) => missed_pongs = 0,
                Some(Ok(Message::Close(frame))) => {
                    why = match frame {
                        Some(f) => format!("remote: close code={} reason={:?}", u16::from(f.code), f.reason.as_str()),
                        None => "remote: close without code".into(),
                    };
                    break;
                }
                None => {
                    why = "remote: connection ended without a close frame".into();
                    break;
                }
                Some(Ok(_)) => {} // ping (auto-answered), text: ignored
                Some(Err(e)) => {
                    why = format!("read error: {e}");
                    break;
                }
            },
            out = out_rx.recv() => match out {
                Some(Outgoing::Sealed(frame)) => {
                    // Batch whatever else is already queued into one flush.
                    frames_out += 1;
                    bytes_out += frame.len() as u64;
                    let mut res = ws.feed(Message::Binary(frame)).await;
                    let mut batched = 1;
                    while res.is_ok() && batched < WRITE_BATCH {
                        match out_rx.try_recv() {
                            Ok(Outgoing::Sealed(f)) => {
                                frames_out += 1;
                                bytes_out += f.len() as u64;
                                res = ws.feed(Message::Binary(f)).await;
                                batched += 1;
                            }
                            Ok(Outgoing::Close(code, reason)) => {
                                close_with = Some((code, reason));
                                break;
                            }
                            Err(_) => break,
                        }
                    }
                    if let Err(e) = res.and(ws.flush().await) {
                        why = format!("write error: {e}");
                        break;
                    }
                    if let Some((code, reason)) = close_with {
                        why = format!("local: close code={code} reason={reason:?}");
                        break;
                    }
                }
                Some(Outgoing::Close(code, reason)) => {
                    why = format!("local: close code={code} reason={reason:?}");
                    close_with = Some((code, reason));
                    break;
                }
                None => {
                    why = "local: send queue closed".into();
                    break;
                }
            },
            _ = ping.tick() => {
                if missed_pongs >= MAX_MISSED_PONGS {
                    why = format!("local: ping timeout ({MAX_MISSED_PONGS} pongs missed)");
                    close_with = Some((1001, "ping timeout"));
                    break;
                }
                missed_pongs += 1;
                if let Err(e) = ws.send(Message::Ping(Vec::new().into())).await {
                    why = format!("write error (ping): {e}");
                    break;
                }
            }
        }
    }

    // Tear down: unblock anything waiting on our queues, let the dispatcher
    // finish what it already has, then tell plugins the peer is gone.
    drop(permit);
    drop(in_tx);
    out_rx.close();
    if let Some((code, reason)) = close_with {
        close(ws, code, reason).await;
    } else {
        drop(ws);
    }
    match tokio::time::timeout(Duration::from_secs(5), dispatcher).await {
        Err(_) => tracing::warn!(peer = %peer.id, "dispatcher did not finish in time"),
        Ok(Err(e)) if e.is_panic() => tracing::error!(peer = %peer.id, "dispatcher panicked: {e}"),
        _ => {}
    }
    inner.detach_conn(&conn).await;
    tracing::info!(
        peer = %peer.id, conn = peer.conn, secs = format!("{:.3}", started.elapsed().as_secs_f64()),
        frames_in, bytes_in, frames_out, bytes_out,
        "disconnected: {why}"
    );
}
