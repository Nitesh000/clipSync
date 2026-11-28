//! `files` v1: offer → accept/reject → 64 KB chunks → done(sha256).
//!
//! One active outgoing stream per peer (later sends queue behind it).
//! Incoming files are written to `<download dir>/<name>.part`, verified,
//! then renamed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use bytes::Bytes;
use serde_json::{json, Value};
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::core::crypto::Sha256;
use crate::core::power::Activity;
use crate::core::identity::downloads_dir;
use crate::plugin::{Notice, PeerRef, Plugin, PluginHost};

pub const ID: &str = "files";
pub const CHUNK: usize = 64 * 1024;
/// Disk reads are 1 MB (16 chunks): fewer syscalls and thread hops.
const READ_BLOCK: usize = 16 * CHUNK;
/// Blocks read ahead of the network (8 MB).
const READ_AHEAD: usize = 8;
const ACCEPT_TIMEOUT: Duration = Duration::from_secs(120);
const PROGRESS_EVERY: Duration = Duration::from_millis(250);

struct Incoming {
    peer: PeerRef,
    name: String,
    size: u64,
    part: PathBuf,
    file: BufWriter<tokio::fs::File>,
    hasher: Sha256,
    _awake: Activity,
    started: Instant,
    next_seq: u32,
    received: u64,
    last_progress: Instant,
}

struct OutgoingCtl {
    peer_id: String,
    peer_conn: u64,
    accept: Option<oneshot::Sender<Result<(), String>>>,
    cancel: Arc<AtomicBool>,
}

struct Job {
    peer_id: String,
    path: PathBuf,
    stream: Uuid,
    /// Counts as busy (keeps a fast link up) from enqueue to done.
    _pending: crate::core::power::Pending,
}

#[derive(Default)]
struct Shared {
    host: Mutex<Option<Arc<dyn PluginHost>>>,
    /// tokio Mutex: held across file writes.
    incoming: tokio::sync::Mutex<HashMap<Uuid, Incoming>>,
    outgoing: Mutex<HashMap<Uuid, OutgoingCtl>>,
    queues: Mutex<HashMap<String, mpsc::UnboundedSender<Job>>>,
    /// Latest state of recent transfers, so a Transfers window opened
    /// mid-transfer (e.g. from a notification) shows them too.
    recent: Mutex<Vec<(Uuid, Value)>>,
}

impl Shared {
    fn host(&self) -> Option<Arc<dyn PluginHost>> {
        self.host.lock().unwrap().clone()
    }

    /// Merge `patch` into the stream's record; returns the full record.
    fn remember(&self, stream: Uuid, patch: Value) -> Value {
        const KEEP: usize = 30;
        let mut recent = self.recent.lock().unwrap();
        let idx = match recent.iter().position(|(id, _)| *id == stream) {
            Some(i) => i,
            None => {
                recent.push((stream, json!({ "streamId": stream, "startedAt": crate::core::frame::now_ms() })));
                if recent.len() > KEEP {
                    recent.remove(0);
                }
                recent.len() - 1
            }
        };
        let rec = &mut recent[idx].1;
        if let (Some(r), Value::Object(p)) = (rec.as_object_mut(), patch) {
            r.extend(p);
        }
        rec.clone()
    }

    fn progress(&self, stream: Uuid, dir: &str, name: &str, peer: &PeerRef, bytes: u64, total: u64) {
        let rec = self.remember(stream, json!({
            "direction": dir, "name": name, "peer": peer.name, "bytes": bytes, "total": total,
        }));
        if let Some(h) = self.host() {
            h.emit(ID, "progress", rec);
        }
    }

    fn finished(&self, stream: Uuid, dir: &str, name: &str, ok: bool, detail: Value) {
        let rec = self.remember(stream, json!({
            "direction": dir, "name": name, "ok": ok, "detail": detail, "finishedAt": crate::core::frame::now_ms(),
        }));
        if let Some(h) = self.host() {
            h.emit(ID, "finished", rec);
        }
    }
}

#[derive(Default)]
pub struct FilesPlugin {
    shared: Arc<Shared>,
}

impl FilesPlugin {
    pub fn new() -> Self {
        Self::default()
    }
}

// -- helpers -------------------------------------------------------------------

