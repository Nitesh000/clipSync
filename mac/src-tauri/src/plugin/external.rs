//! Phase 2: external plugins as subprocesses, in any language.
//!
//! `~/Library/Application Support/ClipSync/plugins/<id>/plugin.json`:
//! `{ "id": "battery", "version": 1, "title": "Battery", "exec": "./battery", "args": [] }`
//!
//! Newline-delimited JSON-RPC 2.0 over stdin/stdout (stderr goes to our log).
//!
//! host → plugin notifications: `attach {id, peers}`, `peerConnected {peer}`,
//!   `peerDisconnected {peer}`, `message {peer, type, body}`,
//!   `chunk {peer, stream, seq, data(base64)}`, `detach`.
//! host → plugin requests: `command {cmd, args}` (from the CLI / API).
//! plugin → host requests: `send {peer, type, body}`, `sendChunk {peer, stream, seq, data}`,
//!   `sendFile {path, peer?}` (big files: hand over a path, not bytes),
//!   `notify {title, body}`, `peers`.
//!
//! `peer` arguments may be the peer object from a notification or a bare id.
//! A crashed plugin is restarted with exponential backoff (1 s … 30 s);
//! messages for it are dropped while it is down.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use bytes::Bytes;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use super::{Notice, PeerRef, Plugin, PluginHost};

#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    pub id: String,
    pub version: u32,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub exec: String,
    #[serde(default)]
    pub args: Vec<String>,
}

pub fn plugins_dir() -> PathBuf {
    crate::core::identity::data_dir().join("plugins")
}

/// Read every `<dir>/<id>/plugin.json`. Bad manifests are logged and skipped.
pub fn scan(dir: &Path) -> Vec<(Manifest, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else { return vec![] };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let pdir = entry.path();
        let mpath = pdir.join("plugin.json");
        let Ok(bytes) = std::fs::read(&mpath) else { continue };
        match serde_json::from_slice::<Manifest>(&bytes) {
            Ok(m) if valid_id(&m.id) => out.push((m, pdir)),
            Ok(m) => tracing::warn!("{}: invalid plugin id {:?}", mpath.display(), m.id),
            Err(e) => tracing::warn!("{}: {e}", mpath.display()),
        }
    }
    out.sort_by(|a, b| a.0.id.cmp(&b.0.id));
    out
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id != "core"
        && id.len() <= 64
        && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_' || c == '.')
}

/// `./x` and `x/y` resolve against the plugin folder; bare names via `PATH`.
fn resolve_exec(dir: &Path, exec: &str) -> PathBuf {
    if exec.contains('/') {
        let p = Path::new(exec);
        if p.is_absolute() {
            p.into()
        } else {
            dir.join(p)
        }
    } else {
        let path = std::env::var_os("PATH").unwrap_or_default();
        std::env::split_paths(&path)
            .chain(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from))
            .map(|d| d.join(exec))
            .find(|p| p.is_file())
            .unwrap_or_else(|| exec.into())
    }
}

// ---------------------------------------------------------------------------

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

#[derive(Default)]
struct Running {
    /// Lines to the current process's stdin. `None` while (re)starting.
    stdin: Option<mpsc::Sender<String>>,
    supervisor: Option<tokio::task::JoinHandle<()>>,
    host: Option<Arc<dyn PluginHost>>,
}

pub struct ExternalPlugin {
    manifest: Manifest,
    dir: PathBuf,
    state: Arc<Mutex<Running>>,
    pending: Pending,
    next_id: AtomicU64,
}

