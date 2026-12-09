//! `files` v1: offer → accept/reject → 64 KB chunks → done(sha256).
//!
//! One active outgoing stream per peer (later sends queue behind it).
//! Incoming files are written to `<download dir>/<name>.part`, verified,
//! then renamed.
//!
//! Folders and multi-file shares travel as a *batch* (PROTOCOL-NOTES.md →
//! "folders and batches"). Every file is still its own stream, but its offer
//! carries `batch` and `path`: the receiver asks once, recreates the folder,
//! and both sides show progress and notify per batch, not per file.
//!
//! Interrupted files resume (PROTOCOL-NOTES.md → "resume"): offers carry a
//! `resumeKey`, a receiver keeps a partial file after a dropped connection
//! and answers a later offer of it with `accept {offset}`, and a sender
//! retries after the peer reconnects. See [`resume`] for what's kept.

#[path = "files_resume.rs"]
pub mod resume;

use std::collections::{HashMap, HashSet};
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
use crate::core::identity::downloads_dir;
use crate::core::power::Activity;
use crate::plugin::{Notice, PeerRef, Plugin, PluginHost};

pub const ID: &str = "files";
pub const CHUNK: usize = 64 * 1024;
/// Disk reads are 1 MB (16 chunks): fewer syscalls and thread hops.
const READ_BLOCK: usize = 16 * CHUNK;
/// Blocks read ahead of the network (8 MB).
const READ_AHEAD: usize = 8;
const ACCEPT_TIMEOUT: Duration = Duration::from_secs(120);
const PROGRESS_EVERY: Duration = Duration::from_millis(250);
/// Sizes from which a "Sending…/Receiving…" notification is shown.
const NOTIFY_START_BYTES: u64 = 20_000_000;
/// Most files one batch may hold.
pub const MAX_BATCH_FILES: usize = 10_000;
/// Most folder levels a batch recreates (the file name isn't counted).
pub const MAX_DEPTH: usize = 16;
/// A receiving batch is forgotten this long after its last activity.
const BATCH_FORGET: Duration = Duration::from_secs(300);
/// Sending: how long to wait for a peer that dropped mid-file to come back.
const RETRY_WAIT: Duration = Duration::from_secs(120);
/// Sending: tries per file when the connection keeps dropping.
const MAX_ATTEMPTS: u32 = 3;

// -- batches -------------------------------------------------------------------

/// `batch {id, name, files, bytes}` in an offer.
#[derive(Clone, Debug, PartialEq)]
pub struct BatchInfo {
    pub id: Uuid,
    pub name: String,
    pub files: u32,
    pub bytes: u64,
    /// Stable id of the same selection, so sending it again continues it.
    pub key: Option<String>,
}

impl BatchInfo {
    fn to_json(&self) -> Value {
        let mut v = json!({ "id": self.id, "name": self.name, "files": self.files, "bytes": self.bytes });
        if let Some(k) = &self.key {
            v["key"] = k.clone().into();
        }
        v
    }

    fn from_json(v: &Value) -> Option<Self> {
        Some(Self {
            id: v.get("id")?.as_str()?.parse().ok()?,
            name: sanitize_name(v.get("name").and_then(Value::as_str).unwrap_or("Files")),
            files: v.get("files")?.as_u64()?.min(u32::MAX as u64) as u32,
            bytes: v.get("bytes").and_then(Value::as_u64).unwrap_or(0),
            key: v.get("key").and_then(Value::as_str).filter(|k| resume::valid_key(k)).map(str::to_owned),
        })
    }
}

/// Our `resumeKey` for a file: where it is, its size and when it last
/// changed. None if the modification time is unknown.
fn resume_key(path: &Path, meta: &std::fs::Metadata) -> Option<String> {
    let mtime = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    Some(resume::short_hash(&format!("macos\n{}\n{}\n{mtime}", path.display(), meta.len())))
}

/// A stopped send: the connection dropped (`conn` was the one in use).
#[derive(Debug)]
struct PeerGone(u64);

impl std::fmt::Display for PeerGone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The device disconnected.")
    }
}

impl std::error::Error for PeerGone {}

/// Why outgoing streams are being stopped.
#[derive(Clone, Copy, PartialEq)]
enum Stop {
    /// Someone cancelled it (here or on the peer), or files was turned off: no retry.
    User,
    /// The connection dropped: the file is retried when the peer is back.
    Gone,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Outcome {
    Ok,
    Failed,
    Skipped,
}

struct Batch {
    info: BatchInfo,
    /// "out" (we send) or "in" (we receive).
    dir: &'static str,
    peer_id: String,
    peer_name: String,
    /// Each handled file → outcome and size. Keyed by stream id when sending,
    /// by relative path (or name) when receiving, so a file the phone
    /// re-offers after a dropped link replaces its earlier failure.
    done: HashMap<String, (Outcome, u64)>,
    current_name: Option<String>,
    current_bytes: u64,
    stopped: bool,
    /// The user cancelled it here: no notification.
    by_user: bool,
    /// Why it stopped, or the first file failure, in words.
    reason: Option<String>,
    finished: bool,
    /// Receiving: the user's answer (None while asking).
    accepted: Option<bool>,
    /// Receiving: top-level folder in the offers → the folder we made for it.
    roots: HashMap<String, PathBuf>,
    /// Receiving: every stream offered in it, so a cancel for any of them
    /// (even one that already finished) stops the whole batch.
    streams: HashSet<Uuid>,
    /// What clicking the notification reveals.
    reveal: Option<PathBuf>,
    last_seen: Instant,
}

impl Batch {
    fn new(info: BatchInfo, dir: &'static str, peer: &PeerRef) -> Self {
        Self {
            info,
            dir,
            peer_id: peer.id.clone(),
            peer_name: peer.name.clone(),
            done: HashMap::new(),
            current_name: None,
            current_bytes: 0,
            stopped: false,
            by_user: false,
            reason: None,
            finished: false,
            accepted: None,
            roots: HashMap::new(),
            streams: HashSet::new(),
            reveal: None,
            last_seen: Instant::now(),
        }
    }

    fn count(&self, o: Outcome) -> u32 {
        self.done.values().filter(|(x, _)| *x == o).count() as u32
    }

    fn running(&self) -> bool {
        !self.stopped && !self.finished
    }

    /// The Transfers window's row for this batch.
    fn record(&self) -> Value {
        // Bytes that actually arrived: files skipped or failed don't count.
        let handled: u64 = self.done.values().filter(|(o, _)| *o == Outcome::Ok).map(|(_, s)| *s).sum();
        json!({
            "batch": true, "direction": self.dir, "name": self.info.name, "peer": self.peer_name,
            "files": self.info.files, "filesDone": self.count(Outcome::Ok),
            "filesFailed": self.count(Outcome::Failed) + self.count(Outcome::Skipped),
            "current": self.current_name,
            "bytes": (handled + self.current_bytes).min(self.info.bytes.max(1)),
            "total": self.info.bytes,
        })
    }
}

fn files_word(n: u32) -> String {
    if n == 1 {
        "1 file".into()
    } else {
        format!("{n} files")
    }
}

// -- what a send contains ------------------------------------------------------

/// One file to send: where it is and, inside a folder, its relative path
/// (`"Photos/2024/a.jpg"`).
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub path: PathBuf,
    pub rel: Option<String>,
    pub size: u64,
}

/// The files in a send of some paths, with folders expanded.
#[derive(Debug)]
pub struct Collected {
    pub entries: Vec<Entry>,
    /// "Photos", "a.pdf" or "3 items".
    pub label: String,
    pub bytes: u64,
    /// Sent as one batch (a folder, or more than one file).
    pub is_batch: bool,
    /// The send includes at least one folder.
    pub has_folder: bool,
}

fn display_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Folder".into())
}