/// Keep only a plain file name: no directories, no leading dots, no control chars.
/// A peer's `reject` reason (wire value), in words.
fn refused_text(peer: &str, reason: &str) -> String {
    match reason {
        "declined" => format!("{peer} declined the file."),
        "busy" => format!("{peer} is receiving another file. Try again in a moment."),
        "timed out" => format!("{peer} didn’t answer in time."),
        r if r.contains("write") || r.contains("space") => format!("{peer} couldn’t save the file. Its storage may be full."),
        r => format!("{peer} couldn’t take the file ({r})."),
    }
}

/// Why an incoming file failed (our local reason), in words.
fn incoming_failure_text(peer: &str, reason: &str) -> String {
    match reason {
        "checksum mismatch" => "It was damaged on the way and was discarded. Send it again.".into(),
        "incomplete transfer" => "The transfer ended early. Send it again.".into(),
        "write failed" | "rename failed" => "It couldn’t be saved. Check that the download folder exists and has free space.".into(),
        "cancelled by sender" => format!("{peer} cancelled it."),
        "cancelled" => "You cancelled it.".into(),
        r => format!("Something went wrong ({r})."),
    }
}

/// The peer's current connection, waiting briefly through a reconnect.
async fn wait_for_peer(host: &dyn PluginHost, id: &str, wait: Duration) -> Option<PeerRef> {
    let deadline = Instant::now() + wait;
    loop {
        if let Some(p) = host.peers(ID).into_iter().find(|p| p.id == id) {
            return Some(p);
        }
        if Instant::now() > deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

pub fn sanitize_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base.chars().filter(|c| !c.is_control() && *c != ':').collect();
    let cleaned = cleaned.trim().trim_start_matches('.').trim();
    let mut out: String = cleaned.chars().take(200).collect();
    if out.is_empty() {
        out = "file".into();
    }
    out
}

/// `name.ext`, `name (1).ext`, `name (2).ext`, …
pub fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let p = Path::new(name);
    let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| name.into());
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (1..)
        .map(|i| dir.join(format!("{stem} ({i}){ext}")))
        .find(|c| !c.exists())
        .expect("unbounded")
}

fn guess_mime(path: &Path) -> &'static str {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "txt" | "md" | "log" => "text/plain",
        "json" => "application/json",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "apk" => "application/vnd.android.package-archive",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "html" | "htm" => "text/html",
        "csv" => "text/csv",
        _ => "application/octet-stream",
    }
}

fn stream_id(body: &Value) -> Option<Uuid> {
    body.get("streamId").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok())
}

// -- sending -------------------------------------------------------------------

/// Read `file` in 1 MB blocks, hashing as we go. Returns the hex SHA-256.
fn read_blocks(mut file: std::fs::File, tx: mpsc::Sender<std::io::Result<Bytes>>, cancel: Arc<AtomicBool>) -> String {
    use std::io::Read;
    let mut hasher = Sha256::new();
    loop {
        if cancel.load(Ordering::SeqCst) {
            break;
        }
        let mut buf = vec![0u8; READ_BLOCK];
        let mut n = 0;
        while n < buf.len() {
            match file.read(&mut buf[n..]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => {
                    let _ = tx.blocking_send(Err(e));
                    return String::new();
                }
            }
        }
        if n == 0 {
            break;
        }
        buf.truncate(n);
        hasher.update(&buf);
        if tx.blocking_send(Ok(Bytes::from(buf))).is_err() {
            break;
        }
    }
    hasher.finish_hex()
}

impl Shared {
    fn enqueue(self: &Arc<Self>, peer_id: &str, path: PathBuf) -> Uuid {
        let stream = Uuid::new_v4();
        let job = Job { peer_id: peer_id.to_owned(), path, stream, _pending: crate::core::power::Pending::new() };
        let mut queues = self.queues.lock().unwrap();
        let job = match queues.get(peer_id) {
            Some(tx) => match tx.send(job) {
                Ok(()) => return stream,
                Err(e) => e.0,
            },
            None => job,
        };
        let (tx, rx) = mpsc::unbounded_channel();
        tx.send(job).expect("fresh channel");
        queues.insert(peer_id.to_owned(), tx);
        tokio::spawn(self.clone().send_worker(peer_id.to_owned(), rx));
        stream
    }