impl ExternalPlugin {
    pub fn new(manifest: Manifest, dir: PathBuf) -> Self {
        Self { manifest, dir, state: Arc::default(), pending: Arc::default(), next_id: AtomicU64::new(1) }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn notify_plugin(&self, method: &str, params: Value) {
        let tx = self.state.lock().unwrap().stdin.clone();
        if let Some(tx) = tx {
            let line = json!({ "jsonrpc": "2.0", "method": method, "params": params }).to_string();
            if tx.try_send(line).is_err() {
                tracing::debug!(plugin = %self.manifest.id, "dropping {method}: plugin is busy or down");
            }
        }
    }
}

async fn supervise(manifest: Manifest, dir: PathBuf, host: Arc<dyn PluginHost>, state: Arc<Mutex<Running>>, pending: Pending) {
    let mut backoff = Duration::from_secs(1);
    loop {
        let started = std::time::Instant::now();
        match run_once(&manifest, &dir, &host, &state, &pending).await {
            Ok(status) => tracing::warn!(plugin = %manifest.id, "exited with {status}"),
            Err(e) => tracing::warn!(plugin = %manifest.id, "failed to start: {e:#}"),
        }
        state.lock().unwrap().stdin = None;
        for (_, tx) in pending.lock().unwrap().drain() {
            let _ = tx.send(Err("plugin exited".into()));
        }
        if started.elapsed() > Duration::from_secs(60) {
            backoff = Duration::from_secs(1); // It ran fine for a while.
        }
        host.emit(&manifest.id, "crashed", json!({ "restartInMs": backoff.as_millis() as u64 }));
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
}

async fn run_once(
    manifest: &Manifest,
    dir: &Path,
    host: &Arc<dyn PluginHost>,
    state: &Arc<Mutex<Running>>,
    pending: &Pending,
) -> Result<std::process::ExitStatus> {
    let exe = resolve_exec(dir, &manifest.exec);
    let mut child = Command::new(&exe)
        .args(&manifest.args)
        .current_dir(dir)
        .env("CLIPSYNC_PLUGIN_ID", &manifest.id)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("spawning {}", exe.display()))?;
    tracing::info!(plugin = %manifest.id, pid = child.id(), "started");

    let mut stdin = child.stdin.take().expect("piped");
    let stdout = child.stdout.take().expect("piped");
    let stderr = child.stderr.take().expect("piped");

    let (tx, mut rx) = mpsc::channel::<String>(256);
    let writer = tokio::spawn(async move {
        while let Some(mut line) = rx.recv().await {
            line.push('\n');
            if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                break;
            }
        }
    });
    let id = manifest.id.clone();
    let logger = tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(l)) = lines.next_line().await {
            tracing::info!(plugin = %id, "{l}");
        }
    });

    let peers = host.peers(&manifest.id);
    let attach = json!({ "jsonrpc": "2.0", "method": "attach", "params": { "id": manifest.id, "peers": peers } });
    let _ = tx.send(attach.to_string()).await;
    state.lock().unwrap().stdin = Some(tx.clone());

    let mut lines = BufReader::new(stdout).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(_) => {
                tracing::debug!(plugin = %manifest.id, "non-JSON stdout line ignored");
                continue;
            }
        };
        if msg.get("method").is_some() {
            // A request or notification from the plugin. Handle concurrently
            // so a slow `sendFile` doesn't stall `notify`.
            let (host, tx, mid) = (host.clone(), tx.clone(), manifest.id.clone());
            tokio::spawn(async move {
                let id = msg.get("id").cloned();
                let method = msg["method"].as_str().unwrap_or("").to_owned();
                let res = handle_call(&mid, &host, &method, msg.get("params").cloned().unwrap_or(Value::Null)).await;
                if let Some(id) = id {
                    let reply = match res {
                        Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
                        Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": format!("{e:#}") } }),
                    };
                    let _ = tx.send(reply.to_string()).await;
                }
            });
        } else if let Some(id) = msg.get("id").and_then(Value::as_u64) {
            if let Some(waiter) = pending.lock().unwrap().remove(&id) {
                let r = match msg.get("error") {
                    Some(e) => Err(e.get("message").and_then(Value::as_str).unwrap_or("error").to_owned()),
                    None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
                };
                let _ = waiter.send(r);
            }
        }
    }
    drop(tx);
    let status = child.wait().await?;
    writer.abort();
    logger.abort();
    Ok(status)
}

fn resolve_peer(host: &Arc<dyn PluginHost>, plugin_id: &str, v: Option<&Value>) -> Result<PeerRef> {
    let v = v.ok_or_else(|| anyhow!("missing peer"))?;
    let id = v.as_str().or_else(|| v.get("id").and_then(Value::as_str)).ok_or_else(|| anyhow!("bad peer"))?;
    host.peers(plugin_id).into_iter().find(|p| p.id == id).ok_or_else(|| anyhow!("peer {id} is not connected"))
}

async fn handle_call(plugin_id: &str, host: &Arc<dyn PluginHost>, method: &str, p: Value) -> Result<Value> {
    match method {
        "send" => {
            let peer = resolve_peer(host, plugin_id, p.get("peer"))?;
            let ty = p.get("type").and_then(Value::as_str).ok_or_else(|| anyhow!("missing type"))?;
            host.send(&peer, plugin_id, ty, p.get("body").cloned().unwrap_or(json!({}))).await?;
            Ok(json!(true))
        }
        "sendChunk" => {
            use base64::Engine;
            let peer = resolve_peer(host, plugin_id, p.get("peer"))?;
            let stream: Uuid = p.get("stream").and_then(Value::as_str).ok_or_else(|| anyhow!("missing stream"))?.parse()?;
            let seq = p.get("seq").and_then(Value::as_u64).ok_or_else(|| anyhow!("missing seq"))? as u32;
            let data = base64::engine::general_purpose::STANDARD
                .decode(p.get("data").and_then(Value::as_str).unwrap_or(""))
                .context("data must be base64")?;
            host.send_chunk(&peer, stream, seq, Bytes::from(data)).await?;
            Ok(json!(true))
        }
        "sendFile" => host.call_plugin("files", "send", p).await,
        "notify" => {
            host.notify(Notice {
                title: p.get("title").and_then(Value::as_str).unwrap_or("").to_owned(),
                body: p.get("body").and_then(Value::as_str).unwrap_or("").to_owned(),
                reveal: None,
                ..Default::default()
            });
            Ok(json!(true))
        }
        "peers" => Ok(serde_json::to_value(host.peers(plugin_id))?),
        other => bail!("unknown method {other:?}"),
    }
}