/// Expand `paths` into the files to send. Folders are walked in name order
/// (case-insensitive); hidden entries, symbolic links and empty folders are
/// skipped. Blocking: call from a blocking thread for big folders.
pub fn collect(paths: &[PathBuf]) -> Result<Collected> {
    let mut entries = Vec::new();
    let mut has_folder = false;
    for p in paths {
        let meta = std::fs::metadata(p).with_context(|| format!("“{}” can’t be read", display_name(p)))?;
        if meta.is_dir() {
            has_folder = true;
            walk(p, &display_name(p), 1, &mut entries)?;
        } else if meta.is_file() {
            push(&mut entries, Entry { path: p.clone(), rel: None, size: meta.len() })?;
        }
    }
    if entries.is_empty() {
        match paths {
            [one] => bail!("“{}” has no files to send.", display_name(one)),
            _ => bail!("There are no files to send."),
        }
    }
    let label = match paths {
        [one] => display_name(one),
        many => format!("{} items", many.len()),
    };
    let bytes = entries.iter().map(|e| e.size).sum();
    let is_batch = entries.len() > 1 || has_folder;
    Ok(Collected { entries, label, bytes, is_batch, has_folder })
}

fn push(out: &mut Vec<Entry>, e: Entry) -> Result<()> {
    if out.len() >= MAX_BATCH_FILES {
        bail!("That’s more than {} files. Send a smaller folder, or zip it first.", MAX_BATCH_FILES);
    }
    out.push(e);
    Ok(())
}

fn walk(dir: &Path, rel: &str, depth: usize, out: &mut Vec<Entry>) -> Result<()> {
    if depth > MAX_DEPTH {
        tracing::warn!("skipping {}: more than {MAX_DEPTH} folders deep", dir.display());
        return Ok(());
    }
    let items = match std::fs::read_dir(dir) {
        Ok(it) => it,
        Err(e) if depth == 1 => return Err(e).with_context(|| format!("“{}” can’t be read", display_name(dir))),
        Err(e) => {
            tracing::warn!("skipping unreadable folder {}: {e}", dir.display());
            return Ok(());
        }
    };
    let mut items: Vec<_> = items.filter_map(|e| e.ok()).collect();
    items.sort_by_cached_key(|e| e.file_name().to_string_lossy().to_lowercase());
    for e in items {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(ft) = e.file_type() else { continue };
        let child = format!("{rel}/{name}");
        if ft.is_dir() {
            walk(&e.path(), &child, depth + 1, out)?;
        } else if ft.is_file() {
            let size = e.metadata().map(|m| m.len()).unwrap_or(0);
            push(out, Entry { path: e.path(), rel: Some(child), size })?;
        }
        // Symbolic links and anything else are skipped.
    }
    Ok(())
}

/// The folders of an offer's `path` (without the file name), sanitized:
/// no empty, `.` or `..` components, at most [`MAX_DEPTH`].
pub fn rel_dirs(rel: &str) -> Vec<String> {
    let parts: Vec<&str> = rel.split(['/', '\\']).collect();
    parts[..parts.len().saturating_sub(1)]
        .iter()
        .map(|c| c.trim())
        .filter(|c| !c.is_empty() && *c != "." && *c != "..")
        .map(sanitize_name)
        .take(MAX_DEPTH)
        .collect()
}

/// `dir/name`, or `dir/name (1)`, `dir/name (2)`, … for a new folder.
pub fn unique_dir(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    (1..).map(|i| dir.join(format!("{name} ({i})"))).find(|c| !c.exists()).expect("unbounded")
}

// -- state ---------------------------------------------------------------------

struct Incoming {
    peer: PeerRef,
    name: String,
    size: u64,
    /// The partial file, or (with `have`) the finished file already here.
    part: PathBuf,
    /// None when nothing is written (`have`).
    file: Option<BufWriter<tokio::fs::File>>,
    hasher: Sha256,
    /// The offer's `resumeKey`: the partial is kept if the link drops.
    resume_key: Option<String>,
    /// A file of a re-sent batch that already arrived: its stored SHA-256.
    /// Nothing is written; `done` just has to match.
    have: Option<String>,
    _awake: Activity,
    started: Instant,
    next_seq: u32,
    received: u64,
    last_progress: Instant,
    batch: Option<Uuid>,
    /// The file's key in its batch (relative path, or name).
    key: String,
}

/// Where an accepted offer's bytes go (see `open_sink`).
struct Sink {
    part: PathBuf,
    file: Option<BufWriter<tokio::fs::File>>,
    /// Already fed with the first `offset` bytes.
    hasher: Sha256,
    offset: u64,
    have: Option<String>,
}

struct OutgoingCtl {
    peer_id: String,
    peer_conn: u64,
    /// `accept` → the receiver's `offset` (0 = from the start); `reject` → reason.
    accept: Option<oneshot::Sender<Result<u64, String>>>,
    /// Stops this attempt.
    cancel: Arc<AtomicBool>,
    /// Set with `cancel` when the connection dropped (retry), not by a person.
    gone: Arc<AtomicBool>,
    /// Stops the whole job: no more retries.
    job_cancel: Arc<AtomicBool>,
    /// The job's id (what the Transfers window shows), which a retry's
    /// stream id differs from.
    job: Uuid,
    batch: Option<Uuid>,
}

struct Job {
    peer_id: String,
    entry: Entry,
    stream: Uuid,
    batch: Option<Uuid>,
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
    batches: Mutex<HashMap<Uuid, Batch>>,
    /// Queued and running sends: job id → its cancel flag, so a cancel also
    /// reaches a job that is waiting for its peer to come back.
    jobs: Mutex<HashMap<Uuid, Arc<AtomicBool>>>,
    /// Offers we haven't accepted yet (asking, or creating the file): stream
    /// → (peer id, cancelled). A cancel that arrives in that window is
    /// remembered here, and the offer is then dropped instead of accepted.
    /// Read and written under the `incoming` lock.
    answering: Mutex<HashMap<Uuid, (String, bool)>>,
    /// Latest state of recent transfers, so a Transfers window opened
    /// mid-transfer (e.g. from a notification) shows them too.
    recent: Mutex<Vec<(Uuid, Value)>>,
}

impl Shared {
    fn host(&self) -> Option<Arc<dyn PluginHost>> {
        self.host.lock().unwrap().clone()
    }

    /// Notes for resuming, in the app's data folder.
    fn store(&self) -> Option<resume::Store> {
        self.host().map(|h| resume::Store::new(&h.data_dir()))
    }