    async fn send_worker(self: Arc<Self>, peer_id: String, mut rx: mpsc::UnboundedReceiver<Job>) {
        loop {
            // Exit when idle so finished peers don't keep a task around.
            let job = match tokio::time::timeout(Duration::from_secs(30), rx.recv()).await {
                Ok(Some(job)) => job,
                Ok(None) => break,
                Err(_) => {
                    let mut q = self.queues.lock().unwrap();
                    if rx.is_empty() {
                        q.remove(&peer_id);
                        break;
                    }
                    continue;
                }
            };
            let name = sanitize_name(&job.path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default());
            let res = self.send_one(&job).await;
            self.outgoing.lock().unwrap().remove(&job.stream);
            match res {
                Ok(peer) => {
                    self.finished(job.stream, "out", &name, true, json!({ "peer": peer.name }));
                    if let Some(h) = self.host() {
                        h.notify(Notice { title: format!("Sent to {}", peer.name), body: name.clone(), reveal: None, ..Default::default() });
                    }
                }
                Err(e) => {
                    tracing::info!(stream = %job.stream, "send failed: {e:#}");
                    self.finished(job.stream, "out", &name, false, json!({ "error": format!("{e:#}") }));
                    if let Some(h) = self.host() {
                        h.notify(Notice { title: "File not sent".into(), body: format!("{name}. {e:#}"), reveal: None, ..Default::default() });
                    }
                }
            }
        }
    }

    async fn send_one(&self, job: &Job) -> Result<PeerRef> {
        let host = self.host().ok_or_else(|| anyhow!("files plugin is disabled"))?;
        // Big file: ask fastlane for a direct link first. It answers at once
        // when it's off or not negotiated with this phone.
        let size_hint = std::fs::metadata(&job.path).map(|m| m.len()).unwrap_or(0);
        if size_hint >= crate::plugins::fastlane::THRESHOLD {
            match host.call_plugin("fastlane", "prepare", json!({ "peer": job.peer_id, "bytes": size_hint })).await {
                Ok(v) => tracing::info!(stream = %job.stream, fast = %v["fast"], reason = %v["reason"], "fast transfer"),
                Err(e) => tracing::debug!(stream = %job.stream, "fast transfer not used: {e:#}"),
            }
        }
        // Resolve now, not at enqueue time: the peer may have reconnected
        // (it does, when the link switches networks).
        let peer = wait_for_peer(&*host, &job.peer_id, Duration::from_secs(15))
            .await
            .ok_or_else(|| anyhow!("The device isn’t connected."))?;
        let file = std::fs::File::open(&job.path).with_context(|| format!("opening {}", job.path.display()))?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            bail!("Only files can be sent, not folders.");
        }
        let size = meta.len();
        let name = sanitize_name(&job.path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default());

        let (accept_tx, accept_rx) = oneshot::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        self.outgoing.lock().unwrap().insert(
            job.stream,
            OutgoingCtl { peer_id: peer.id.clone(), peer_conn: peer.conn, accept: Some(accept_tx), cancel: cancel.clone() },
        );
        host.send(&peer, ID, "offer", json!({
            "streamId": job.stream, "name": name, "size": size, "mime": guess_mime(&job.path),
        }))
        .await?;

        match tokio::time::timeout(ACCEPT_TIMEOUT, accept_rx).await {
            Err(_) => {
                let _ = host.send(&peer, ID, "cancel", json!({ "streamId": job.stream })).await;
                bail!("{} didn’t respond.", peer.name)
            }
            Ok(Err(_)) => bail!("Cancelled."),
            Ok(Ok(Err(reason))) => bail!("{}", refused_text(&peer.name, &reason)),
            Ok(Ok(Ok(()))) => {}
        }

        // Pipeline: [reader thread: disk + SHA-256] → [this task: seal] →
        // [connection task: socket]. Each stage runs on its own core.
        let (blocks_tx, mut blocks) = mpsc::channel::<std::io::Result<Bytes>>(READ_AHEAD);
        let reader_cancel = cancel.clone();
        let reader = tokio::task::spawn_blocking(move || read_blocks(file, blocks_tx, reader_cancel));

