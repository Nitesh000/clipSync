//! End-to-end: a fake phone talks to a real `Core` over WebSockets on
//! loopback, exercising the shared protocol exactly as Android will.
//!
//! Throughput benchmark (release mode matters, crypto is slow in debug):
//!   cargo test --release --no-default-features --features clipboard,files \
//!     --test e2e -- --ignored --nocapture throughput

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use clipsync_lib::core::crypto::{self, b64url_decode, sha256_hex, KeyBytes, Sha256};
use clipsync_lib::core::frame::{Envelope, Plain};
use clipsync_lib::core::identity::MemoryStore;
use clipsync_lib::core::{AutoUi, Core, CoreOptions};
use clipsync_lib::plugins::clipboard::{ClipRead, ClipboardPlugin, MemoryClipboard};
use clipsync_lib::plugins::files::FilesPlugin;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

struct Mac {
    core: Core,
    port: u16,
    clip: Arc<MemoryClipboard>,
    downloads: tempfile::TempDir,
    _home: tempfile::TempDir,
}

async fn start_mac() -> Mac {
    let home = tempfile::tempdir().unwrap();
    let downloads = tempfile::tempdir().unwrap();
    let mut opts = CoreOptions::new(Arc::new(AutoUi { accept: true }));
    opts.dir = home.path().into();
    opts.keys = Arc::new(MemoryStore::default());
    opts.advertise = false;
    opts.bind = Ipv4Addr::LOCALHOST.into();
    opts.port = Some(0);
    let core = Core::new(opts).unwrap();
    core.identity().update(|c| c.download_dir = Some(downloads.path().into())).unwrap();
    let clip = Arc::new(MemoryClipboard::default());
    core.add_plugin(Arc::new(ClipboardPlugin::new(clip.clone(), Duration::from_millis(20))), true).await;
    core.add_plugin(Arc::new(FilesPlugin::new()), true).await;
    let port = core.start().await.unwrap();
    Mac { core, port, clip, downloads, _home: home }
}

struct Phone {
    ws: Ws,
    key: KeyBytes,
}

async fn connect(port: u16, query: &str) -> Ws {
    let (ws, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}/v1?{query}")).await.unwrap();
    ws
}

impl Phone {
    async fn send(&mut self, ns: &str, ty: &str, body: Value) {
        self.send_plain(Plain::Envelope(Envelope::new(ns, ty, body))).await;
    }
    async fn send_plain(&mut self, p: Plain) {
        self.ws.send(Message::Binary(crypto::seal(&self.key, &p.encode()).into())).await.unwrap();
    }
    async fn recv(&mut self) -> Plain {
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(5), self.ws.next())
                .await
                .expect("timed out waiting for a frame")
                .expect("stream ended")
                .expect("ws error");
            if let Message::Binary(b) = msg {
                return Plain::decode(&crypto::open(&self.key, &b).expect("decrypt")).unwrap();
            }
        }
    }
    /// Next envelope of `ns.ty`, skipping anything else.
    async fn expect(&mut self, ns: &str, ty: &str) -> Envelope {
        loop {
            if let Plain::Envelope(e) = self.recv().await {
                if e.ns == ns && e.ty == ty {
                    return e;
                }
            }
        }
    }
    /// Assert nothing of `ns.ty` arrives within `dur`.
    async fn expect_none(&mut self, ns: &str, ty: &str, dur: Duration) {
        let deadline = Instant::now() + dur;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match tokio::time::timeout(left, self.ws.next()).await {
                Err(_) => return,
                Ok(Some(Ok(Message::Binary(b)))) => {
                    if let Ok(Plain::Envelope(e)) = Plain::decode(&crypto::open(&self.key, &b).unwrap()) {
                        assert!(!(e.ns == ns && e.ty == ty), "unexpected {ns}.{ty}: {}", e.body);
                    }
                }
                Ok(_) => {}
            }
        }
    }
}

async fn close_code(ws: &mut Ws) -> u16 {
    loop {
        match tokio::time::timeout(Duration::from_secs(5), ws.next()).await.expect("timed out") {
            Some(Ok(Message::Close(Some(f)))) => return f.code.into(),
            Some(Ok(Message::Close(None))) | None => return 1005,
            Some(Ok(_)) => continue,
            Some(Err(_)) => return 1006,
        }
    }
}

const PHONE_ID: &str = "phone-1";