    /// Merge `patch` into the record of a stream or batch; returns the full record.
    fn remember(&self, id: Uuid, patch: Value) -> Value {
        const KEEP: usize = 30;
        let mut recent = self.recent.lock().unwrap();
        let idx = match recent.iter().position(|(rid, _)| *rid == id) {
            Some(i) => i,
            None => {
                recent.push((id, json!({ "streamId": id, "startedAt": crate::core::frame::now_ms() })));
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

    fn emit(&self, id: Uuid, topic: &str, patch: Value) {
        let rec = self.remember(id, patch);
        if let Some(h) = self.host() {
            h.emit(ID, topic, rec);
        }
    }

    fn progress(&self, stream: Uuid, dir: &str, name: &str, peer: &PeerRef, bytes: u64, total: u64) {
        self.emit(stream, "progress", json!({
            "direction": dir, "name": name, "peer": peer.name, "bytes": bytes, "total": total,
        }));
    }

    fn finished(&self, stream: Uuid, dir: &str, name: &str, ok: bool, detail: Value) {
        self.emit(stream, "finished", json!({
            "direction": dir, "name": name, "ok": ok, "detail": detail, "finishedAt": crate::core::frame::now_ms(),
        }));
    }

    // -- batch bookkeeping ---------------------------------------------------

    fn batch_info(&self, id: Uuid) -> Option<BatchInfo> {
        self.batches.lock().unwrap().get(&id).map(|b| b.info.clone())
    }

    fn batch_running(&self, id: Uuid) -> bool {
        self.batches.lock().unwrap().get(&id).is_some_and(Batch::running)
    }

    /// The batch's info if no file of it has started yet.
    fn batch_first(&self, id: Uuid) -> Option<BatchInfo> {
        let m = self.batches.lock().unwrap();
        m.get(&id).filter(|b| b.done.is_empty() && b.current_name.is_none()).map(|b| b.info.clone())
    }

    fn batch_progress(&self, id: Uuid, name: &str, bytes: u64) {
        let rec = {
            let mut m = self.batches.lock().unwrap();
            let Some(b) = m.get_mut(&id).filter(|b| !b.finished) else { return };
            b.current_name = Some(name.to_owned());
            b.current_bytes = bytes;
            b.last_seen = Instant::now();
            b.record()
        };
        self.emit(id, "progress", rec);
    }

    /// One file of a batch is handled. The batch finishes with its last file.
    fn batch_file_done(&self, id: Uuid, key: String, outcome: Outcome, size: u64, saved: Option<PathBuf>, reason: Option<String>) {
        let (complete, rec) = {
            let mut m = self.batches.lock().unwrap();
            let Some(b) = m.get_mut(&id).filter(|b| !b.finished) else { return };
            // Same key as a file that already arrived: not a retry but a
            // second file with that name (two "IMG_1.jpg" from different
            // folders in a multi-file share).
            let key = match b.done.get(&key) {
                Some((Outcome::Ok, _)) => format!("{key}\u{0}{}", b.done.len()),
                _ => key,
            };
            b.done.insert(key, (outcome, size));
            b.current_name = None;
            b.current_bytes = 0;
            b.last_seen = Instant::now();
            if let (Some(p), true) = (saved, b.roots.is_empty()) {
                b.reveal = Some(p);
            }
            if b.reason.is_none() && outcome == Outcome::Failed {
                b.reason = reason;
            }
            (b.done.len() as u32 >= b.info.files, b.record())
        };
        if complete {
            self.batch_finish(id);
        } else {
            self.emit(id, "progress", rec);
        }
    }

    /// Stop a batch: `reason` in words, or None when the user cancelled it.
    /// Sending: the rest of its queued files are skipped, and it finishes
    /// after them. Receiving: it finishes now.
    fn batch_stop(&self, id: Uuid, reason: Option<String>) {
        let finish_now = {
            let mut m = self.batches.lock().unwrap();
            let Some(b) = m.get_mut(&id).filter(|b| b.running()) else { return };
            b.stopped = true;
            match reason {
                Some(r) => b.reason = Some(r),
                None => b.by_user = true,
            }
            b.dir == "in"
        };
        if finish_now {
            self.batch_finish(id);
        }
    }

    fn batch_finish(&self, id: Uuid) {
        let (b_info, dir, peer, ok, rec, reason, by_user, reveal, peer_id) = {
            let mut m = self.batches.lock().unwrap();
            let Some(b) = m.get_mut(&id).filter(|b| !b.finished) else { return };
            b.finished = true;
            b.current_name = None;
            b.current_bytes = 0;
            b.last_seen = Instant::now();
            let out = (
                b.info.clone(), b.dir, b.peer_name.clone(), b.count(Outcome::Ok), b.record(),
                b.reason.clone(), b.by_user, b.reveal.clone(), b.peer_id.clone(),
            );
            // A sending batch has nothing left to look up; a receiving one is
            // kept for a while to answer late offers of it.
            if b.dir == "out" {
                m.remove(&id);
            }
            out
        };
        let all_ok = ok == b_info.files;
        // Done with it, or someone cancelled it: nothing left to continue.
        // (Stopped for any other reason, its note stays so a re-send resumes.)
        if let (Some(key), "in", true) = (&b_info.key, dir, all_ok || by_user) {
            if let Some(store) = self.store() {
                store.forget_batch(&peer_id, key);
            }
        }
        let summary = format!("{ok} of {}", files_word(b_info.files));
        let error = if all_ok {
            None
        } else if by_user {
            Some("Cancelled".to_owned())
        } else {
            Some(match &reason {
                Some(r) if ok > 0 => format!("{summary}. {r}"),
                Some(r) => r.clone(),
                None => summary.clone(),
            })
        };
        let mut rec = rec;
        rec["ok"] = all_ok.into();
        rec["finishedAt"] = crate::core::frame::now_ms().into();
        rec["detail"] = json!({ "path": reveal, "peer": peer, "error": error });
        self.emit(id, "finished", rec);
        tracing::info!(batch = %id, dir, files = b_info.files, ok, "batch finished");

        let Some(h) = self.host() else { return };
        if by_user && !all_ok {
            return;
        }
        let name = &b_info.name;
        let size = human_size(b_info.bytes);
        let reason_text = reason.map(|r| format!(" {r}")).unwrap_or_default();
        let notice = match (dir, all_ok, ok) {
            ("out", true, _) => Notice {
                title: format!("Sent to {peer}"),
                body: format!("“{name}” · {} ({size})", files_word(b_info.files)),
                ..Default::default()
            },
            ("out", false, 0) => Notice { title: "Not sent".into(), body: format!("“{name}”.{reason_text}"), ..Default::default() },
            ("out", false, _) => Notice {
                title: "Some files weren’t sent".into(),
                body: format!("{summary} from “{name}” sent to {peer}.{reason_text}"),
                ..Default::default()
            },
            (_, true, _) => Notice {
                title: format!("Received from {peer}"),
                body: format!("“{name}” · {} ({size})", files_word(b_info.files)),
                reveal,
                ..Default::default()
            },
            (_, false, 0) => Notice { title: "Not received".into(), body: format!("“{name}”.{reason_text}"), ..Default::default() },
            (_, false, _) => Notice {
                title: "Some files weren’t received".into(),
                body: format!("{summary} from “{name}” received from {peer}.{reason_text}"),
                reveal,
                ..Default::default()
            },
        };
        h.notify(notice);
    }

    /// Cancel a whole batch from the UI, in either direction.
    async fn cancel_batch(&self, id: Uuid) {
        self.batch_stop(id, None);
        self.cancel_outgoing(|_, c| c.batch == Some(id), Stop::User);
        let streams: Vec<(Uuid, Incoming)> = {
            let mut map = self.incoming.lock().await;
            let ids: Vec<Uuid> = map.iter().filter(|(_, i)| i.batch == Some(id)).map(|(k, _)| *k).collect();
            ids.into_iter().filter_map(|s| map.remove(&s).map(|i| (s, i))).collect()
        };
        for (stream, inc) in streams {
            self.abort_incoming(stream, inc, "cancelled", true).await;
        }
    }

    /// Forget a receiving batch a while after its last activity, and give up
    /// on one whose sender went quiet.
    fn watch_incoming_batch(self: &Arc<Self>, id: Uuid) {
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(30)).await;
                let (stale, finished) = match this.batches.lock().unwrap().get(&id) {
                    None => break,
                    Some(b) => (b.last_seen.elapsed() >= BATCH_FORGET, b.finished),
                };
                let active = this.incoming.lock().await.values().any(|i| i.batch == Some(id));
                if !stale || active {
                    continue;
                }
                if !finished {
                    this.batch_stop(id, Some("The transfer stopped before all files arrived.".into()));
                }
                this.batches.lock().unwrap().remove(&id);
                break;
            }
        });
    }

    /// Where a file of a receiving batch goes: its folders from `rel`, under
    /// a top-level folder made unique once per batch.
    fn batch_dir(&self, id: Uuid, base: &Path, rel: &str) -> std::io::Result<PathBuf> {
        let mut m = self.batches.lock().unwrap();
        let Some(b) = m.get_mut(&id) else { return Ok(base.to_path_buf()) };
        let mut dirs = rel_dirs(rel);
        // `path` is only sent for files inside a folder, so a path with no
        // folder in it means the sender left out the top folder: use the
        // batch's name (the folder's name) so the folder is still kept.
        if dirs.is_empty() {
            dirs.push(b.info.name.clone());
        }
        let Some((top, rest)) = dirs.split_first() else { return Ok(base.to_path_buf()) };
        let root = match b.roots.get(top) {
            Some(r) => r.clone(),
            None => {
                // Sent before and not finished: continue in the same folder.
                let store = self.store();
                let earlier = match (&store, &b.info.key) {
                    (Some(st), Some(k)) => st.batch(&b.peer_id, k).and_then(|n| n.roots.get(top).cloned()).filter(|r| r.is_dir()),
                    _ => None,
                };
                let r = match earlier {
                    Some(r) => r,
                    None => {
                        std::fs::create_dir_all(base)?;
                        let r = unique_dir(base, top);
                        std::fs::create_dir(&r)?;
                        r
                    }
                };
                if let (Some(st), Some(k)) = (&store, &b.info.key) {
                    st.update_batch(&b.peer_id, k, |n| {
                        n.roots.insert(top.clone(), r.clone());
                    });
                }
                if b.roots.is_empty() {
                    b.reveal = Some(r.clone());
                }
                b.roots.insert(top.clone(), r.clone());
                r
            }
        };
        let dir = rest.iter().fold(root, |d, c| d.join(c));
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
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

/// A peer's `reject` reason (wire value), in words.
fn refused_text(peer: &str, reason: &str) -> String {
    match reason {
        "declined" => format!("{peer} declined the file."),
        "cancelled" => format!("{peer} cancelled it."),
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

/// Keep only a plain file name: no directories, no leading dots, no control chars.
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

/// Read `file` in 1 MB blocks, hashing as we go. The first `skip` bytes
/// (what the receiver already has) are only hashed, not sent. Returns the
/// hex SHA-256 of the whole file.
fn read_blocks(mut file: std::fs::File, tx: mpsc::Sender<std::io::Result<Bytes>>, cancel: Arc<AtomicBool>, skip: u64) -> String {
    use std::io::Read;
    let mut hasher = Sha256::new();
    let mut pos: u64 = 0;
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
        let start = pos;
        pos += n as u64;
        if pos <= skip {
            continue;
        }
        let block = Bytes::from(buf);
        let block = if start < skip { block.slice((skip - start) as usize..) } else { block };
        if tx.blocking_send(Ok(block)).is_err() {
            break;
        }
    }
    hasher.finish_hex()
}

impl Shared {
    fn enqueue(self: &Arc<Self>, peer_id: &str, entry: Entry, batch: Option<Uuid>) -> Uuid {
        let stream = Uuid::new_v4();
        let job = Job { peer_id: peer_id.to_owned(), entry, stream, batch, _pending: crate::core::power::Pending::new() };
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

    /// Queue everything in `c` for `peer`: one stream, or one batch.
    /// Returns the id the Transfers window shows it under.
    fn enqueue_collected(self: &Arc<Self>, peer: &PeerRef, c: &Collected) -> Uuid {
        if !c.is_batch {
            return self.enqueue(&peer.id, c.entries[0].clone(), None);
        }
        // The same selection, unchanged, gets the same key: sending it again
        // after a failure continues it on the receiver.
        let keys: Option<Vec<String>> =
            c.entries.iter().map(|e| std::fs::metadata(&e.path).ok().and_then(|m| resume_key(&e.path, &m))).collect();
        let key = keys.map(|k| resume::short_hash(&k.join("\n")));
        let info = BatchInfo { id: Uuid::new_v4(), name: c.label.clone(), files: c.entries.len() as u32, bytes: c.bytes, key };
        let id = info.id;
        let batch = Batch::new(info, "out", peer);
        let rec = batch.record();
        self.batches.lock().unwrap().insert(id, batch);
        self.emit(id, "progress", rec);
        for e in &c.entries {
            self.enqueue(&peer.id, e.clone(), Some(id));
        }
        id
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
            let name = sanitize_name(&display_name(&job.entry.path));
            if let Some(b) = job.batch {
                if !self.batch_running(b) {
                    self.batch_file_done(b, job.stream.to_string(), Outcome::Skipped, job.entry.size, None, None);
                    continue;
                }
            }
            let res = self.send_with_retries(&job).await;
            match (res, job.batch) {
                (Ok(_), Some(b)) => self.batch_file_done(b, job.stream.to_string(), Outcome::Ok, job.entry.size, None, None),
                (Err(e), Some(b)) => {
                    tracing::info!(stream = %job.stream, batch = %b, "send failed: {e:#}");
                    self.batch_file_done(b, job.stream.to_string(), Outcome::Failed, job.entry.size, None, Some(format!("{e:#}")));
                }
                (Ok(peer), None) => {
                    self.finished(job.stream, "out", &name, true, json!({ "peer": peer.name }));
                    if let Some(h) = self.host() {
                        h.notify(Notice { title: format!("Sent to {}", peer.name), body: name.clone(), reveal: None, ..Default::default() });
                    }
                }
                (Err(e), None) => {
                    tracing::info!(stream = %job.stream, "send failed: {e:#}");
                    self.finished(job.stream, "out", &name, false, json!({ "error": format!("{e:#}") }));
                    if let Some(h) = self.host() {
                        h.notify(Notice { title: "File not sent".into(), body: format!("{name}. {e:#}"), reveal: None, ..Default::default() });
                    }
                }
            }
        }
    }

    /// Send `job`, offering it again (fresh stream id, same `resumeKey`, so
    /// the receiver continues where it stopped) when the connection drops.
    async fn send_with_retries(&self, job: &Job) -> Result<PeerRef> {
        let job_cancel = Arc::new(AtomicBool::new(false));
        self.jobs.lock().unwrap().insert(job.stream, job_cancel.clone());
        let mut wire = job.stream;
        let mut attempt = 1;
        let res = loop {
            let res = self.send_one(job, wire, &job_cancel).await;
            self.outgoing.lock().unwrap().remove(&wire);
            let Err(e) = res else { break res };
            let Some(gone) = e.downcast_ref::<PeerGone>() else { break Err(e) };
            // Dropped on every try: fail this file, the rest of the batch goes on.
            if attempt >= MAX_ATTEMPTS {
                break Err(e);
            }
            if !self.wait_for_return(job, gone.0, &job_cancel).await {
                if job_cancel.load(Ordering::SeqCst) {
                    break Err(anyhow!("Cancelled."));
                }
                // Not back: the rest of the batch can't go either.
                if let Some(b) = job.batch {
                    self.batch_stop(b, Some("The device disconnected.".into()));
                }
                break Err(e);
            }
            tracing::info!(job = %job.stream, attempt, "peer is back: offering the file again");
            attempt += 1;
            wire = Uuid::new_v4();
        };
        self.jobs.lock().unwrap().remove(&job.stream);
        res
    }

    /// Wait for `job`'s peer to reconnect (a connection other than `old`).
    /// False if it doesn't within [`RETRY_WAIT`], or the job was cancelled.
    async fn wait_for_return(&self, job: &Job, old: u64, job_cancel: &AtomicBool) -> bool {
        let deadline = Instant::now() + RETRY_WAIT;
        while Instant::now() < deadline {
            if job_cancel.load(Ordering::SeqCst) || job.batch.is_some_and(|b| !self.batch_running(b)) {
                return false;
            }
            let Some(host) = self.host() else { return false };
            if host.peers(ID).iter().any(|p| p.id == job.peer_id && p.conn != old) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        false
    }

    /// One attempt at sending `job` as stream `wire`.
    async fn send_one(&self, job: &Job, wire: Uuid, job_cancel: &Arc<AtomicBool>) -> Result<PeerRef> {
        let host = self.host().ok_or_else(|| anyhow!("files plugin is disabled"))?;
        let size_hint = std::fs::metadata(&job.entry.path).map(|m| m.len()).unwrap_or(job.entry.size);
        let first_of_batch = job.batch.and_then(|b| self.batch_first(b));
        // Big file, or the first file of a big batch: ask fastlane for a
        // direct link first. It answers at once when it's off or not
        // negotiated with this phone.
        let fast_bytes = first_of_batch.as_ref().map_or(0, |b| b.bytes).max(size_hint);
        if fast_bytes >= crate::plugins::fastlane::THRESHOLD {
            match host.call_plugin("fastlane", "prepare", json!({ "peer": job.peer_id, "bytes": fast_bytes })).await {
                Ok(v) => tracing::info!(stream = %wire, fast = %v["fast"], reason = %v["reason"], "fast transfer"),
                Err(e) => tracing::debug!(stream = %wire, "fast transfer not used: {e:#}"),
            }
        }
        // Resolve now, not at enqueue time: the peer may have reconnected
        // (it does, when the link switches networks).
        let Some(peer) = wait_for_peer(&*host, &job.peer_id, Duration::from_secs(15)).await else {
            if let Some(b) = job.batch {
                self.batch_stop(b, Some("The device disconnected.".into()));
            }
            bail!("The device isn’t connected.");
        };
        let gone_err = || anyhow::Error::new(PeerGone(peer.conn));
        let file = std::fs::File::open(&job.entry.path).with_context(|| format!("opening {}", job.entry.path.display()))?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            bail!("Only files can be sent this way.");
        }
        let size = meta.len();
        let name = sanitize_name(&display_name(&job.entry.path));
        let key = resume_key(&job.entry.path, &meta);

        let (accept_tx, accept_rx) = oneshot::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let gone = Arc::new(AtomicBool::new(false));
        self.outgoing.lock().unwrap().insert(
            wire,
            OutgoingCtl {
                peer_id: peer.id.clone(),
                peer_conn: peer.conn,
                accept: Some(accept_tx),
                cancel: cancel.clone(),
                gone: gone.clone(),
                job_cancel: job_cancel.clone(),
                job: job.stream,
                batch: job.batch,
            },
        );
        // Cancelled while waiting for the peer to come back.
        if job_cancel.load(Ordering::SeqCst) {
            bail!("Cancelled.");
        }
        let mut offer = json!({ "streamId": wire, "name": name, "size": size, "mime": guess_mime(&job.entry.path) });
        if let Some(k) = &key {
            offer["resumeKey"] = k.clone().into();
        }
        if let Some(info) = job.batch.and_then(|b| self.batch_info(b)) {
            offer["batch"] = info.to_json();
            if let Some(rel) = &job.entry.rel {
                offer["path"] = rel.clone().into();
            }
        }
        if host.send(&peer, ID, "offer", offer).await.is_err() {
            return Err(gone_err());
        }

        let offset = match tokio::time::timeout(ACCEPT_TIMEOUT, accept_rx).await {
            Err(_) => {
                let _ = host.send(&peer, ID, "cancel", json!({ "streamId": wire })).await;
                let text = format!("{} didn’t respond.", peer.name);
                if let Some(b) = job.batch {
                    self.batch_stop(b, Some(text.clone()));
                }
                bail!("{text}")
            }
            _ if gone.load(Ordering::SeqCst) => return Err(gone_err()),
            Ok(Err(_)) => bail!("Cancelled."),
            // Cancelled here while the phone was still deciding: tell it, so
            // its prompt goes away.
            Ok(Ok(Err(_))) if cancel.load(Ordering::SeqCst) => {
                let _ = host.send(&peer, ID, "cancel", json!({ "streamId": wire, "reason": "cancelled" })).await;
                bail!("Cancelled.")
            }
            Ok(Ok(Err(reason))) => {
                let text = refused_text(&peer.name, &reason);
                if let (Some(b), "declined" | "cancelled" | "timed out") = (job.batch, reason.as_str()) {
                    self.batch_stop(b, Some(text.clone()));
                }
                bail!("{text}")
            }
            // An offset only means something if we offered a resumeKey.
            Ok(Ok(Ok(offset))) => if key.is_some() { offset } else { 0 },
        };
        if offset > size {
            let _ = host.send(&peer, ID, "cancel", json!({ "streamId": wire, "reason": "invalid offset" })).await;
            bail!("{} asked to continue past the end of the file.", peer.name);
        }

        // Pipeline: [reader thread: disk + SHA-256] → [this task: seal] →
        // [connection task: socket]. Each stage runs on its own core.
        let (blocks_tx, mut blocks) = mpsc::channel::<std::io::Result<Bytes>>(READ_AHEAD);
        let reader_cancel = cancel.clone();
        let reader = tokio::task::spawn_blocking(move || read_blocks(file, blocks_tx, reader_cancel, offset));

        let _awake = Activity::begin("Sending a file");
        let started = Instant::now();
        tracing::info!(stream = %wire, peer = %peer.name, bytes = size, offset, "sending file");
        let report = |sent: u64| match job.batch {
            Some(b) => self.batch_progress(b, &name, sent),
            None => self.progress(job.stream, "out", &name, &peer, sent, size),
        };
        report(offset);
        // Only the first try announces itself.
        if wire == job.stream {
            match (&first_of_batch, job.batch) {
                (Some(b), _) if b.bytes >= NOTIFY_START_BYTES => host.notify(Notice {
                    title: format!("Sending to {}", peer.name),
                    body: format!("“{}” ({}, {}). Click to see progress.", b.name, files_word(b.files), human_size(b.bytes)),
                    open_transfers: true,
                    ..Default::default()
                }),
                (None, None) if size >= NOTIFY_START_BYTES => host.notify(Notice {
                    title: format!("Sending to {}", peer.name),
                    body: format!("{name} ({}). Click to see progress.", human_size(size)),
                    open_transfers: true,
                    ..Default::default()
                }),
                _ => {}
            }
        }
        let mut seq: u32 = 0;
        let mut sent: u64 = offset;
        let mut last = Instant::now();
        while let Some(block) = blocks.recv().await {
            let block = block.context("reading file")?;
            for off in (0..block.len()).step_by(CHUNK) {
                if cancel.load(Ordering::SeqCst) {
                    if gone.load(Ordering::SeqCst) {
                        return Err(gone_err());
                    }
                    // Tell the phone so it drops the partial file. (If the
                    // phone cancelled, this echo is ignored.)
                    let _ = host.send(&peer, ID, "cancel", json!({ "streamId": wire, "reason": "cancelled" })).await;
                    bail!("Cancelled.");
                }
                let chunk = block.slice(off..(off + CHUNK).min(block.len()));
                let n = chunk.len() as u64;
                // Awaits room in the peer's bounded send queue (backpressure).
                if host.send_chunk(&peer, wire, seq, chunk).await.is_err() {
                    cancel.store(true, Ordering::SeqCst);
                    return Err(gone_err());
                }
                seq = seq.checked_add(1).ok_or_else(|| anyhow!("file too large"))?;
                sent += n;
            }
            if last.elapsed() >= PROGRESS_EVERY {
                last = Instant::now();
                report(sent);
            }
        }
        let digest = reader.await.context("reader thread")?;
        if gone.load(Ordering::SeqCst) {
            return Err(gone_err());
        }
        if sent != size {
            let _ = host.send(&peer, ID, "cancel", json!({ "streamId": wire })).await;
            bail!("The file changed while it was being sent. Try again.");
        }
        if host.send(&peer, ID, "done", json!({ "streamId": wire, "sha256": digest })).await.is_err() {
            return Err(gone_err());
        }
        let secs = started.elapsed().as_secs_f64();
        tracing::info!(
            stream = %wire, peer = %peer.name, bytes = size - offset, secs = format!("{secs:.2}"),
            mb_per_s = format!("{:.1}", (size - offset) as f64 / secs.max(1e-6) / 1e6),
            "file sent (queued to socket; peer verifies sha256)"
        );
        report(sent);
        Ok(peer)
    }

    /// Stop the outgoing streams matching `pred`. [`Stop::User`] also ends
    /// their jobs; [`Stop::Gone`] lets them retry once the peer is back.
    fn cancel_outgoing(&self, pred: impl Fn(&Uuid, &OutgoingCtl) -> bool, why: Stop) {
        let mut out = self.outgoing.lock().unwrap();
        for (id, ctl) in out.iter_mut() {
            if pred(id, ctl) {
                match why {
                    Stop::User => ctl.job_cancel.store(true, Ordering::SeqCst),
                    Stop::Gone => ctl.gone.store(true, Ordering::SeqCst),
                }
                ctl.cancel.store(true, Ordering::SeqCst);
                if let Some(tx) = ctl.accept.take() {
                    let _ = tx.send(Err("cancelled".into()));
                }
            }
        }
    }
}

// -- receiving -----------------------------------------------------------------

enum Verdict {
    /// Ask the user (or auto-accept).
    Ask,
    /// A later file of an accepted batch.
    Accept,
    Reject(&'static str),
}

impl Shared {
    async fn on_offer(self: &Arc<Self>, peer: &PeerRef, body: &Value) {
        let Some(host) = self.host() else { return };
        let Some(stream) = stream_id(body) else { return };
        let name = sanitize_name(body.get("name").and_then(Value::as_str).unwrap_or("file"));
        let Some(size) = body.get("size").and_then(Value::as_u64) else {
            let _ = host.send(peer, ID, "reject", json!({ "streamId": stream, "reason": "missing size" })).await;
            return;
        };
        let batch = body.get("batch").and_then(BatchInfo::from_json);
        let rel = body.get("path").and_then(Value::as_str).filter(|_| batch.is_some()).map(str::to_owned);
        let resume_key = body.get("resumeKey").and_then(Value::as_str).filter(|k| resume::valid_key(k)).map(str::to_owned);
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

        // A batch is asked about once; its later files go straight through.
        let verdict = match &batch {
            None => Verdict::Ask,
            Some(b) => {
                let mut m = self.batches.lock().unwrap();
                match m.get_mut(&b.id) {
                    None => {
                        let mut st = Batch::new(b.clone(), "in", peer);
                        st.streams.insert(stream);
                        m.insert(b.id, st);
                        drop(m);
                        self.watch_incoming_batch(b.id);
                        Verdict::Ask
                    }
                    Some(st) if st.peer_id != peer.id || st.dir != "in" => Verdict::Reject("declined"),
                    Some(st) => {
                        st.last_seen = Instant::now();
                        st.streams.insert(stream);
                        match st.accepted {
                            Some(false) => Verdict::Reject("declined"),
                            _ if !st.running() => Verdict::Reject("cancelled"),
                            Some(true) => Verdict::Accept,
                            None => Verdict::Reject("busy"),
                        }
                    }
                }
            }
        };
        if let Verdict::Reject(reason) = verdict {
            tracing::info!(stream = %stream, peer = %peer.name, reason, "rejecting batch offer");
            let _ = host.send(peer, ID, "reject", json!({ "streamId": stream, "reason": reason })).await;
            return;
        }

        self.answering.lock().unwrap().insert(stream, (peer.id.clone(), false));
        let cfg = host.config();
        let this = self.clone();
        let peer = peer.clone();
        // Asking the user can take a while; don't block the dispatcher.
        let pending = crate::core::power::Pending::new();
        tokio::spawn(async move {
            let _pending = pending;
            // However this ends, the offer is no longer being answered.
            struct Answered(Arc<Shared>, Uuid);
            impl Drop for Answered {
                fn drop(&mut self) {
                    self.0.answering.lock().unwrap().remove(&self.1);
                }
            }
            let _answered = Answered(this.clone(), stream);
            let answer = if matches!(verdict, Verdict::Accept) || cfg.files_auto_accept {
                Some(true)
            } else {
                let (title, question) = match &batch {
                    Some(b) => (
                        "Receive files?",
                        format!("{} wants to send “{}” ({}, {}).", peer.name, b.name, files_word(b.files), human_size(b.bytes)),
                    ),
                    None => ("Receive file?", format!("{} wants to send “{name}” ({}).", peer.name, human_size(size))),
                };
                tokio::time::timeout(ACCEPT_TIMEOUT, host.confirm(title, &question)).await.ok()
            };
            if let (Some(b), Verdict::Ask) = (&batch, &verdict) {
                let mut m = this.batches.lock().unwrap();
                if let Some(st) = m.get_mut(&b.id) {
                    st.accepted = Some(answer == Some(true));
                    if answer != Some(true) {
                        // Declined: no row, no notification, later offers refused.
                        st.stopped = true;
                        st.finished = true;
                        if let (Some(k), Some(store)) = (&b.key, this.store()) {
                            store.forget_batch(&peer.id, k);
                        }
                    }
                }
            }
            match answer {
                Some(true) => {}
                Some(false) => {
                    let _ = host.send(&peer, ID, "reject", json!({ "streamId": stream, "reason": "declined" })).await;
                    return;
                }
                None => {
                    let _ = host.send(&peer, ID, "reject", json!({ "streamId": stream, "reason": "timed out" })).await;
                    return;
                }
            }
            let base = cfg.download_dir.unwrap_or_else(downloads_dir);
            let key = rel.clone().unwrap_or_else(|| name.clone());
            let dir = match (&batch, &rel) {
                (Some(b), Some(r)) => match this.batch_dir(b.id, &base, r) {
                    Ok(d) => d,
                    Err(e) => {
                        tracing::warn!("can't create folder for {r}: {e:#}");
                        let _ = host.send(&peer, ID, "reject", json!({ "streamId": stream, "reason": "cannot write file" })).await;
                        let why = incoming_failure_text(&peer.name, "write failed");
                        this.batch_file_done(b.id, key, Outcome::Failed, size, None, Some(why));
                        return;
                    }
                },
                _ => base,
            };
            let sink = this.open_sink(&peer, &dir, &name, size, resume_key.as_deref(), batch.as_ref()).await;
            match sink {
                Ok(Sink { part, file, hasher, offset, have }) => {
                    let mut incoming = this.incoming.lock().await;
                    // Cancelled by the sender while we were asking or creating
                    // the file: drop it instead of accepting. (The cancel
                    // handler has already stopped its batch.)
                    if this.answering.lock().unwrap().remove(&stream).is_some_and(|(_, c)| c) {
                        drop(incoming);
                        drop(file);
                        // The sender cancelled it: a partial goes, a finished
                        // file (`have`) stays.
                        if have.is_none() {
                            let _ = tokio::fs::remove_file(&part).await;
                        }
                        if let (Some(k), Some(store)) = (&resume_key, this.store()) {
                            store.forget_part(&peer.id, k);
                        }
                        tracing::info!(stream = %stream, "offer cancelled by the sender before it was accepted");
                        return;
                    }
                    incoming.insert(stream, Incoming {
                        peer: peer.clone(), name: name.clone(), size, part, file, hasher,
                        resume_key: resume_key.clone(), have,
                        _awake: Activity::begin("Receiving a file"), started: Instant::now(),
                        next_seq: 0, received: offset, last_progress: Instant::now(),
                        batch: batch.as_ref().map(|b| b.id), key: key.clone(),
                    });
                    drop(incoming);
                    tracing::info!(stream = %stream, peer = %peer.name, bytes = size, offset, batch = ?batch.as_ref().map(|b| b.id), path = ?rel, "receiving file");
                    match &batch {
                        Some(b) => {
                            let first = matches!(verdict, Verdict::Ask);
                            this.batch_progress(b.id, &name, offset);
                            if first && b.bytes >= NOTIFY_START_BYTES {
                                host.notify(Notice {
                                    title: format!("Receiving from {}", peer.name),
                                    body: format!("“{}” ({}, {}). Click to see progress.", b.name, files_word(b.files), human_size(b.bytes)),
                                    open_transfers: true,
                                    ..Default::default()
                                });
                            }
                        }
                        None => {
                            this.progress(stream, "in", &name, &peer, offset, size);
                            if size >= NOTIFY_START_BYTES {
                                host.notify(Notice {
                                    title: format!("Receiving from {}", peer.name),
                                    body: format!("{name} ({}). Click to see progress.", human_size(size)),
                                    open_transfers: true,
                                    ..Default::default()
                                });
                            }
                        }
                    }
                    let mut accept = json!({ "streamId": stream });
                    if offset > 0 && resume_key.is_some() {
                        accept["offset"] = offset.into();
                    }
                    let _ = host.send(&peer, ID, "accept", accept).await;
                }
                Err(e) => {
                    tracing::warn!("can't create download file: {e:#}");
                    let _ = host.send(&peer, ID, "reject", json!({ "streamId": stream, "reason": "cannot write file" })).await;
                    if let Some(b) = &batch {
                        let why = incoming_failure_text(&peer.name, "write failed");
                        this.batch_file_done(b.id, key, Outcome::Failed, size, None, Some(why));
                    }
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

    /// Where an accepted offer's bytes go, and from which byte: a file of a
    /// re-sent batch that already arrived, a partial kept from a dropped
    /// connection, or a new `.part` file.
    async fn open_sink(
        &self, peer: &PeerRef, dir: &Path, name: &str, size: u64, resume_key: Option<&str>, batch: Option<&BatchInfo>,
    ) -> Result<Sink> {
        let store = self.store();
        if let (Some(k), Some(st)) = (resume_key, &store) {
            // Already here from an earlier send of this batch?
            let done = batch.and_then(|b| b.key.as_ref()).and_then(|bk| st.batch(&peer.id, bk)).and_then(|n| n.done.get(k).cloned());
            if let Some(d) = done.filter(|d| d.size == size && std::fs::metadata(&d.path).is_ok_and(|m| m.is_file() && m.len() == size)) {
                tracing::info!(peer = %peer.name, path = %d.path.display(), "already received in an earlier try");
                return Ok(Sink { part: d.path, file: None, hasher: Sha256::new(), offset: size, have: Some(d.sha256) });
            }
            // A partial kept from a dropped connection?
            if let Some(note) = st.part(&peer.id, k) {
                match self.reopen_part(&note.part, size, note.size).await {
                    Ok(Some((file, hasher, offset))) => {
                        tracing::info!(peer = %peer.name, part = %note.part.display(), offset, of = size, "resuming");
                        st.put_part(note.clone());
                        return Ok(Sink { part: note.part, file: Some(file), hasher, offset, have: None });
                    }
                    Ok(None) | Err(_) => {
                        let _ = tokio::fs::remove_file(&note.part).await;
                        st.forget_part(&peer.id, k);
                    }
                }
            }
        }
        let (part, file) = self.open_part(dir, name).await?;
        if let (Some(k), Some(st)) = (resume_key, &store) {
            st.put_part(resume::PartNote {
                peer: peer.id.clone(), key: k.to_owned(), size, part: part.clone(), name: name.to_owned(), touched: 0,
            });
            st.sweep(resume::KEEP);
        }
        Ok(Sink { part, file: Some(file), hasher: Sha256::new(), offset: 0, have: None })
    }

    /// Open a kept partial to continue it: re-hash what's there and cut off
    /// anything past it. None if it can't be continued (other size, empty).
    async fn reopen_part(&self, part: &Path, size: u64, noted_size: u64) -> Result<Option<(BufWriter<tokio::fs::File>, Sha256, u64)>> {
        let len = tokio::fs::metadata(part).await?.len();
        if noted_size != size || len == 0 || len > size {
            return Ok(None);
        }
        let path = part.to_path_buf();
        let hasher = tokio::task::spawn_blocking(move || -> std::io::Result<Sha256> {
            use std::io::Read;
            let mut f = std::fs::File::open(&path)?;
            let mut h = Sha256::new();
            let mut buf = vec![0u8; READ_BLOCK];
            let mut left = len;
            while left > 0 {
                let n = f.read(&mut buf[..READ_BLOCK.min(left as usize)])?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
                left -= n as u64;
            }
            Ok(h)
        })
        .await??;
        let f = tokio::fs::OpenOptions::new().write(true).open(part).await?;
        f.set_len(len).await?;
        let mut f = f;
        use tokio::io::AsyncSeekExt;
        f.seek(std::io::SeekFrom::Start(len)).await?;
        Ok(Some((BufWriter::with_capacity(1 << 20, f), hasher, len)))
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
        } else if match inc.file.as_mut() {
            Some(f) => f.write_all(&data).await.is_err(),
            None => true,
        } {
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
            let (name, peer, received, size, batch) = (inc.name.clone(), inc.peer.clone(), inc.received, inc.size, inc.batch);
            drop(map);
            match batch {
                Some(b) => self.batch_progress(b, &name, received),
                None => self.progress(stream, "in", &name, &peer, received, size),
            }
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
        // A file of a re-sent batch that already arrived: nothing was
        // written; it only has to be the same file.
        if let Some(stored) = inc.have.clone() {
            let b = inc.batch.and_then(|b| self.batch_info(b));
            if expected == stored {
                tracing::info!(stream = %stream, path = %inc.part.display(), "already had this file");
                if let Some(b) = b {
                    self.batch_file_done(b.id, inc.key, Outcome::Ok, inc.size, Some(inc.part), None);
                }
                return;
            }
            // Same resumeKey but different bytes (shouldn't happen): keep the
            // file we have, and forget it so the next send isn't skipped.
            // Not retried within this batch, so this can't loop.
            if let (Some(k), Some(bk), Some(store)) = (&inc.resume_key, b.as_ref().and_then(|b| b.key.clone()), self.store()) {
                store.update_batch(&inc.peer.id, &bk, |n| {
                    n.done.remove(k);
                });
            }
            return self.abort_incoming(stream, inc, "checksum mismatch", true).await;
        }
        let actual = std::mem::take(&mut inc.hasher).finish_hex();
        if inc.received != inc.size {
            return self.abort_incoming(stream, inc, "incomplete transfer", true).await;
        }
        if expected != actual {
            return self.abort_incoming(stream, inc, "checksum mismatch", true).await;
        }
        if let Some(f) = inc.file.as_mut() {
            if let Err(e) = f.flush().await {
                tracing::warn!("flush failed: {e}");
                return self.abort_incoming(stream, inc, "write failed", true).await;
            }
            let _ = f.get_ref().sync_all().await;
        }
        let dir = inc.part.parent().map(Path::to_path_buf).unwrap_or_else(downloads_dir);
        let dest = unique_path(&dir, &inc.name);
        if let Err(e) = tokio::fs::rename(&inc.part, &dest).await {
            tracing::warn!("rename failed: {e}");
            return self.abort_incoming(stream, inc, "rename failed", false).await;
        }
        if let (Some(k), Some(store)) = (&inc.resume_key, self.store()) {
            store.forget_part(&inc.peer.id, k);
            // Part of a batch that may be sent again: remember it arrived.
            if let Some(bk) = inc.batch.and_then(|b| self.batch_info(b)).and_then(|b| b.key) {
                let done = resume::DoneFile { path: dest.clone(), size: inc.size, sha256: actual.clone() };
                store.update_batch(&inc.peer.id, &bk, |n| {
                    n.done.insert(k.clone(), done);
                });
            }
        }
        let secs = inc.started.elapsed().as_secs_f64();
        tracing::info!(
            stream = %stream, peer = %inc.peer.name, bytes = inc.size, secs = format!("{secs:.2}"),
            mb_per_s = format!("{:.1}", inc.size as f64 / secs.max(1e-6) / 1e6),
            "file received"
        );
        if let Some(b) = inc.batch {
            self.batch_file_done(b, inc.key, Outcome::Ok, inc.size, Some(dest), None);
            return;
        }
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
        // A deliberate end: the partial goes (a finished file never does).
        if inc.have.is_none() {
            let _ = tokio::fs::remove_file(&inc.part).await;
        }
        if let (Some(k), Some(store)) = (&inc.resume_key, self.store()) {
            store.forget_part(&inc.peer.id, k);
        }
        tracing::info!(stream = %stream, "incoming transfer aborted: {reason}");
        let Some(h) = self.host() else { return };
        if tell_peer {
            let _ = h.send(&inc.peer, ID, "cancel", json!({ "streamId": stream, "reason": reason })).await;
        }
        let why = incoming_failure_text(&inc.peer.name, reason);
        match inc.batch {
            Some(b) if reason == "cancelled by sender" => self.batch_stop(b, Some(why)),
            Some(b) => self.batch_file_done(b, inc.key, Outcome::Failed, inc.size, None, Some(why)),
            None => {
                self.finished(stream, "in", &inc.name, false, json!({ "error": reason }));
                h.notify(Notice { title: "File not received".into(), body: format!("{}. {why}", inc.name), reveal: None, ..Default::default() });
            }
        }
    }

    /// Drop transfers whose connection is gone. A file of a batch isn't
    /// counted as failed: the phone re-offers it after reconnecting, and a
    /// batch whose sender goes quiet is given up by its watchdog. A partial
    /// with a `resumeKey` is kept, so that re-offer continues it.
    async fn drop_incoming(&self, pred: impl Fn(&Incoming) -> bool) {
        let dropped: Vec<(Uuid, Incoming)> = {
            let mut map = self.incoming.lock().await;
            let ids: Vec<Uuid> = map.iter().filter(|(_, i)| pred(i)).map(|(k, _)| *k).collect();
            ids.into_iter().filter_map(|id| map.remove(&id).map(|i| (id, i))).collect()
        };
        for (id, mut inc) in dropped {
            let keep = inc.resume_key.is_some() && inc.have.is_none();
            if let (true, Some(f)) = (keep, inc.file.as_mut()) {
                let _ = f.flush().await;
            }
            drop(inc.file.take());
            tracing::info!(stream = %id, peer = %inc.peer.name, received = inc.received, of = inc.size, kept = keep,
                "incoming transfer dropped (connection gone or plugin stopped)");
            if keep {
                if let (Some(k), Some(store)) = (&inc.resume_key, self.store()) {
                    // Refresh its age: it's kept for a day from now.
                    if let Some(note) = store.part(&inc.peer.id, k) {
                        store.put_part(note);
                    }
                }
            } else if inc.have.is_none() {
                let _ = tokio::fs::remove_file(&inc.part).await;
            }
            if inc.batch.is_none() {
                self.finished(id, "in", &inc.name, false, json!({ "error": "cancelled" }));
            }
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
        "Send files and folders in both directions at the full speed of your network, verified end to end. Received files are saved to the folder below."
    }

    async fn on_attach(&self, host: Arc<dyn PluginHost>) {
        let store = resume::Store::new(&host.data_dir());
        *self.shared.host.lock().unwrap() = Some(host);
        // Partials nobody came back for within a day.
        let gone = tokio::task::spawn_blocking(move || store.sweep(resume::KEEP)).await.unwrap_or(0);
        if gone > 0 {
            tracing::info!(gone, "removed expired resume notes");
        }
    }

    async fn on_detach(&self) {
        self.shared.cancel_outgoing(|_, _| true, Stop::User);
        self.shared.drop_incoming(|_| true).await;
        self.shared.queues.lock().unwrap().clear();
        self.shared.batches.lock().unwrap().clear();
        *self.shared.host.lock().unwrap() = None;
    }

    async fn on_peer_disconnected(&self, peer: &PeerRef) {
        let (id, conn) = (peer.id.clone(), peer.conn);
        self.shared.cancel_outgoing(|_, c| c.peer_id == id && c.peer_conn == conn, Stop::Gone);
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
                        Ok(body.get("offset").and_then(Value::as_u64).unwrap_or(0))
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
                let batch = self.shared.outgoing.lock().unwrap().get(&stream).filter(|c| c.peer_id == pid).and_then(|c| c.batch);
                if let Some(b) = batch {
                    self.shared.batch_stop(b, Some(format!("{} cancelled it.", peer.name)));
                }
                self.shared.cancel_outgoing(|id, c| *id == stream && c.peer_id == pid, Stop::User);
                let inc = {
                    let mut map = self.shared.incoming.lock().await;
                    // Not accepted yet: remember, so it's dropped, not accepted.
                    if let Some((p, cancelled)) = self.shared.answering.lock().unwrap().get_mut(&stream) {
                        if *p == peer.id {
                            *cancelled = true;
                        }
                    }
                    match map.get(&stream) {
                        Some(i) if i.peer.id == peer.id => map.remove(&stream),
                        _ => None,
                    }
                };
                if let Some(inc) = inc {
                    self.shared.abort_incoming(stream, inc, "cancelled by sender", false).await;
                }
                // Any stream of a receiving batch, even one that already
                // finished or isn't accepted yet: stop the whole batch and
                // drop whatever of it is still open.
                let in_batch = self
                    .shared
                    .batches
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|(_, b)| b.dir == "in" && b.peer_id == peer.id && b.streams.contains(&stream))
                    .map(|(id, _)| *id);
                if let Some(b) = in_batch {
                    self.shared.batch_stop(b, Some(format!("{} cancelled it.", peer.name)));
                    // Cancelled on purpose: nothing to continue later.
                    if let (Some(k), Some(store)) = (self.shared.batch_info(b).and_then(|i| i.key), self.shared.store()) {
                        store.forget_batch(&peer.id, &k);
                    }
                    let open: Vec<(Uuid, Incoming)> = {
                        let mut map = self.shared.incoming.lock().await;
                        let ids: Vec<Uuid> = map.iter().filter(|(_, i)| i.batch == Some(b)).map(|(k, _)| *k).collect();
                        ids.into_iter().filter_map(|s| map.remove(&s).map(|i| (s, i))).collect()
                    };
                    for (s, inc) in open {
                        self.shared.abort_incoming(s, inc, "cancelled by sender", false).await;
                    }
                }
            }
            other => tracing::debug!(peer = %peer.id, "ignoring files.{other}"),
        }
    }

    async fn on_chunk(&self, peer: &PeerRef, stream: Uuid, seq: u32, data: Bytes) {
        self.shared.on_chunk(peer, stream, seq, data).await;
    }

    /// `send {path | paths, peer?}`: queue files and folders for one peer (by
    /// id or name) or, if `peer` is omitted, for every connected peer. More
    /// than one file, or any folder, goes as one batch per peer.
    /// `cancel {streamId}`: stop a transfer or a whole batch (by its id).
    /// `transfers`: recent and running transfers.
    async fn command(&self, cmd: &str, args: Value) -> Result<Value> {
        let host = self.shared.host().ok_or_else(|| anyhow!("files plugin is disabled"))?;
        match cmd {
            "transfers" => {
                let recent = self.shared.recent.lock().unwrap();
                Ok(Value::Array(recent.iter().map(|(_, v)| v.clone()).collect()))
            }
            "send" => {
                let paths: Vec<PathBuf> = match (args.get("paths").and_then(Value::as_array), args.get("path").and_then(Value::as_str)) {
                    (Some(list), _) => list.iter().filter_map(Value::as_str).map(PathBuf::from).collect(),
                    (None, Some(p)) => vec![PathBuf::from(p)],
                    (None, None) => bail!("missing path"),
                };
                if paths.is_empty() {
                    bail!("missing path");
                }
                let peers = host.peers(ID);
                let targets: Vec<PeerRef> = match args.get("peer").and_then(Value::as_str) {
                    Some(sel) => peers.into_iter().filter(|p| p.id == sel || p.name.eq_ignore_ascii_case(sel)).collect(),
                    None => peers,
                };
                if targets.is_empty() {
                    bail!("No device is connected. Open ClipSync on your phone, on the same Wi-Fi as this Mac.");
                }
                let collected = tokio::task::spawn_blocking(move || collect(&paths)).await??;
                let queued: Vec<Value> = targets
                    .iter()
                    .map(|p| json!({ "peer": p.name, "streamId": self.shared.enqueue_collected(p, &collected) }))
                    .collect();
                Ok(json!({
                    "queued": queued, "name": collected.label, "files": collected.entries.len(), "bytes": collected.bytes,
                }))
            }
            "cancel" => {
                let id = stream_id(&args).ok_or_else(|| anyhow!("missing streamId"))?;
                if self.shared.batches.lock().unwrap().contains_key(&id) {
                    self.shared.cancel_batch(id).await;
                    return Ok(json!({ "ok": true }));
                }
                if let Some(f) = self.shared.jobs.lock().unwrap().get(&id) {
                    f.store(true, Ordering::SeqCst);
                }
                self.shared.cancel_outgoing(|s, c| *s == id || c.job == id, Stop::User);
                let inc = self.shared.incoming.lock().await.remove(&id);
                if let Some(inc) = inc {
                    self.shared.abort_incoming(id, inc, "cancelled", true).await;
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
    fn unique_dirs_keep_dots_in_names() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(unique_dir(d.path(), "my.photos"), d.path().join("my.photos"));
        std::fs::create_dir(d.path().join("my.photos")).unwrap();
        assert_eq!(unique_dir(d.path(), "my.photos"), d.path().join("my.photos (1)"));
    }

    #[test]
    fn relative_paths_are_sanitized() {
        assert_eq!(rel_dirs("Photos/2024/a.jpg"), vec!["Photos", "2024"]);
        assert_eq!(rel_dirs("a.jpg"), Vec::<String>::new());
        assert_eq!(rel_dirs("../../etc/x"), vec!["etc"]);
        assert_eq!(rel_dirs("/abs//./sub/../f"), vec!["abs", "sub"]);
        assert_eq!(rel_dirs("..hidden/f"), vec!["hidden"]);
        let deep = format!("{}f", "d/".repeat(40));
        assert_eq!(rel_dirs(&deep).len(), MAX_DEPTH);
    }

    #[test]
    fn folders_are_walked_in_order_skipping_hidden_and_links() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("Photos");
        std::fs::create_dir_all(root.join("b sub")).unwrap();
        std::fs::create_dir_all(root.join("empty")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".git/config"), "x").unwrap();
        std::fs::write(root.join(".DS_Store"), "x").unwrap();
        std::fs::write(root.join("A.jpg"), "aa").unwrap();
        std::fs::write(root.join("b sub/c.txt"), "ccc").unwrap();
        std::os::unix::fs::symlink(root.join("A.jpg"), root.join("link.jpg")).unwrap();

        let c = collect(std::slice::from_ref(&root)).unwrap();
        let rels: Vec<_> = c.entries.iter().map(|e| e.rel.clone().unwrap()).collect();
        assert_eq!(rels, vec!["Photos/A.jpg", "Photos/b sub/c.txt"]);
        assert_eq!((c.label.as_str(), c.bytes, c.is_batch, c.has_folder), ("Photos", 5, true, true));

        // A single file is not a batch; several are, labelled by count.
        let one = collect(&[root.join("A.jpg")]).unwrap();
        assert!(!one.is_batch);
        assert_eq!(one.entries[0].rel, None);
        let two = collect(&[root.join("A.jpg"), root.join("b sub")]).unwrap();
        assert_eq!((two.label.as_str(), two.entries.len(), two.is_batch), ("2 items", 2, true));

        assert!(collect(&[root.join("empty")]).unwrap_err().to_string().contains("no files"));
    }
}