        let _awake = Activity::begin("Sending a file");
        let started = Instant::now();
        tracing::info!(stream = %job.stream, peer = %peer.name, bytes = size, "sending file");
        let mut seq: u32 = 0;
        let mut sent: u64 = 0;
        let mut last = Instant::now();
        self.progress(job.stream, "out", &name, &peer, 0, size);
        if size >= 20_000_000 {
            host.notify(Notice {
                title: format!("Sending to {}", peer.name),
                body: format!("{name} ({}). Click to see progress.", human_size(size)),
                open_transfers: true,
                ..Default::default()
            });
        }
        while let Some(block) = blocks.recv().await {
            let block = block.context("reading file")?;
            for off in (0..block.len()).step_by(CHUNK) {
                if cancel.load(Ordering::SeqCst) {
                    bail!("cancelled");
                }
                let chunk = block.slice(off..(off + CHUNK).min(block.len()));
                let n = chunk.len() as u64;
                // Awaits room in the peer's bounded send queue (backpressure).
                host.send_chunk(&peer, job.stream, seq, chunk).await?;
                seq = seq.checked_add(1).ok_or_else(|| anyhow!("file too large"))?;
                sent += n;
            }
            if last.elapsed() >= PROGRESS_EVERY {
                last = Instant::now();
                self.progress(job.stream, "out", &name, &peer, sent, size);
            }
        }
        let digest = reader.await.context("reader thread")?;
        if sent != size {
            let _ = host.send(&peer, ID, "cancel", json!({ "streamId": job.stream })).await;
            bail!("The file changed while it was being sent. Try again.");
        }
        host.send(&peer, ID, "done", json!({ "streamId": job.stream, "sha256": digest })).await?;
        let secs = started.elapsed().as_secs_f64();
        tracing::info!(
            stream = %job.stream, peer = %peer.name, bytes = size, secs = format!("{secs:.2}"),
            mb_per_s = format!("{:.1}", size as f64 / secs.max(1e-6) / 1e6),
            "file sent (queued to socket; peer verifies sha256)"
        );
        self.progress(job.stream, "out", &name, &peer, sent, size);
        Ok(peer)
    }

    fn cancel_outgoing(&self, pred: impl Fn(&Uuid, &OutgoingCtl) -> bool) {
        let mut out = self.outgoing.lock().unwrap();
        for (id, ctl) in out.iter_mut() {
            if pred(id, ctl) {
                ctl.cancel.store(true, Ordering::SeqCst);
                if let Some(tx) = ctl.accept.take() {
                    let _ = tx.send(Err("cancelled".into()));
                }
            }
        }
    }
}

// -- receiving -----------------------------------------------------------------

impl Shared {
    async fn on_offer(self: &Arc<Self>, peer: &PeerRef, body: &Value) {
        let Some(host) = self.host() else { return };
        let Some(stream) = stream_id(body) else { return };
        let name = sanitize_name(body.get("name").and_then(Value::as_str).unwrap_or("file"));
        let Some(size) = body.get("size").and_then(Value::as_u64) else {
            let _ = host.send(peer, ID, "reject", json!({ "streamId": stream, "reason": "missing size" })).await;
            return;
        };
        // A half-received file from an older connection of this peer is dead:
        // the phone re-offers after reconnecting, so don't answer "busy".
        let (pid, pconn) = (peer.id.clone(), peer.conn);
        self.drop_incoming(move |i| i.peer.id == pid && i.peer.conn != pconn).await;
        {
            let incoming = self.incoming.lock().await;
            if incoming.contains_key(&stream) || incoming.values().any(|i| i.peer.id == peer.id) {
                tracing::info!(stream = %stream, peer = %peer.name, "rejecting offer: busy");
                drop(incoming);
                let _ = host.send(peer, ID, "reject", json!({ "streamId": stream, "reason": "busy" })).await;
                return;
            }
        }

        let cfg = host.config();
        let this = self.clone();
        let peer = peer.clone();
        // Asking the user can take a while; don't block the dispatcher.
        let pending = crate::core::power::Pending::new();
        tokio::spawn(async move {
            let _pending = pending;
            let ok = cfg.files_auto_accept
                || host
                    .confirm("Receive file?", &format!("{} wants to send “{name}” ({}).", peer.name, human_size(size)))
                    .await;
            if !ok {
                let _ = host.send(&peer, ID, "reject", json!({ "streamId": stream, "reason": "declined" })).await;
                return;
            }
            let dir = cfg.download_dir.unwrap_or_else(downloads_dir);
            match this.open_part(&dir, &name).await {
                Ok((part, file)) => {
                    this.incoming.lock().await.insert(stream, Incoming {
                        peer: peer.clone(), name: name.clone(), size, part, file,
                        hasher: Sha256::new(), _awake: Activity::begin("Receiving a file"), started: Instant::now(), next_seq: 0, received: 0, last_progress: Instant::now(),
                    });
                    this.progress(stream, "in", &name, &peer, 0, size);
                    tracing::info!(stream = %stream, peer = %peer.name, bytes = size, "receiving file");
                    if size >= 20_000_000 {
                        host.notify(Notice {
                            title: format!("Receiving from {}", peer.name),
                            body: format!("{name} ({}). Click to see progress.", human_size(size)),
                            open_transfers: true,
                            ..Default::default()
                        });
                    }
                    let _ = host.send(&peer, ID, "accept", json!({ "streamId": stream })).await;
                }
                Err(e) => {
                    tracing::warn!("can't create download file: {e:#}");
                    let _ = host.send(&peer, ID, "reject", json!({ "streamId": stream, "reason": "cannot write file" })).await;
                }
            }
        });
    }