#[async_trait]
impl Plugin for ExternalPlugin {
    fn id(&self) -> &str {
        &self.manifest.id
    }
    fn version(&self) -> u32 {
        self.manifest.version
    }
    fn title(&self) -> &str {
        &self.manifest.title
    }
    fn description(&self) -> &str {
        &self.manifest.description
    }

    async fn on_attach(&self, host: Arc<dyn PluginHost>) {
        let sup = tokio::spawn(supervise(
            self.manifest.clone(),
            self.dir.clone(),
            host.clone(),
            self.state.clone(),
            self.pending.clone(),
        ));
        let mut st = self.state.lock().unwrap();
        st.supervisor = Some(sup);
        st.host = Some(host);
    }

    async fn on_detach(&self) {
        let (tx, sup) = {
            let mut st = self.state.lock().unwrap();
            st.host = None;
            (st.stdin.take(), st.supervisor.take())
        };
        if let Some(tx) = tx {
            let line = json!({ "jsonrpc": "2.0", "method": "detach", "params": {} }).to_string();
            let _ = tx.send(line).await;
            tokio::time::sleep(Duration::from_millis(300)).await; // grace period
        }
        // Aborting the supervisor drops the Child → kill_on_drop.
        if let Some(sup) = sup {
            sup.abort();
        }
    }

    async fn on_peer_connected(&self, peer: &PeerRef) {
        self.notify_plugin("peerConnected", json!({ "peer": peer }));
    }

    async fn on_peer_disconnected(&self, peer: &PeerRef) {
        self.notify_plugin("peerDisconnected", json!({ "peer": peer }));
    }

    async fn on_message(&self, peer: &PeerRef, ty: &str, body: Value) {
        self.notify_plugin("message", json!({ "peer": peer, "type": ty, "body": body }));
    }

    async fn on_chunk(&self, peer: &PeerRef, stream: Uuid, seq: u32, data: Bytes) {
        use base64::Engine;
        let data = base64::engine::general_purpose::STANDARD.encode(&data);
        self.notify_plugin("chunk", json!({ "peer": peer, "stream": stream, "seq": seq, "data": data }));
    }

    async fn command(&self, cmd: &str, args: Value) -> Result<Value> {
        let tx = self.state.lock().unwrap().stdin.clone().ok_or_else(|| anyhow!("plugin is not running"))?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (wtx, wrx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, wtx);
        let req = json!({ "jsonrpc": "2.0", "id": id, "method": "command", "params": { "cmd": cmd, "args": args } });
        tx.send(req.to_string()).await.map_err(|_| anyhow!("plugin is not running"))?;
        match tokio::time::timeout(Duration::from_secs(30), wrx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(e))) => bail!("{e}"),
            Ok(Err(_)) => bail!("plugin exited"),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                bail!("plugin did not answer")
            }
        }
    }
}

/// Make the registry match the plugins folder: add new ones (disabled until
/// toggled on), drop ones whose folder is gone. Built-ins are never touched.
pub async fn sync(core: &crate::core::Core, dir: &Path) {
    let found = scan(dir);
    let known: Vec<_> = core.plugins().into_iter().filter(|p| !p.builtin).map(|p| p.id).collect();
    for id in &known {
        if !found.iter().any(|(m, _)| &m.id == id) {
            tracing::info!(plugin = %id, "plugin folder removed");
            core.remove_plugin(id).await;
        }
    }
    for (m, pdir) in found {
        if known.contains(&m.id) {
            continue;
        }
        tracing::info!(plugin = %m.id, "found external plugin");
        core.add_plugin(Arc::new(ExternalPlugin::new(m, pdir)), false).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_manifests_and_rejects_bad_ids() {
        let d = tempfile::tempdir().unwrap();
        for (dir, id) in [("good", "battery"), ("bad", "core"), ("worse", "Has Space")] {
            std::fs::create_dir(d.path().join(dir)).unwrap();
            std::fs::write(
                d.path().join(dir).join("plugin.json"),
                json!({ "id": id, "version": 1, "title": "T", "exec": "./x" }).to_string(),
            )
            .unwrap();
        }
        let found = scan(d.path());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0.id, "battery");
        assert_eq!(resolve_exec(&found[0].1, "./x"), found[0].1.join("./x"));
    }
}
