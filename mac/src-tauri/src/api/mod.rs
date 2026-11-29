//! Local control API: newline-delimited JSON-RPC 2.0 on a Unix socket
//! (`~/Library/Application Support/ClipSync/api.sock`, mode 0600).
//!
//! Methods: `status`, `devices.list`, `files.send {path, peer?}`,
//! `clipboard.send {text?}`, `plugins.list`, `plugins.enable {id}`,
//! `plugins.disable {id}`, `pair.start {host?}`, `pair.cancel`,
//! `plugin.command {id, cmd, args}`.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

use crate::core::Core;
use crate::plugin::external;

/// `$CLIPSYNC_SOCKET`, else `<data dir>/api.sock`. Unix socket paths are
/// limited to 104 bytes; past that, fall back to `/tmp/clipsync-<uid>.sock`.
/// (The CLI applies the same rules.)
pub fn socket_path() -> PathBuf {
    if let Some(p) = std::env::var_os("CLIPSYNC_SOCKET") {
        return PathBuf::from(p);
    }
    let p = crate::core::identity::data_dir().join("api.sock");
    if p.as_os_str().len() < 100 {
        p
    } else {
        // Too long for a Unix socket path. Fall back to /tmp, unique per
        // data folder so two instances with different CLIPSYNC_HOMEs don't
        // collide. The CLI (cli/src/main.rs) computes the same name.
        // SAFETY: getuid has no preconditions.
        PathBuf::from(format!("/tmp/clipsync-{}-{:08x}.sock", unsafe { libc_getuid() }, short_hash(p.as_os_str().as_encoded_bytes())))
    }
}

/// FNV-1a, folded to 32 bits. Stable across builds (unlike `DefaultHasher`).
pub fn short_hash(bytes: &[u8]) -> u32 {
    let h = bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3));
    (h ^ (h >> 32)) as u32
}

extern "C" {
    #[link_name = "getuid"]
    fn libc_getuid() -> u32;
}

/// Bind the socket (replacing a stale one) and serve until the task is dropped.
pub fn serve(core: Core, path: &Path) -> Result<tokio::task::JoinHandle<()>> {
    if path.exists() {
        // Refuse to steal the socket from a running instance.
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            return Err(anyhow!("another ClipSync is already serving {}", path.display()));
        }
        std::fs::remove_file(path)?;
    }
    let listener = UnixListener::bind(path)?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    tracing::info!("API socket at {}", path.display());
    Ok(tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    tokio::spawn(client(core.clone(), stream));
                }
                Err(e) => {
                    tracing::warn!("api accept: {e}");
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                }
            }
        }
    }))
}

async fn client(core: Core, stream: UnixStream) {
    let (r, mut w) = stream.into_split();
    let mut lines = BufReader::new(r).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(req) => {
                let id = req.get("id").cloned().unwrap_or(Value::Null);
                let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                let params = req.get("params").cloned().unwrap_or(json!({}));
                match call(&core, method, params).await {
                    Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                    Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": format!("{e:#}") } }),
                }
            }
            Err(e) => json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": e.to_string() } }),
        };
        let mut out = reply.to_string();
        out.push('\n');
        if w.write_all(out.as_bytes()).await.is_err() {
            break;
        }
    }
}

fn str_param<'a>(p: &'a Value, k: &str) -> Result<&'a str> {
    p.get(k).and_then(Value::as_str).ok_or_else(|| anyhow!("missing param {k:?}"))
}

pub async fn call(core: &Core, method: &str, p: Value) -> Result<Value> {
    Ok(match method {
        "status" => json!({
            "id": core.identity().device_id(),
            "name": core.identity().name(),
            "port": core.port(),
            "addresses": core.addresses(),
            "connected": core.connected_count(),
        }),
        "devices.list" => serde_json::to_value(core.devices())?,
        "files.send" => core.plugin_command("files", "send", p).await?,
        "clipboard.send" => core.plugin_command("clipboard", "send", p).await?,
        "plugins.list" => {
            external::sync(core, &external::plugins_dir()).await;
            serde_json::to_value(core.plugins())?
        }
        "plugins.enable" | "plugins.disable" => {
            let id = str_param(&p, "id")?;
            core.set_plugin_enabled(id, method == "plugins.enable").await?;
            json!({ "ok": true })
        }
        "pair.start" => serde_json::to_value(core.start_pairing_with_host(p.get("host").and_then(Value::as_str)))?,
        "pair.cancel" => {
            core.cancel_pairing();
            json!({ "ok": true })
        }
        "plugin.command" => {
            let id = str_param(&p, "id")?;
            let cmd = str_param(&p, "cmd")?;
            core.plugin_command(id, cmd, p.get("args").cloned().unwrap_or(json!({}))).await?
        }
        other => return Err(anyhow!("unknown method {other:?}")),
    })
}