    async fn open_part(&self, dir: &Path, name: &str) -> Result<(PathBuf, BufWriter<tokio::fs::File>)> {
        tokio::fs::create_dir_all(dir).await?;
        let part = unique_path(dir, &format!("{name}.part"));
        let f = tokio::fs::OpenOptions::new().write(true).create_new(true).open(&part).await?;
        Ok((part, BufWriter::with_capacity(1 << 20, f)))
    }

    async fn on_chunk(&self, peer: &PeerRef, stream: Uuid, seq: u32, data: Bytes) {
        let mut map = self.incoming.lock().await;
        let Some(inc) = map.get_mut(&stream) else { return };
        if inc.peer.id != peer.id {
            return;
        }
        let err = if seq != inc.next_seq {
            Some("out-of-order chunk")
        } else if inc.received + data.len() as u64 > inc.size {
            Some("more data than offered")
        } else if inc.file.write_all(&data).await.is_err() {
            Some("write failed")
        } else {
            None
        };
        if let Some(reason) = err {
            let inc = map.remove(&stream).expect("present");
            drop(map);
            self.abort_incoming(stream, inc, reason, true).await;
            return;
        }
        inc.hasher.update(&data);
        inc.next_seq += 1;
        inc.received += data.len() as u64;
        if inc.last_progress.elapsed() >= PROGRESS_EVERY {
            inc.last_progress = Instant::now();
            let (name, peer, received, size) = (inc.name.clone(), inc.peer.clone(), inc.received, inc.size);
            drop(map);
            self.progress(stream, "in", &name, &peer, received, size);
        }
    }

    async fn on_done(&self, peer: &PeerRef, body: &Value) {
        let Some(stream) = stream_id(body) else { return };
        let Some(mut inc) = self.incoming.lock().await.remove(&stream) else { return };
        if inc.peer.id != peer.id {
            self.incoming.lock().await.insert(stream, inc);
            return;
        }
        let expected = body.get("sha256").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
        let actual = std::mem::take(&mut inc.hasher).finish_hex();
        if inc.received != inc.size {
            return self.abort_incoming(stream, inc, "incomplete transfer", true).await;
        }
        if expected != actual {
            return self.abort_incoming(stream, inc, "checksum mismatch", true).await;
        }
        if let Err(e) = inc.file.flush().await {
            tracing::warn!("flush failed: {e}");
            return self.abort_incoming(stream, inc, "write failed", true).await;
        }
        let _ = inc.file.get_ref().sync_all().await;
        let dir = inc.part.parent().map(Path::to_path_buf).unwrap_or_else(downloads_dir);
        let dest = unique_path(&dir, &inc.name);
        if let Err(e) = tokio::fs::rename(&inc.part, &dest).await {
            tracing::warn!("rename failed: {e}");
            return self.abort_incoming(stream, inc, "rename failed", false).await;
        }
        let secs = inc.started.elapsed().as_secs_f64();
        tracing::info!(
            stream = %stream, peer = %inc.peer.name, bytes = inc.size, secs = format!("{secs:.2}"),
            mb_per_s = format!("{:.1}", inc.size as f64 / secs.max(1e-6) / 1e6),
            "file received"
        );
        self.progress(stream, "in", &inc.name, &inc.peer, inc.size, inc.size);
        self.finished(stream, "in", &inc.name, true, json!({ "path": dest, "peer": inc.peer.name }));
        if let Some(h) = self.host() {
            h.notify(Notice {
                title: format!("Received from {}", inc.peer.name),
                body: format!("{} ({})", inc.name, human_size(inc.size)),
                reveal: Some(dest),
                ..Default::default()
            });
        }
    }