/// Pair, then open a session and finish the hello exchange.
async fn pair_and_connect(mac: &Mac, plugins: Value) -> Phone {
    let info = mac.core.start_pairing();
    let uri = url::Url::parse(&info.uri).unwrap();
    let k = uri.query_pairs().find(|(k, _)| k == "k").unwrap().1.into_owned();
    let pairing_key: KeyBytes = b64url_decode(&k).unwrap().try_into().unwrap();

    let mut p = Phone { ws: connect(mac.port, "pair=1").await, key: pairing_key };
    p.send("core", "pair_request", json!({ "deviceId": PHONE_ID, "name": "Pixel 8", "platform": "android" })).await;
    let ok = p.expect("core", "pair_ok").await;
    let device_key: KeyBytes =
        b64url_decode(ok.body["deviceKey"].as_str().unwrap()).unwrap().try_into().unwrap();
    assert_eq!(close_code(&mut p.ws).await, 1000);

    let mut p = Phone { ws: connect(mac.port, &format!("device={PHONE_ID}")).await, key: device_key };
    let hello = p.expect("core", "hello").await;
    assert_eq!(hello.body["platform"], "macos");
    assert_eq!(hello.body["protocol"], 1);
    p.send("core", "hello", json!({
        "deviceId": PHONE_ID, "name": "Pixel 8", "platform": "android", "protocol": 1, "plugins": plugins,
    }))
    .await;
    // Wait for the core to process our hello.
    for _ in 0..100 {
        if mac.core.devices().iter().any(|d| d.connected && !d.active_plugins.is_empty()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    p
}

fn all_plugins() -> Value {
    json!([{ "id": "clipboard", "v": 1 }, { "id": "files", "v": 1 }])
}

#[tokio::test]
async fn rejects_unknown_devices_bad_frames_and_unsolicited_pairing() {
    let mac = start_mac().await;

    let mut ws = connect(mac.port, "device=nobody").await;
    assert_eq!(close_code(&mut ws).await, 4401);

    // No pairing window open.
    let mut ws = connect(mac.port, "pair=1").await;
    assert_eq!(close_code(&mut ws).await, 4401);

    let mut p = pair_and_connect(&mac, all_plugins()).await;
    p.ws.send(Message::Binary(vec![0u8; 40].into())).await.unwrap();
    assert_eq!(close_code(&mut p.ws).await, 4403);

    // The pairing key was one-time.
    let mut ws = connect(mac.port, "pair=1").await;
    assert_eq!(close_code(&mut ws).await, 4401);
}

#[tokio::test]
async fn pairing_with_wrong_key_is_rejected() {
    let mac = start_mac().await;
    mac.core.start_pairing();
    let mut p = Phone { ws: connect(mac.port, "pair=1").await, key: crypto::random_key() };
    p.send("core", "pair_request", json!({ "deviceId": "evil", "name": "x", "platform": "android" })).await;
    assert_eq!(close_code(&mut p.ws).await, 4403);
    assert!(mac.core.devices().is_empty());
}

#[tokio::test]
async fn hello_negotiates_and_renegotiates() {
    let mac = start_mac().await;
    let mut p = pair_and_connect(&mac, json!([{ "id": "clipboard", "v": 1 }, { "id": "files", "v": 2 }])).await;
    let dev = &mac.core.devices()[0];
    assert_eq!(dev.name, "Pixel 8");
    assert_eq!(dev.active_plugins, vec!["clipboard"]); // files: major mismatch

    mac.core.set_plugin_enabled("clipboard", false).await.unwrap();
    let hello = p.expect("core", "hello").await;
    let ids: Vec<_> = hello.body["plugins"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec!["files"]);
    assert!(mac.core.devices()[0].active_plugins.is_empty());

    mac.core.set_plugin_enabled("clipboard", true).await.unwrap();
    p.expect("core", "hello").await;
    assert_eq!(mac.core.devices()[0].active_plugins, vec!["clipboard"]);
}

#[tokio::test]
async fn replayed_envelopes_are_dropped() {
    let mac = start_mac().await;
    let mut p = pair_and_connect(&mac, all_plugins()).await;
    let env = Envelope::new("clipboard", "text", json!({ "text": "once" }));
    p.send_plain(Plain::Envelope(env.clone())).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(mac.clip.text().as_deref(), Some("once"));

    tokio::time::sleep(Duration::from_millis(100)).await;
    mac.clip.user_copy(ClipRead::Text("mac copy".into()));
    p.expect("clipboard", "text").await;
    p.send_plain(Plain::Envelope(env)).await; // replay
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(mac.clip.text().as_deref(), Some("mac copy"));

    let mut stale = Envelope::new("clipboard", "text", json!({ "text": "old" }));
    stale.ts -= 10 * 60 * 1000;
    p.send_plain(Plain::Envelope(stale)).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(mac.clip.text().as_deref(), Some("mac copy"));
}

#[tokio::test]
async fn clipboard_both_ways_without_echo() {
    let mac = start_mac().await;
    let mut p = pair_and_connect(&mac, all_plugins()).await;
    // The watcher only starts polling once a clipboard peer is active, and
    // copies from before that aren't sent; let it arm.
    tokio::time::sleep(Duration::from_millis(100)).await;

    mac.clip.user_copy(ClipRead::Text("hello from mac".into()));
    let e = p.expect("clipboard", "text").await;
    assert_eq!(e.body["text"], "hello from mac");
    assert_eq!(e.body["hash"], crypto::sha256_hex(b"hello from mac"));

    // Password-manager copies are never sent.
    mac.clip.user_copy(ClipRead::Concealed);
    p.expect_none("clipboard", "text", Duration::from_millis(200)).await;

    p.send("clipboard", "text", json!({ "text": "hello from phone", "hash": crypto::sha256_hex(b"hello from phone") })).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(mac.clip.text().as_deref(), Some("hello from phone"));
    // The watcher must not bounce it back.
    p.expect_none("clipboard", "text", Duration::from_millis(300)).await;

    // Explicit send via the plugin command (tray / API path).
    let r = mac.core.plugin_command("clipboard", "send", json!({ "text": "via api" })).await.unwrap();
    assert_eq!(r["sent"], 1);
    assert_eq!(p.expect("clipboard", "text").await.body["text"], "via api");
}

#[tokio::test]
async fn file_from_phone_to_mac() {
    let mac = start_mac().await;
    let mut p = pair_and_connect(&mac, all_plugins()).await;
    let data: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
    let stream = Uuid::new_v4();

    p.send("files", "offer", json!({ "streamId": stream, "name": "../photo.jpg", "size": data.len(), "mime": "image/jpeg" })).await;
    let acc = p.expect("files", "accept").await;
    assert_eq!(acc.body["streamId"], stream.to_string());
    for (seq, chunk) in data.chunks(64 * 1024).enumerate() {
        p.send_plain(Plain::Chunk { stream, seq: seq as u32, data: Bytes::copy_from_slice(chunk) }).await;
    }
    p.send("files", "done", json!({ "streamId": stream, "sha256": sha256_hex(&data) })).await;

    let dest = mac.downloads.path().join("photo.jpg");
    for _ in 0..200 {
        if dest.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(std::fs::read(&dest).unwrap(), data);
    let leftovers: Vec<_> = std::fs::read_dir(mac.downloads.path()).unwrap().collect();
    assert_eq!(leftovers.len(), 1, "no .part file left behind");
}

#[tokio::test]
async fn corrupt_file_is_discarded() {
    let mac = start_mac().await;
    let mut p = pair_and_connect(&mac, all_plugins()).await;
    let stream = Uuid::new_v4();
    p.send("files", "offer", json!({ "streamId": stream, "name": "x.bin", "size": 4, "mime": "" })).await;
    p.expect("files", "accept").await;
    p.send_plain(Plain::Chunk { stream, seq: 0, data: Bytes::from_static(b"abcd") }).await;
    p.send("files", "done", json!({ "streamId": stream, "sha256": "00" })).await;
    let c = p.expect("files", "cancel").await;
    assert_eq!(c.body["reason"], "checksum mismatch");
    assert_eq!(std::fs::read_dir(mac.downloads.path()).unwrap().count(), 0);
}

/// Phone side of a Mac → phone transfer: accept, collect, verify.
async fn receive_file(p: &mut Phone) -> (String, Vec<u8>) {
    let (offer, data) = receive_offered_file(p).await;
    (offer["name"].as_str().unwrap().to_owned(), data)
}

/// Like [`receive_file`], returning the whole offer body.
async fn receive_offered_file(p: &mut Phone) -> (Value, Vec<u8>) {
    let offer = p.expect("files", "offer").await;
    let stream: Uuid = offer.body["streamId"].as_str().unwrap().parse().unwrap();
    p.send("files", "accept", json!({ "streamId": stream })).await;
    let mut got = Vec::new();
    let mut next = 0;
    loop {
        match p.recv().await {
            Plain::Chunk { stream: s, seq, data } if s == stream => {
                assert_eq!(seq, next);
                next += 1;
                got.extend_from_slice(&data);
            }
            Plain::Envelope(e) if e.ns == "files" && e.ty == "done" => {
                assert_eq!(e.body["sha256"], sha256_hex(&got));
                return (offer.body, got);
            }
            _ => {}
        }
    }
}

#[tokio::test]
async fn file_from_mac_to_phone_and_queueing() {
    let mac = start_mac().await;
    let mut p = pair_and_connect(&mac, all_plugins()).await;
    let src = tempfile::tempdir().unwrap();
    let a = src.path().join("a.apk");
    let b = src.path().join("b.txt");
    let data_a: Vec<u8> = (0..200_000u32).map(|i| (i % 256) as u8).collect();
    std::fs::write(&a, &data_a).unwrap();
    std::fs::write(&b, b"second").unwrap();

    mac.core.plugin_command("files", "send", json!({ "path": a })).await.unwrap();
    mac.core.plugin_command("files", "send", json!({ "path": b, "peer": "pixel 8" })).await.unwrap();

    // Queued: strictly one after the other.
    assert_eq!(receive_file(&mut p).await, ("a.apk".into(), data_a));
    assert_eq!(receive_file(&mut p).await, ("b.txt".into(), b"second".to_vec()));
}

#[tokio::test]
async fn unpair_from_phone() {
    let mac = start_mac().await;
    let mut p = pair_and_connect(&mac, all_plugins()).await;
    p.send("core", "unpair", json!({})).await;
    assert_eq!(close_code(&mut p.ws).await, 1000);
    assert!(mac.core.devices().is_empty());
    let mut ws = connect(mac.port, &format!("device={PHONE_ID}")).await;
    assert_eq!(close_code(&mut ws).await, 4401);
}

// ---------------------------------------------------------------------------

fn mbps(bytes: usize, d: Duration) -> f64 {
    bytes as f64 / d.as_secs_f64() / 1e6
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "benchmark; run in --release"]
async fn throughput() {
    const SIZE: usize = 512 << 20;
    let mac = start_mac().await;
    let mut p = pair_and_connect(&mac, all_plugins()).await;
    let src = tempfile::tempdir().unwrap();
    let path = src.path().join("big.bin");
    let data: Vec<u8> = (0..SIZE).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    std::fs::write(&path, &data).unwrap();

    // Mac → phone
    let t = Instant::now();
    mac.core.plugin_command("files", "send", json!({ "path": path })).await.unwrap();
    let offer = p.expect("files", "offer").await;
    let stream: Uuid = offer.body["streamId"].as_str().unwrap().parse().unwrap();
    p.send("files", "accept", json!({ "streamId": stream })).await;
    let mut n = 0usize;
    let mut h = Sha256::new();
    loop {
        match p.recv().await {
            Plain::Chunk { data, .. } => {
                h.update(&data);
                n += data.len();
            }
            Plain::Envelope(e) if e.ty == "done" => {
                assert_eq!(e.body["sha256"], h.finish_hex());
                break;
            }
            _ => {}
        }
    }
    assert_eq!(n, SIZE);
    let out = mbps(SIZE, t.elapsed());

    // phone → Mac
    let t = Instant::now();
    let stream = Uuid::new_v4();
    p.send("files", "offer", json!({ "streamId": stream, "name": "up.bin", "size": SIZE, "mime": "" })).await;
    p.expect("files", "accept").await;
    let mut h = Sha256::new();
    for (seq, chunk) in data.chunks(64 * 1024).enumerate() {
        h.update(chunk);
        p.send_plain(Plain::Chunk { stream, seq: seq as u32, data: Bytes::copy_from_slice(chunk) }).await;
    }
    p.send("files", "done", json!({ "streamId": stream, "sha256": h.finish_hex() })).await;
    let dest = mac.downloads.path().join("up.bin");
    while !dest.exists() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let inb = mbps(SIZE, t.elapsed());

    // Crypto alone, for reference.
    let key = crypto::random_key();
    let chunk = vec![7u8; 64 * 1024];
    let t = Instant::now();
    let mut total = 0;
    while total < SIZE {
        let f = crypto::seal(&key, &chunk);
        std::hint::black_box(crypto::open(&key, &f).unwrap());
        total += chunk.len();
    }
    let seal_open = mbps(SIZE, t.elapsed());

    println!("\n  Mac → phone : {out:>7.0} MB/s\n  phone → Mac : {inb:>7.0} MB/s\n  seal+open   : {seal_open:>7.0} MB/s (one core)\n");
}

#[tokio::test]
async fn hello_is_validated() {
    let mac = start_mac().await;
    let p = pair_and_connect(&mac, all_plugins()).await;
    let key = p.key;
    drop(p);

    for (body, code) in [
        (json!({ "deviceId": "someone-else", "protocol": 1, "plugins": [] }), 4403),
        (json!({ "deviceId": PHONE_ID, "protocol": 2, "plugins": [] }), 4400),
    ] {
        let mut p = Phone { ws: connect(mac.port, &format!("device={PHONE_ID}")).await, key };
        p.expect("core", "hello").await;
        p.send("core", "hello", body).await;
        assert_eq!(close_code(&mut p.ws).await, code);
    }
}

#[tokio::test]
async fn pairing_uri_carries_direct_address() {
    let mac = start_mac().await;
    let info = mac.core.start_pairing_with_host(Some("10.0.2.2"));
    assert!(info.uri.contains(&format!("&h=10.0.2.2&p={}", mac.port)), "{}", info.uri);
}

/// Phone drops mid-transfer, reconnects at once and re-offers the same file
/// with a new streamId: must be accepted (not "busy"), no .part left behind.
#[tokio::test]
async fn reoffer_after_drop_is_accepted() {
    let mac = start_mac().await;
    let p = pair_and_connect(&mac, all_plugins()).await;
    let key = p.key;
    let mut p = p;
    let data = vec![42u8; 200_000];

    let s1 = Uuid::new_v4();
    p.send("files", "offer", json!({ "streamId": s1, "name": "clip.mp4", "size": data.len(), "mime": "video/mp4" })).await;
    p.expect("files", "accept").await;
    p.send_plain(Plain::Chunk { stream: s1, seq: 0, data: Bytes::copy_from_slice(&data[..65536]) }).await;
    drop(p); // link dies mid-transfer

    let mut p = Phone { ws: connect(mac.port, &format!("device={PHONE_ID}")).await, key };
    p.expect("core", "hello").await;
    p.send("core", "hello", json!({ "deviceId": PHONE_ID, "protocol": 1, "plugins": all_plugins() })).await;
    let s2 = Uuid::new_v4();
    p.send("files", "offer", json!({ "streamId": s2, "name": "clip.mp4", "size": data.len(), "mime": "video/mp4" })).await;
    let acc = p.expect("files", "accept").await;
    assert_eq!(acc.body["streamId"], s2.to_string());
    for (seq, chunk) in data.chunks(65536).enumerate() {
        p.send_plain(Plain::Chunk { stream: s2, seq: seq as u32, data: Bytes::copy_from_slice(chunk) }).await;
    }
    p.send("files", "done", json!({ "streamId": s2, "sha256": sha256_hex(&data) })).await;
    let dest = mac.downloads.path().join("clip.mp4");
    for _ in 0..300 {
        if dest.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(std::fs::read(&dest).unwrap(), data);
    let names: Vec<_> = std::fs::read_dir(mac.downloads.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names.len(), 1, "partial file from the dropped stream must be gone: {names:?}");

    // The Transfers window, opened late, can still see how it went.
    let mut rec = Value::Null;
    for _ in 0..50 {
        let list = mac.core.plugin_command("files", "transfers", json!({})).await.unwrap();
        if let Some(r) = list.as_array().unwrap().iter().find(|r| r["streamId"] == s2.to_string() && r["ok"] == true) {
            rec = r.clone();
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(rec["direction"], "in", "{rec}");
    assert_eq!(rec["bytes"], data.len() as u64);
    assert_eq!(rec["total"], data.len() as u64);
    assert!(rec["startedAt"].as_i64().unwrap() <= rec["finishedAt"].as_i64().unwrap());
}

// ---- folders and batches ----

/// Answers every prompt with `accept` and counts them.
#[derive(Default)]
struct CountingUi {
    asked: std::sync::atomic::AtomicUsize,
    notices: std::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl clipsync_lib::core::UiBridge for CountingUi {
    async fn confirm(&self, _title: &str, _message: &str) -> bool {
        self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        true
    }
    fn notify(&self, n: clipsync_lib::plugin::Notice) {
        self.notices.lock().unwrap().push(n.title);
    }
}

async fn start_asking_mac(ui: Arc<CountingUi>) -> Mac {
    let home = tempfile::tempdir().unwrap();
    let downloads = tempfile::tempdir().unwrap();
    let mut opts = CoreOptions::new(ui);
    opts.dir = home.path().into();
    opts.keys = Arc::new(MemoryStore::default());
    opts.advertise = false;
    opts.bind = Ipv4Addr::LOCALHOST.into();
    opts.port = Some(0);
    let core = Core::new(opts).unwrap();
    core.identity()
        .update(|c| {
            c.download_dir = Some(downloads.path().into());
            c.files_auto_accept = false;
        })
        .unwrap();
    let clip = Arc::new(MemoryClipboard::default());
    core.add_plugin(Arc::new(FilesPlugin::new()), true).await;
    let port = core.start().await.unwrap();
    Mac { core, port, clip, downloads, _home: home }
}

/// Phone side: offer one file of a batch and stream it.
async fn phone_sends(p: &mut Phone, batch: &Value, path: &str, data: &[u8]) {
    let stream = Uuid::new_v4();
    let name = path.rsplit('/').next().unwrap();
    p.send("files", "offer", json!({
        "streamId": stream, "name": name, "size": data.len(), "mime": "", "path": path, "batch": batch,
    }))
    .await;
    let acc = p.expect("files", "accept").await;
    assert_eq!(acc.body["streamId"], stream.to_string());
    for (seq, chunk) in data.chunks(64 * 1024).enumerate() {
        p.send_plain(Plain::Chunk { stream, seq: seq as u32, data: Bytes::copy_from_slice(chunk) }).await;
    }
    p.send("files", "done", json!({ "streamId": stream, "sha256": sha256_hex(data) })).await;
}

async fn transfer_record(mac: &Mac, id: Uuid, done: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..200 {
        let list = mac.core.plugin_command("files", "transfers", json!({})).await.unwrap();
        if let Some(r) = list.as_array().unwrap().iter().find(|r| r["streamId"] == id.to_string() && done(r)) {
            return r.clone();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no matching transfer record for {id}");
}

#[tokio::test]
async fn folder_from_phone_to_mac_asks_once_and_keeps_structure() {
    let ui = Arc::new(CountingUi::default());
    let mac = start_asking_mac(ui.clone()).await;
    let mut p = pair_and_connect(&mac, all_plugins()).await;
    // "Photos" already exists, so the batch lands in "Photos (1)".
    std::fs::create_dir(mac.downloads.path().join("Photos")).unwrap();
    let asked_before = ui.asked.load(std::sync::atomic::Ordering::SeqCst); // pairing asks too

    let id = Uuid::new_v4();
    let a: Vec<u8> = (0..150_000u32).map(|i| (i % 253) as u8).collect();
    let batch = json!({ "id": id, "name": "Photos", "files": 3, "bytes": a.len() + 6 });
    phone_sends(&mut p, &batch, "Photos/a.jpg", &a).await;
    phone_sends(&mut p, &batch, "Photos/2024/../x/b.txt", b"bbb").await;
    phone_sends(&mut p, &batch, "Photos/a.jpg", b"dup").await;

    let rec = transfer_record(&mac, id, |r| r["ok"] == true).await;
    let root = mac.downloads.path().join("Photos (1)");
    assert_eq!(std::fs::read(root.join("a.jpg")).unwrap(), a);
    assert_eq!(std::fs::read(root.join("2024/x/b.txt")).unwrap(), b"bbb");
    assert_eq!(std::fs::read(root.join("a (1).jpg")).unwrap(), b"dup");
    assert_eq!(ui.asked.load(std::sync::atomic::Ordering::SeqCst) - asked_before, 1, "one prompt per batch");
    assert_eq!((rec["batch"].as_bool(), rec["files"].as_u64(), rec["filesDone"].as_u64()), (Some(true), Some(3), Some(3)));
    assert_eq!(rec["detail"]["path"], root.to_string_lossy().as_ref());
    // One notification for the whole batch.
    for _ in 0..50 {
        if !ui.notices.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(*ui.notices.lock().unwrap(), vec!["Received from Pixel 8".to_owned()]);
}

/// A sender that leaves the top folder out of `path` still gets a folder,
/// named after the batch; loose files of a multi-file share (no `path`)
/// stay flat.
#[tokio::test]
async fn folder_without_top_dir_in_path_uses_the_batch_name() {
    let mac = start_mac().await;
    let mut p = pair_and_connect(&mac, all_plugins()).await;
    let id = Uuid::new_v4();
    let batch = json!({ "id": id, "name": "Camera", "files": 2, "bytes": 6 });
    phone_sends(&mut p, &batch, "IMG_1.jpg", b"one").await;
    phone_sends(&mut p, &batch, "2024/IMG_2.jpg", b"two").await;
    transfer_record(&mac, id, |r| r["ok"] == true).await;
    assert_eq!(dir_names(mac.downloads.path()), vec!["2024/", "2024/IMG_2.jpg", "Camera/", "Camera/IMG_1.jpg"]);
}

#[tokio::test]
async fn batch_offers_after_a_cancel_are_refused() {
    let mac = start_mac().await;
    let mut p = pair_and_connect(&mac, all_plugins()).await;
    let id = Uuid::new_v4();
    let batch = json!({ "id": id, "name": "2 items", "files": 2, "bytes": 8 });
    let s1 = Uuid::new_v4();
    p.send("files", "offer", json!({ "streamId": s1, "name": "a.txt", "size": 4, "mime": "", "batch": batch })).await;
    p.expect("files", "accept").await;
    // The Mac user cancels the whole batch from the Transfers window.
    mac.core.plugin_command("files", "cancel", json!({ "streamId": id })).await.unwrap();
    let c = p.expect("files", "cancel").await;
    assert_eq!(c.body["streamId"], s1.to_string());
    let s2 = Uuid::new_v4();
    p.send("files", "offer", json!({ "streamId": s2, "name": "b.txt", "size": 4, "mime": "", "batch": batch })).await;
    let r = p.expect("files", "reject").await;
    assert_eq!((r.body["streamId"].as_str(), r.body["reason"].as_str()), (Some(s2.to_string().as_str()), Some("cancelled")));
    let rec = transfer_record(&mac, id, |r| r["ok"] == false).await;
    assert_eq!(rec["detail"]["error"], "Cancelled");
    assert_eq!(std::fs::read_dir(mac.downloads.path()).unwrap().count(), 0, "partial file removed");
}

#[tokio::test]
async fn folder_from_mac_to_phone_is_one_batch() {
    let mac = start_mac().await;
    let mut p = pair_and_connect(&mac, all_plugins()).await;
    let src = tempfile::tempdir().unwrap();
    let root = src.path().join("Trip");
    std::fs::create_dir_all(root.join("day 2")).unwrap();
    std::fs::write(root.join("b.txt"), b"second").unwrap();
    std::fs::write(root.join("A.txt"), b"first").unwrap();
    std::fs::write(root.join("day 2/c.txt"), b"third").unwrap();
    std::fs::write(root.join(".DS_Store"), b"skip me").unwrap();

    let r = mac.core.plugin_command("files", "send", json!({ "paths": [root] })).await.unwrap();
    assert_eq!((r["name"].as_str(), r["files"].as_u64(), r["bytes"].as_u64()), (Some("Trip"), Some(3), Some(16)));
    let id: Uuid = r["queued"][0]["streamId"].as_str().unwrap().parse().unwrap();

    let mut got = Vec::new();
    for _ in 0..3 {
        let (offer, data) = receive_offered_file(&mut p).await;
        assert_eq!(offer["batch"]["id"], id.to_string());
        assert_eq!((offer["batch"]["files"].as_u64(), offer["batch"]["bytes"].as_u64()), (Some(3), Some(16)));
        got.push((offer["path"].as_str().unwrap().to_owned(), data));
    }
    assert_eq!(got, vec![
        ("Trip/A.txt".to_owned(), b"first".to_vec()),
        ("Trip/b.txt".to_owned(), b"second".to_vec()),
        ("Trip/day 2/c.txt".to_owned(), b"third".to_vec()),
    ]);
    let rec = transfer_record(&mac, id, |r| r["ok"] == true).await;
    assert_eq!((rec["filesDone"].as_u64(), rec["bytes"].as_u64()), (Some(3), Some(16)));
}

#[tokio::test]
async fn declining_a_batch_stops_the_rest() {
    let mac = start_mac().await;
    let mut p = pair_and_connect(&mac, all_plugins()).await;
    let src = tempfile::tempdir().unwrap();
    let files: Vec<_> = (0..3).map(|i| src.path().join(format!("{i}.txt"))).collect();
    for f in &files {
        std::fs::write(f, b"x").unwrap();
    }
    let r = mac.core.plugin_command("files", "send", json!({ "paths": files })).await.unwrap();
    let id: Uuid = r["queued"][0]["streamId"].as_str().unwrap().parse().unwrap();
    assert_eq!(r["name"], "3 items");

    let offer = p.expect("files", "offer").await;
    assert!(offer.body.get("path").is_none(), "loose files carry no path");
    p.send("files", "reject", json!({ "streamId": offer.body["streamId"], "reason": "declined" })).await;
    p.expect_none("files", "offer", Duration::from_millis(400)).await;
    let rec = transfer_record(&mac, id, |r| r["ok"] == false).await;
    assert_eq!(rec["detail"]["error"], "Pixel 8 declined the file.");
}

/// Answers prompts with `accept`, slowly (a user taking a moment).
struct SlowUi;

#[async_trait::async_trait]
impl clipsync_lib::core::UiBridge for SlowUi {
    async fn confirm(&self, _title: &str, _message: &str) -> bool {
        tokio::time::sleep(Duration::from_millis(300)).await;
        true
    }
    fn notify(&self, _n: clipsync_lib::plugin::Notice) {}
}

fn dir_names(dir: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = walk_names(dir);
    v.sort();
    v
}

fn walk_names(dir: &std::path::Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .flat_map(|e| {
            let e = e.unwrap();
            let name = e.file_name().to_string_lossy().into_owned();
            if e.file_type().unwrap().is_dir() {
                let mut sub: Vec<String> = walk_names(&e.path()).into_iter().map(|n| format!("{name}/{n}")).collect();
                sub.push(format!("{name}/"));
                sub
            } else {
                vec![name]
            }
        })
        .collect()
}

/// The phone cancels a batch file while the Mac is still asking: the Mac
/// must not accept it afterwards, nor leave a .part behind.
#[tokio::test]
async fn cancel_before_accept_drops_the_offer_and_the_batch() {
    let home = tempfile::tempdir().unwrap();
    let downloads = tempfile::tempdir().unwrap();
    let mut opts = CoreOptions::new(Arc::new(SlowUi));
    opts.dir = home.path().into();
    opts.keys = Arc::new(MemoryStore::default());
    opts.advertise = false;
    opts.bind = Ipv4Addr::LOCALHOST.into();
    opts.port = Some(0);
    let core = Core::new(opts).unwrap();
    core.identity()
        .update(|c| {
            c.download_dir = Some(downloads.path().into());
            c.files_auto_accept = false;
        })
        .unwrap();
    core.add_plugin(Arc::new(FilesPlugin::new()), true).await;
    let port = core.start().await.unwrap();
    let mac = Mac { core, port, clip: Arc::new(MemoryClipboard::default()), downloads, _home: home };
    let mut p = pair_and_connect(&mac, all_plugins()).await;

    let id = Uuid::new_v4();
    let batch = json!({ "id": id, "name": "BigOut", "files": 2, "bytes": 8 });
    let s1 = Uuid::new_v4();
    p.send("files", "offer", json!({ "streamId": s1, "name": "v0.bin", "size": 4, "mime": "", "path": "BigOut/v0.bin", "batch": batch })).await;
    p.send("files", "cancel", json!({ "streamId": s1, "reason": "cancelled by user" })).await;
    p.expect_none("files", "accept", Duration::from_millis(800)).await;
    let rec = transfer_record(&mac, id, |r| r["ok"] == false).await;
    assert_eq!(rec["detail"]["error"], "Pixel 8 cancelled it.");
    let left = dir_names(mac.downloads.path());
    assert!(left.iter().all(|n| !n.ends_with(".part")), "no partial file: {left:?}");
}

/// The phone's cancel names a file of the batch that already finished
/// (it raced the next offer): the next, open file must still be dropped
/// and the batch closed.
#[tokio::test]
async fn cancel_for_a_finished_batch_file_stops_the_batch() {
    let mac = start_mac().await;
    let mut p = pair_and_connect(&mac, all_plugins()).await;
    let id = Uuid::new_v4();
    let batch = json!({ "id": id, "name": "BigOut", "files": 3, "bytes": 12 });
    let s1 = Uuid::new_v4();
    p.send("files", "offer", json!({ "streamId": s1, "name": "v0.bin", "size": 4, "mime": "", "path": "BigOut/v0.bin", "batch": batch })).await;
    p.expect("files", "accept").await;
    p.send_plain(Plain::Chunk { stream: s1, seq: 0, data: Bytes::from_static(b"v0v0") }).await;
    p.send("files", "done", json!({ "streamId": s1, "sha256": sha256_hex(b"v0v0") })).await;
    let s2 = Uuid::new_v4();
    p.send("files", "offer", json!({ "streamId": s2, "name": "v1.bin", "size": 4, "mime": "", "path": "BigOut/v1.bin", "batch": batch })).await;
    p.expect("files", "accept").await;
    p.send("files", "cancel", json!({ "streamId": s1, "reason": "cancelled by user" })).await;

    let rec = transfer_record(&mac, id, |r| r["ok"] == false).await;
    assert_eq!(rec["filesDone"], 1);
    let mut left = Vec::new();
    for _ in 0..100 {
        left = dir_names(mac.downloads.path());
        if !left.iter().any(|n| n.ends_with(".part")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(left, vec!["BigOut/", "BigOut/v0.bin"]);
    // Later offers of the batch are refused.
    let s3 = Uuid::new_v4();
    p.send("files", "offer", json!({ "streamId": s3, "name": "v2.bin", "size": 4, "mime": "", "path": "BigOut/v2.bin", "batch": batch })).await;
    assert_eq!(p.expect("files", "reject").await.body["reason"], "cancelled");
}

#[tokio::test]
async fn cancelling_a_sending_batch_tells_the_phone() {
    let mac = start_mac().await;
    let mut p = pair_and_connect(&mac, all_plugins()).await;
    let src = tempfile::tempdir().unwrap();
    let root = src.path().join("Album");
    std::fs::create_dir(&root).unwrap();
    for i in 0..3 {
        std::fs::write(root.join(format!("{i}.jpg")), b"jpg").unwrap();
    }
    let r = mac.core.plugin_command("files", "send", json!({ "paths": [root] })).await.unwrap();
    let id: Uuid = r["queued"][0]["streamId"].as_str().unwrap().parse().unwrap();

    // The phone is still deciding when the Mac user cancels the whole batch.
    let offer = p.expect("files", "offer").await;
    mac.core.plugin_command("files", "cancel", json!({ "streamId": id })).await.unwrap();
    let c = p.expect("files", "cancel").await;
    assert_eq!(c.body["streamId"], offer.body["streamId"]);
    p.expect_none("files", "offer", Duration::from_millis(400)).await;
    let rec = transfer_record(&mac, id, |r| r["ok"] == false).await;
    assert_eq!(rec["detail"]["error"], "Cancelled");
}

// ---- fastlane (the "hotspot" is loopback; Wi-Fi is a fake) ----

use clipsync_lib::plugins::fastlane::{fake::FakeWifi, FastlanePlugin, Timing};

fn fast_timing() -> Timing {
    Timing {
        beacon_every: Duration::from_millis(50),
        beacon_for: Duration::from_secs(3),
        lease_wait: Duration::from_secs(2),
        idle_end: Duration::from_millis(300),
        idle_max: Duration::from_secs(5),
        vanish_wait: Duration::from_secs(1),
        reconnect_grace: Duration::from_secs(1),
        request_wait: Duration::from_secs(5),
        tick: Duration::from_millis(100),
        rejoin_wait: Duration::from_millis(500),
        busy_sample: Duration::from_millis(100),
    }
}

fn fast_plugins() -> Value {
    json!([{ "id": "clipboard", "v": 1 }, { "id": "files", "v": 1 }, { "id": "fastlane", "v": 1 }])
}

async fn start_fast_mac() -> (Mac, Arc<FakeWifi>) {
    let mac = start_mac().await;
    let wifi = Arc::new(FakeWifi::default());
    mac.core.add_plugin(Arc::new(FastlanePlugin::new(wifi.clone(), fast_timing())), true).await;
    assert!(
        mac.core.plugins().iter().any(|p| p.id == "fastlane" && p.enabled),
        "fast transfer is on by default"
    );
    (mac, wifi)
}

/// Play the phone's side of a session up to the fast link: answer the Mac's
/// accept, check the `here` beacon, connect "over the hotspot".
async fn phone_runs_session(mac: &Mac, p: &mut Phone, session: Uuid) -> Phone {
    let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    p.send("fastlane", "offer", json!({
        "sessionId": session, "ssid": "DIRECT-cs-1234", "passphrase": "s3cret-pass",
        "security": "wpa2", "band": "unknown", "udpPort": udp.local_addr().unwrap().port(), "bytes": 500_000_000u64,
    })).await;
    let acc = p.expect("fastlane", "accept").await;
    assert_eq!(acc.body["sessionId"], session.to_string());

    let mut buf = vec![0u8; 2048];
    let (n, from) = tokio::time::timeout(Duration::from_secs(3), udp.recv_from(&mut buf)).await.expect("no beacon").unwrap();
    assert_eq!(from.ip(), Ipv4Addr::LOCALHOST);
    let Plain::Envelope(here) = Plain::decode(&crypto::open(&p.key, &buf[..n]).expect("beacon sealed with the device key")).unwrap() else {
        panic!("beacon is not an envelope")
    };
    assert_eq!((here.ns.as_str(), here.ty.as_str()), ("fastlane", "here"));
    assert_eq!(here.body["sessionId"], session.to_string());
    assert_eq!(here.body["deviceId"], mac.core.identity().device_id());
    let port = here.body["port"].as_u64().unwrap() as u16;
    assert_eq!(port, mac.port);

    let mut fast = Phone { ws: connect(port, &format!("device={PHONE_ID}")).await, key: p.key };
    fast.expect("core", "hello").await;
    fast.send("core", "hello", json!({ "deviceId": PHONE_ID, "protocol": 1, "plugins": fast_plugins() })).await;
    fast
}

async fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..100 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test]
async fn fastlane_phone_initiated_session() {
    let (mac, wifi) = start_fast_mac().await;
    let mut p = pair_and_connect(&mac, fast_plugins()).await;
    let session = Uuid::new_v4();
    let mut fast = phone_runs_session(&mac, &mut p, session).await;
    assert_eq!(wifi.events(), ["join DIRECT-cs-1234 s3cret-pass"]);

    // A second offer while busy is refused.
    fast.send("fastlane", "offer", json!({ "sessionId": Uuid::new_v4(), "ssid": "x", "udpPort": 1 })).await;
    assert_eq!(fast.expect("fastlane", "reject").await.body["reason"], "busy");

    // The phone ends and stops its hotspot: the Mac forgets it and lets
    // macOS rejoin the usual network (no Wi-Fi cycle needed).
    fast.send("fastlane", "end", json!({ "sessionId": session })).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    wifi.hotspot_off();
    wait_until("forget", || wifi.events().iter().any(|e| e == "forget DIRECT-cs-1234")).await;
    assert!(!wifi.events().contains(&"cycle".to_string()));
    let st = mac.core.plugin_command("fastlane", "status", json!({})).await.unwrap();
    for _ in 0..20 {
        if mac.core.plugin_command("fastlane", "status", json!({})).await.unwrap()["active"] == false {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("session still active: {st}");
}

#[tokio::test]
async fn fastlane_mac_requested_session_ends_itself() {
    let (mac, wifi) = start_fast_mac().await;
    let mut p = pair_and_connect(&mac, fast_plugins()).await;

    // Small sends never ask.
    let small = mac.core.plugin_command("fastlane", "prepare", json!({ "peer": PHONE_ID, "bytes": 1000 })).await.unwrap();
    assert_eq!(small["fast"], false);

    let core = mac.core.clone();
    let prep = tokio::spawn(async move {
        core.plugin_command("fastlane", "prepare", json!({ "peer": PHONE_ID, "bytes": 300_000_000u64 })).await.unwrap()
    });
    let req = p.expect("fastlane", "request").await;
    assert_eq!(req.body["bytes"], 300_000_000u64);
    let session: Uuid = req.body["sessionId"].as_str().unwrap().parse().unwrap();
    let mut fast = phone_runs_session(&mac, &mut p, session).await;
    let res = tokio::time::timeout(Duration::from_secs(3), prep).await.unwrap().unwrap();
    assert_eq!(res["fast"], true, "{res}");

    // Nothing to send: the Mac ends its own session, then leaves on its
    // own if the hotspot lingers.
    let end = fast.expect("fastlane", "end").await;
    assert_eq!(end.body["sessionId"], session.to_string());
    wait_until("cycle", || wifi.events().contains(&"cycle".to_string())).await;
    assert!(wifi.events().iter().any(|e| e == "forget DIRECT-cs-1234"));
}

#[tokio::test]
async fn fastlane_request_rejected_falls_back_quickly() {
    let (mac, _wifi) = start_fast_mac().await;
    let mut p = pair_and_connect(&mac, fast_plugins()).await;
    let core = mac.core.clone();
    let prep = tokio::spawn(async move {
        core.plugin_command("fastlane", "prepare", json!({ "peer": PHONE_ID, "bytes": 300_000_000u64 })).await.unwrap()
    });
    let req = p.expect("fastlane", "request").await;
    p.send("fastlane", "reject", json!({ "sessionId": req.body["sessionId"], "reason": "hotspot unsupported" })).await;
    let res = tokio::time::timeout(Duration::from_secs(1), prep).await.unwrap().unwrap();
    assert_eq!(res, json!({ "fast": false, "reason": "hotspot unsupported" }));
}

#[tokio::test]
async fn fastlane_gives_up_when_phone_never_connects() {
    let (mac, wifi) = start_fast_mac().await;
    let mut p = pair_and_connect(&mac, fast_plugins()).await;
    p.send("fastlane", "offer", json!({
        "sessionId": Uuid::new_v4(), "ssid": "DIRECT-lost", "passphrase": "pw", "udpPort": 9, "bytes": 1u64,
    })).await;
    p.expect("fastlane", "accept").await;
    // beacon_for is 3 s in tests; afterwards the Mac restores by itself.
    for _ in 0..100 {
        if wifi.events().contains(&"cycle".to_string()) {
            assert!(wifi.events().iter().any(|e| e == "forget DIRECT-lost"));
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("Mac stayed on the hotspot: {:?}", wifi.events());
}

/// 14:58 on the real phone: the hotspot is already gone and the phone
/// rejects right after our accept. Stop at once, don't retry for 14 s.
#[tokio::test]
async fn fastlane_reject_mid_join_stops_immediately() {
    let (mac, wifi) = start_fast_mac().await;
    wifi.hotspot_missing.store(true, std::sync::atomic::Ordering::SeqCst);
    let mut p = pair_and_connect(&mac, fast_plugins()).await;
    let session = Uuid::new_v4();
    p.send("fastlane", "offer", json!({ "sessionId": session, "ssid": "AndroidShare_1572", "passphrase": "pw", "udpPort": 9 })).await;
    p.expect("fastlane", "accept").await;
    let t0 = Instant::now();
    p.send("fastlane", "reject", json!({ "sessionId": session, "reason": "changed my mind" })).await;
    for _ in 0..40 {
        if mac.core.plugin_command("fastlane", "status", json!({})).await.unwrap()["active"] == false {
            let joins = wifi.events().iter().filter(|e| e.starts_with("join")).count();
            assert_eq!(joins, 1, "no retries after reject: {:?}", wifi.events());
            assert!(wifi.events().iter().any(|e| e == "forget AndroidShare_1572"));
            assert!(t0.elapsed() < Duration::from_millis(1500), "took {:?}", t0.elapsed());
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("session still running after reject: {:?}", wifi.events());
}

/// 15:18 on the real phone: the Mac sent `end` before its own queued 1.6 GB
/// file was even accepted. Queued/offered transfers count as busy.
#[tokio::test]
async fn fastlane_waits_for_queued_transfer_before_end() {
    let (mac, _wifi) = start_fast_mac().await;
    let mut p = pair_and_connect(&mac, fast_plugins()).await;
    let queued = clipsync_lib::core::power::Pending::new(); // a file waiting in the send queue
    let core = mac.core.clone();
    let prep = tokio::spawn(async move {
        core.plugin_command("fastlane", "prepare", json!({ "peer": PHONE_ID, "bytes": 300_000_000u64 })).await.unwrap()
    });
    let req = p.expect("fastlane", "request").await;
    let session: Uuid = req.body["sessionId"].as_str().unwrap().parse().unwrap();
    let mut fast = phone_runs_session(&mac, &mut p, session).await;
    assert_eq!(prep.await.unwrap()["fast"], true);
    // idle_end is 300 ms in tests: well past it, still no `end`.
    fast.expect_none("fastlane", "end", Duration::from_millis(1200)).await;
    drop(queued);
    fast.expect("fastlane", "end").await;
}

/// The user is downloading from the internet: don't pull the network from
/// under it. Big sends go over the normal link; phone offers get
/// `internet-busy`.
#[tokio::test]
async fn fastlane_skips_while_internet_is_busy() {
    let (mac, wifi) = start_fast_mac().await;
    let mut p = pair_and_connect(&mac, fast_plugins()).await;
    let w = wifi.clone();
    let download = tokio::spawn(async move {
        loop {
            w.internet_rx.fetch_add(200_000, std::sync::atomic::Ordering::SeqCst); // ~20 MB/s
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    let res = mac.core.plugin_command("fastlane", "prepare", json!({ "peer": PHONE_ID, "bytes": 300_000_000u64 })).await.unwrap();
    assert_eq!(res, json!({ "fast": false, "reason": "internet-busy" }));
    p.expect_none("fastlane", "request", Duration::from_millis(300)).await;

    let session = Uuid::new_v4();
    p.send("fastlane", "offer", json!({ "sessionId": session, "ssid": "DIRECT-x", "passphrase": "pw", "udpPort": 9 })).await;
    let rej = p.expect("fastlane", "reject").await;
    assert_eq!(rej.body["reason"], "internet-busy");
    assert!(wifi.events().is_empty(), "never touched Wi-Fi: {:?}", wifi.events());
    download.abort();
}

// ---- resume ----

const KEY_A: &str = "0123456789abcdef0123456789abcdef";
const KEY_B: &str = "fedcba9876543210fedcba9876543210";
const KEY_C: &str = "00112233445566778899aabbccddeeff";
const BATCH_KEY: &str = "b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0";

/// Wait until the Mac has noticed the phone's link is gone.
async fn wait_disconnected(mac: &Mac) {
    wait_until("phone disconnected", || !mac.core.devices().iter().any(|d| d.connected)).await;
}

/// Reconnect an already-paired phone and finish the hello exchange.
async fn reconnect(mac: &Mac, key: KeyBytes) -> Phone {
    let mut p = Phone { ws: connect(mac.port, &format!("device={PHONE_ID}")).await, key };
    p.expect("core", "hello").await;
    p.send("core", "hello", json!({ "deviceId": PHONE_ID, "name": "Pixel 8", "platform": "android", "protocol": 1, "plugins": all_plugins() })).await;
    wait_until("phone reconnected", || mac.core.devices().iter().any(|d| d.connected && !d.active_plugins.is_empty())).await;
    p
}

/// Stream `data[from..]` as `stream` (seq from 0), then `done` with the
/// whole file's hash.
async fn send_from(p: &mut Phone, stream: Uuid, data: &[u8], from: usize) {
    for (seq, chunk) in data[from..].chunks(64 * 1024).enumerate() {
        p.send_plain(Plain::Chunk { stream, seq: seq as u32, data: Bytes::copy_from_slice(chunk) }).await;
    }
    p.send("files", "done", json!({ "streamId": stream, "sha256": sha256_hex(data) })).await;
}

async fn wait_for_file(path: &std::path::Path) {
    for _ in 0..300 {
        if path.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{} never appeared", path.display());
}

fn notes(mac: &Mac) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(mac._home.path().join("resume"))
        .map(|d| d.map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

#[tokio::test]
async fn phone_file_resumes_after_a_drop() {
    let mac = start_mac().await;
    let p = pair_and_connect(&mac, all_plugins()).await;
    let key = p.key;
    let mut p = p;
    let data: Vec<u8> = (0..400_000u32).map(|i| (i * 13 % 251) as u8).collect();

    let s1 = Uuid::new_v4();
    p.send("files", "offer", json!({ "streamId": s1, "name": "movie.mp4", "size": data.len(), "mime": "", "resumeKey": KEY_A })).await;
    let acc = p.expect("files", "accept").await;
    assert!(acc.body.get("offset").is_none(), "a fresh file starts at 0: {}", acc.body);
    for seq in 0..2u32 {
        let from = seq as usize * 65536;
        p.send_plain(Plain::Chunk { stream: s1, seq, data: Bytes::copy_from_slice(&data[from..from + 65536]) }).await;
    }
    // Let the Mac write both chunks before the link dies.
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(p);
    wait_disconnected(&mac).await;
    assert!(mac.downloads.path().join("movie.mp4.part").exists(), "the partial is kept after a drop");
    assert_eq!(notes(&mac).len(), 1, "one note for it");

    let mut p = reconnect(&mac, key).await;
    let s2 = Uuid::new_v4();
    p.send("files", "offer", json!({ "streamId": s2, "name": "movie.mp4", "size": data.len(), "mime": "", "resumeKey": KEY_A })).await;
    let acc = p.expect("files", "accept").await;
    assert_eq!(acc.body["offset"], 131072, "continues after the two chunks it has");
    send_from(&mut p, s2, &data, 131072).await;

    let dest = mac.downloads.path().join("movie.mp4");
    wait_for_file(&dest).await;
    assert_eq!(std::fs::read(&dest).unwrap(), data);
    assert_eq!(dir_names(mac.downloads.path()), vec!["movie.mp4"], "no .part left");
    assert!(notes(&mac).is_empty(), "note gone once the file is complete");
}

#[tokio::test]
async fn a_cancelled_partial_is_not_kept() {
    let mac = start_mac().await;
    let mut p = pair_and_connect(&mac, all_plugins()).await;
    let data = vec![9u8; 200_000];
    let s1 = Uuid::new_v4();
    p.send("files", "offer", json!({ "streamId": s1, "name": "a.bin", "size": data.len(), "mime": "", "resumeKey": KEY_A })).await;
    p.expect("files", "accept").await;
    p.send_plain(Plain::Chunk { stream: s1, seq: 0, data: Bytes::copy_from_slice(&data[..65536]) }).await;
    p.send("files", "cancel", json!({ "streamId": s1, "reason": "cancelled" })).await;
    wait_until("partial removed", || std::fs::read_dir(mac.downloads.path()).unwrap().count() == 0).await;
    assert!(notes(&mac).is_empty());

    let s2 = Uuid::new_v4();
    p.send("files", "offer", json!({ "streamId": s2, "name": "a.bin", "size": data.len(), "mime": "", "resumeKey": KEY_A })).await;
    let acc = p.expect("files", "accept").await;
    assert!(acc.body.get("offset").is_none(), "nothing to continue: {}", acc.body);
}

#[tokio::test]
async fn an_offset_needs_a_resume_key_and_a_matching_size() {
    let mac = start_mac().await;
    let p = pair_and_connect(&mac, all_plugins()).await;
    let key = p.key;
    let mut p = p;
    let s1 = Uuid::new_v4();
    p.send("files", "offer", json!({ "streamId": s1, "name": "a.bin", "size": 200_000, "mime": "", "resumeKey": KEY_A })).await;
    p.expect("files", "accept").await;
    p.send_plain(Plain::Chunk { stream: s1, seq: 0, data: Bytes::from(vec![1u8; 65536]) }).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(p);
    wait_disconnected(&mac).await;
    let mut p = reconnect(&mac, key).await;
    // Same key, different size: the file changed, start over.
    let s2 = Uuid::new_v4();
    p.send("files", "offer", json!({ "streamId": s2, "name": "a.bin", "size": 300_000, "mime": "", "resumeKey": KEY_A })).await;
    let acc = p.expect("files", "accept").await;
    assert!(acc.body.get("offset").is_none(), "{}", acc.body);
    let names = dir_names(mac.downloads.path());
    assert_eq!(names, vec!["a.bin.part"], "the stale partial was replaced, not left next to the new one: {names:?}");
}

#[tokio::test]
async fn a_folder_sent_again_skips_what_arrived_and_resumes_the_rest() {
    let mac = start_mac().await;
    let p = pair_and_connect(&mac, all_plugins()).await;
    let key = p.key;
    let mut p = p;
    let a = b"first file".to_vec();
    let b: Vec<u8> = (0..300_000u32).map(|i| (i % 241) as u8).collect();
    let c = b"third".to_vec();
    let total = a.len() + b.len() + c.len();
    let batch = |id: Uuid| json!({ "id": id, "name": "Photos", "files": 3, "bytes": total, "key": BATCH_KEY });

    // First try: a arrives, b drops halfway.
    let id1 = Uuid::new_v4();
    let s = Uuid::new_v4();
    p.send("files", "offer", json!({ "streamId": s, "name": "a.jpg", "size": a.len(), "mime": "", "path": "Photos/a.jpg", "batch": batch(id1), "resumeKey": KEY_A })).await;
    p.expect("files", "accept").await;
    send_from(&mut p, s, &a, 0).await;
    wait_for_file(&mac.downloads.path().join("Photos/a.jpg")).await;
    let s = Uuid::new_v4();
    p.send("files", "offer", json!({ "streamId": s, "name": "b.jpg", "size": b.len(), "mime": "", "path": "Photos/b.jpg", "batch": batch(id1), "resumeKey": KEY_B })).await;
    p.expect("files", "accept").await;
    p.send_plain(Plain::Chunk { stream: s, seq: 0, data: Bytes::copy_from_slice(&b[..65536]) }).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(p);
    wait_disconnected(&mac).await;

    // Sent again later: new batch id, same key.
    let mut p = reconnect(&mac, key).await;
    let id2 = Uuid::new_v4();
    let s = Uuid::new_v4();
    p.send("files", "offer", json!({ "streamId": s, "name": "a.jpg", "size": a.len(), "mime": "", "path": "Photos/a.jpg", "batch": batch(id2), "resumeKey": KEY_A })).await;
    let acc = p.expect("files", "accept").await;
    assert_eq!(acc.body["offset"], a.len(), "a is already here");
    p.send("files", "done", json!({ "streamId": s, "sha256": sha256_hex(&a) })).await;

    let s = Uuid::new_v4();
    p.send("files", "offer", json!({ "streamId": s, "name": "b.jpg", "size": b.len(), "mime": "", "path": "Photos/b.jpg", "batch": batch(id2), "resumeKey": KEY_B })).await;
    let acc = p.expect("files", "accept").await;
    assert_eq!(acc.body["offset"], 65536, "b continues");
    send_from(&mut p, s, &b, 65536).await;

    let s = Uuid::new_v4();
    p.send("files", "offer", json!({ "streamId": s, "name": "c.txt", "size": c.len(), "mime": "", "path": "Photos/c.txt", "batch": batch(id2), "resumeKey": KEY_C })).await;
    let acc = p.expect("files", "accept").await;
    assert!(acc.body.get("offset").is_none());
    send_from(&mut p, s, &c, 0).await;

    let rec = transfer_record(&mac, id2, |r| r["ok"] == true).await;
    assert_eq!((rec["filesDone"].as_u64(), rec["bytes"].as_u64()), (Some(3), Some(total as u64)));
    let root = mac.downloads.path().join("Photos");
    assert_eq!(dir_names(mac.downloads.path()), vec!["Photos/", "Photos/a.jpg", "Photos/b.jpg", "Photos/c.txt"], "same folder, no \"Photos (1)\"");
    assert_eq!(std::fs::read(root.join("a.jpg")).unwrap(), a);
    assert_eq!(std::fs::read(root.join("b.jpg")).unwrap(), b);
    assert_eq!(std::fs::read(root.join("c.txt")).unwrap(), c);
    assert!(notes(&mac).is_empty(), "everything arrived: no notes left: {:?}", notes(&mac));
}

#[tokio::test]
async fn mac_continues_from_the_phones_offset() {
    let mac = start_mac().await;
    let mut p = pair_and_connect(&mac, all_plugins()).await;
    let src = tempfile::tempdir().unwrap();
    let path = src.path().join("video.mov");
    let data: Vec<u8> = (0..500_000u32).map(|i| (i * 31 % 253) as u8).collect();
    std::fs::write(&path, &data).unwrap();
    mac.core.plugin_command("files", "send", json!({ "path": path })).await.unwrap();

    let offer = p.expect("files", "offer").await;
    let key = offer.body["resumeKey"].as_str().expect("offers carry a resumeKey").to_owned();
    assert_eq!(key.len(), 32);
    let stream: Uuid = offer.body["streamId"].as_str().unwrap().parse().unwrap();
    let have = 200_000usize; // not a chunk boundary on purpose
    p.send("files", "accept", json!({ "streamId": stream, "offset": have })).await;
    let mut got = data[..have].to_vec();
    let mut next = 0;
    loop {
        match p.recv().await {
            Plain::Chunk { stream: s, seq, data: d } if s == stream => {
                assert_eq!(seq, next, "seq starts at 0 after an offset");
                next += 1;
                got.extend_from_slice(&d);
            }
            Plain::Envelope(e) if e.ns == "files" && e.ty == "done" => {
                assert_eq!(e.body["sha256"], sha256_hex(&data), "done carries the whole file's hash");
                break;
            }
            _ => {}
        }
    }
    assert_eq!(got, data);
}

#[tokio::test]
async fn mac_retries_after_a_drop_and_resumes() {
    let mac = start_mac().await;
    let p = pair_and_connect(&mac, all_plugins()).await;
    let pkey = p.key;
    let mut p = p;
    let src = tempfile::tempdir().unwrap();
    let path = src.path().join("big.bin");
    let data: Vec<u8> = (0..24_000_000u32).map(|i| (i % 249) as u8).collect();
    std::fs::write(&path, &data).unwrap();
    let r = mac.core.plugin_command("files", "send", json!({ "path": path })).await.unwrap();
    let job: Uuid = r["queued"][0]["streamId"].as_str().unwrap().parse().unwrap();

    let offer = p.expect("files", "offer").await;
    let rkey = offer.body["resumeKey"].as_str().unwrap().to_owned();
    let s1: Uuid = offer.body["streamId"].as_str().unwrap().parse().unwrap();
    p.send("files", "accept", json!({ "streamId": s1 })).await;
    let mut got = Vec::new();
    while got.len() < 10 * 65536 {
        if let Plain::Chunk { stream, data: d, .. } = p.recv().await {
            assert_eq!(stream, s1);
            got.extend_from_slice(&d);
        }
    }
    drop(p); // link dies mid-file
    wait_disconnected(&mac).await;

    let mut p = reconnect(&mac, pkey).await;
    let offer = p.expect("files", "offer").await;
    assert_eq!(offer.body["resumeKey"], rkey.as_str(), "same file, same key");
    let s2: Uuid = offer.body["streamId"].as_str().unwrap().parse().unwrap();
    assert_ne!(s2, s1, "a retry is a new stream");
    p.send("files", "accept", json!({ "streamId": s2, "offset": got.len() })).await;
    loop {
        match p.recv().await {
            Plain::Chunk { stream, data: d, .. } if stream == s2 => got.extend_from_slice(&d),
            Plain::Envelope(e) if e.ns == "files" && e.ty == "done" => {
                assert_eq!(e.body["sha256"], sha256_hex(&data));
                break;
            }
            _ => {}
        }
    }
    assert_eq!(got.len(), data.len());
    assert!(got == data);
    let rec = transfer_record(&mac, job, |r| r["ok"] == true).await;
    assert_eq!(rec["direction"], "out");
}

#[tokio::test]
async fn a_folder_from_the_mac_carries_a_stable_batch_key() {
    let mac = start_mac().await;
    let mut p = pair_and_connect(&mac, all_plugins()).await;
    let src = tempfile::tempdir().unwrap();
    let root = src.path().join("Trip");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.txt"), b"a").unwrap();
    std::fs::write(root.join("b.txt"), b"b").unwrap();
    let mut keys = Vec::new();
    for _ in 0..2 {
        mac.core.plugin_command("files", "send", json!({ "paths": [&root] })).await.unwrap();
        let (o1, _) = receive_offered_file(&mut p).await;
        let (o2, _) = receive_offered_file(&mut p).await;
        assert_eq!(o1["batch"]["key"], o2["batch"]["key"]);
        assert_ne!(o1["resumeKey"], o2["resumeKey"]);
        keys.push(o1["batch"]["key"].as_str().unwrap().to_owned());
    }
    assert_eq!(keys[0], keys[1], "sending the same folder again gives the same key");
}