    async fn abort_incoming(&self, stream: Uuid, inc: Incoming, reason: &str, tell_peer: bool) {
        drop(inc.file);
        let _ = tokio::fs::remove_file(&inc.part).await;
        tracing::info!(stream = %stream, "incoming transfer aborted: {reason}");
        self.finished(stream, "in", &inc.name, false, json!({ "error": reason }));
        if let Some(h) = self.host() {
            if tell_peer {
                let _ = h.send(&inc.peer, ID, "cancel", json!({ "streamId": stream, "reason": reason })).await;
            }
            h.notify(Notice { title: "File not received".into(), body: format!("{}. {}", inc.name, incoming_failure_text(&inc.peer.name, reason)), reveal: None, ..Default::default() });
        }
    }

    async fn drop_incoming(&self, pred: impl Fn(&Incoming) -> bool) {
        let dropped: Vec<(Uuid, Incoming)> = {
            let mut map = self.incoming.lock().await;
            let ids: Vec<Uuid> = map.iter().filter(|(_, i)| pred(i)).map(|(k, _)| *k).collect();
            ids.into_iter().filter_map(|id| map.remove(&id).map(|i| (id, i))).collect()
        };
        for (id, inc) in dropped {
            tracing::info!(stream = %id, peer = %inc.peer.name, received = inc.received, of = inc.size,
                "incoming transfer dropped (connection gone or plugin stopped); partial file deleted");
            drop(inc.file);
            let _ = tokio::fs::remove_file(&inc.part).await;
            self.finished(id, "in", &inc.name, false, json!({ "error": "cancelled" }));
        }
    }
}

pub fn human_size(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

// -- plugin --------------------------------------------------------------------

#[async_trait]
impl Plugin for FilesPlugin {
    fn id(&self) -> &str {
        ID
    }
    fn version(&self) -> u32 {
        1
    }
    fn title(&self) -> &str {
        "Files"
    }
    fn description(&self) -> &str {
        "Send files in both directions at the full speed of your network, verified end to end. Received files are saved to the folder below."
    }

    async fn on_attach(&self, host: Arc<dyn PluginHost>) {
        *self.shared.host.lock().unwrap() = Some(host);
    }

    async fn on_detach(&self) {
        self.shared.cancel_outgoing(|_, _| true);
        self.shared.drop_incoming(|_| true).await;
        self.shared.queues.lock().unwrap().clear();
        *self.shared.host.lock().unwrap() = None;
    }

    async fn on_peer_disconnected(&self, peer: &PeerRef) {
        let (id, conn) = (peer.id.clone(), peer.conn);
        self.shared.cancel_outgoing(|_, c| c.peer_id == id && c.peer_conn == conn);
        self.shared.drop_incoming(|i| i.peer.id == peer.id && i.peer.conn == peer.conn).await;
    }

    async fn on_message(&self, peer: &PeerRef, ty: &str, body: Value) {
        match ty {
            "offer" => self.shared.on_offer(peer, &body).await,
            "done" => self.shared.on_done(peer, &body).await,
            "accept" | "reject" => {
                let Some(stream) = stream_id(&body) else { return };
                tracing::info!(stream = %stream, peer = %peer.name, reason = ?body.get("reason"), "peer sent files.{ty}");
                let tx = self
                    .shared
                    .outgoing
                    .lock()
                    .unwrap()
                    .get_mut(&stream)
                    .filter(|c| c.peer_id == peer.id)
                    .and_then(|c| c.accept.take());
                if let Some(tx) = tx {
                    let res = if ty == "accept" {
                        Ok(())
                    } else {
                        Err(body.get("reason").and_then(Value::as_str).unwrap_or("rejected").to_owned())
                    };
                    let _ = tx.send(res);
                }
            }
            "cancel" => {
                let Some(stream) = stream_id(&body) else { return };
                tracing::info!(stream = %stream, peer = %peer.name, reason = ?body.get("reason"), "peer sent files.cancel");
                let pid = peer.id.clone();
                self.shared.cancel_outgoing(|id, c| *id == stream && c.peer_id == pid);
                let inc = {
                    let mut map = self.shared.incoming.lock().await;
                    match map.get(&stream) {
                        Some(i) if i.peer.id == peer.id => map.remove(&stream),
                        _ => None,
                    }
                };
                if let Some(inc) = inc {
                    self.shared.abort_incoming(stream, inc, "cancelled by sender", false).await;
                }
            }
            other => tracing::debug!(peer = %peer.id, "ignoring files.{other}"),
        }
    }

    async fn on_chunk(&self, peer: &PeerRef, stream: Uuid, seq: u32, data: Bytes) {
        self.shared.on_chunk(peer, stream, seq, data).await;
    }

    /// `send {path, peer?}`: queue a file for one peer (by id or name) or, if
    /// `peer` is omitted, for every connected peer.
    /// `cancel {streamId}`: stop an outgoing or incoming transfer.
    async fn command(&self, cmd: &str, args: Value) -> Result<Value> {
        let host = self.shared.host().ok_or_else(|| anyhow!("files plugin is disabled"))?;
        match cmd {
            "transfers" => {
                let recent = self.shared.recent.lock().unwrap();
                Ok(Value::Array(recent.iter().map(|(_, v)| v.clone()).collect()))
            }
            "send" => {
                let path = args.get("path").and_then(Value::as_str).ok_or_else(|| anyhow!("missing path"))?;
                let path = PathBuf::from(path);
                let meta = tokio::fs::metadata(&path).await.with_context(|| format!("{}", path.display()))?;
                if !meta.is_file() {
                    bail!("“{}” is a folder. Only files can be sent.", path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default());
                }
                let peers = host.peers(ID);
                let targets: Vec<PeerRef> = match args.get("peer").and_then(Value::as_str) {
                    Some(sel) => peers.into_iter().filter(|p| p.id == sel || p.name.eq_ignore_ascii_case(sel)).collect(),
                    None => peers,
                };
                if targets.is_empty() {
                    bail!("No device is connected. Open ClipSync on your phone, on the same Wi-Fi as this Mac.");
                }
                let streams: Vec<Value> = targets
                    .iter()
                    .map(|p| json!({ "peer": p.name, "streamId": self.shared.enqueue(&p.id, path.clone()) }))
                    .collect();
                Ok(json!({ "queued": streams }))
            }
            "cancel" => {
                let stream = stream_id(&args).ok_or_else(|| anyhow!("missing streamId"))?;
                self.shared.cancel_outgoing(|id, _| *id == stream);
                let inc = self.shared.incoming.lock().await.remove(&stream);
                if let Some(inc) = inc {
                    self.shared.abort_incoming(stream, inc, "cancelled", true).await;
                }
                Ok(json!({ "ok": true }))
            }
            _ => bail!("files has no command {cmd:?}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_sanitized() {
        assert_eq!(sanitize_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_name("..hidden"), "hidden");
        assert_eq!(sanitize_name("a\\b\\c.txt"), "c.txt");
        assert_eq!(sanitize_name(""), "file");
        assert_eq!(sanitize_name("   "), "file");
        assert_eq!(sanitize_name("x\u{0}y:z.png"), "xyz.png");
    }

    #[test]
    fn unique_paths_number_up() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(unique_path(d.path(), "a.txt"), d.path().join("a.txt"));
        std::fs::write(d.path().join("a.txt"), "").unwrap();
        assert_eq!(unique_path(d.path(), "a.txt"), d.path().join("a (1).txt"));
        std::fs::write(d.path().join("a (1).txt"), "").unwrap();
        assert_eq!(unique_path(d.path(), "a.txt"), d.path().join("a (2).txt"));
    }

    #[test]
    fn sizes() {
        assert_eq!(human_size(12), "12 B");
        assert_eq!(human_size(1_500_000), "1.5 MB");
    }
}
