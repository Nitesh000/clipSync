//! Plugin API. Every feature (clipboard, files, external programs) is a
//! [`Plugin`]; the core only routes envelopes by `ns` and manages peers.

pub mod external;

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use anyhow::{bail, Result};
use async_trait::async_trait;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A connected peer as plugins see it. `conn` identifies the connection, so a
/// stale handle from before a reconnect can't send into the new one.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PeerRef {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub conn: u64,
}

/// One entry of `core.hello.plugins`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PluginDecl {
    pub id: String,
    pub v: u32,
}

#[derive(Debug, Clone, Default)]
pub struct Notice {
    pub title: String,
    pub body: String,
    /// Clicking the notification reveals this file in Finder.
    pub reveal: Option<PathBuf>,
    /// Clicking the notification opens the Transfers window.
    pub open_transfers: bool,
}

#[async_trait]
pub trait Plugin: Send + Sync {
    /// Equals the protocol `ns`.
    fn id(&self) -> &str;
    /// Protocol major version.
    fn version(&self) -> u32;
    fn title(&self) -> &str;
    fn description(&self) -> &str {
        ""
    }
    /// Built-ins with side effects the user must opt into return false.
    fn enabled_by_default(&self) -> bool {
        true
    }

    async fn on_attach(&self, _host: Arc<dyn PluginHost>) {}
    async fn on_peer_connected(&self, _peer: &PeerRef) {}
    async fn on_message(&self, peer: &PeerRef, ty: &str, body: serde_json::Value);
    /// Kind-0x02 chunks carry no `ns`, so every active plugin sees them and
    /// ignores stream ids it doesn't own.
    async fn on_chunk(&self, _peer: &PeerRef, _stream: Uuid, _seq: u32, _data: Bytes) {}
    async fn on_peer_disconnected(&self, _peer: &PeerRef) {}
    async fn on_detach(&self) {}

    /// Local commands from the tray, the UI, or the API socket
    /// (e.g. `files` / `send`, `clipboard` / `send`).
    async fn command(&self, cmd: &str, _args: serde_json::Value) -> Result<serde_json::Value> {
        bail!("plugin {} has no command {cmd:?}", self.id())
    }
}

#[async_trait]
pub trait PluginHost: Send + Sync {
    /// Connected peers where `plugin_id` is active.
    fn peers(&self, plugin_id: &str) -> Vec<PeerRef>;
    async fn send(&self, peer: &PeerRef, ns: &str, ty: &str, body: serde_json::Value) -> Result<()>;
    /// Awaits backpressure: resolves once the frame fits in the peer's send queue.
    async fn send_chunk(&self, peer: &PeerRef, stream: Uuid, seq: u32, data: Bytes) -> Result<()>;
    fn notify(&self, notice: Notice);
    /// Ask the user a yes/no question.
    async fn confirm(&self, title: &str, message: &str) -> bool;
    /// Push a UI event (`plugin` event with this topic/payload).
    fn emit(&self, plugin_id: &str, topic: &str, payload: serde_json::Value);
    fn config(&self) -> crate::core::identity::Config;
    /// Run another plugin's local command (e.g. an external plugin asking
    /// `files` to send a path instead of streaming bytes over stdio).
    async fn call_plugin(&self, plugin_id: &str, cmd: &str, args: serde_json::Value) -> Result<serde_json::Value>;
    /// Seal a frame with a paired peer's device key, for out-of-band use
    /// (e.g. fastlane's UDP beacon) when no connection to it may exist.
    fn seal_for(&self, peer_id: &str, plain: &crate::core::frame::Plain) -> Result<Vec<u8>>;
    /// Our WebSocket port.
    fn server_port(&self) -> u16;
    /// The app's private data folder (config, resume notes).
    fn data_dir(&self) -> std::path::PathBuf;
}

// ---------------------------------------------------------------------------
// Registry

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginInfo {
    pub id: String,
    pub title: String,
    pub description: String,
    pub version: u32,
    pub enabled: bool,
    pub builtin: bool,
}

struct Entry {
    plugin: Arc<dyn Plugin>,
    enabled: bool,
    builtin: bool,
}

#[derive(Default)]
pub struct Registry {
    entries: RwLock<Vec<Entry>>,
}

impl Registry {
    /// Adds a plugin, or replaces one with the same id. Returns false if the
    /// id is reserved or taken by a built-in.
    pub fn add(&self, plugin: Arc<dyn Plugin>, builtin: bool, enabled: bool) -> bool {
        let id = plugin.id().to_owned();
        if id == "core" || id.is_empty() {
            return false;
        }
        let mut e = self.entries.write().unwrap();
        if let Some(existing) = e.iter_mut().find(|x| x.plugin.id() == id) {
            if existing.builtin && !builtin {
                return false;
            }
            existing.plugin = plugin;
            existing.builtin = builtin;
            return true;
        }
        e.push(Entry { plugin, enabled, builtin });
        true
    }

    pub fn remove(&self, id: &str) -> Option<Arc<dyn Plugin>> {
        let mut e = self.entries.write().unwrap();
        let idx = e.iter().position(|x| x.plugin.id() == id)?;
        Some(e.remove(idx).plugin)
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn Plugin>> {
        self.entries.read().unwrap().iter().find(|x| x.plugin.id() == id).map(|x| x.plugin.clone())
    }

    pub fn enabled(&self, id: &str) -> Option<Arc<dyn Plugin>> {
        self.entries
            .read()
            .unwrap()
            .iter()
            .find(|x| x.enabled && x.plugin.id() == id)
            .map(|x| x.plugin.clone())
    }

    pub fn all_enabled(&self) -> Vec<Arc<dyn Plugin>> {
        self.entries.read().unwrap().iter().filter(|x| x.enabled).map(|x| x.plugin.clone()).collect()
    }

    /// Returns the previous state, or `None` if the plugin doesn't exist.
    pub fn set_enabled(&self, id: &str, enabled: bool) -> Option<bool> {
        let mut e = self.entries.write().unwrap();
        let entry = e.iter_mut().find(|x| x.plugin.id() == id)?;
        Some(std::mem::replace(&mut entry.enabled, enabled))
    }

    pub fn enabled_ids(&self) -> Vec<String> {
        self.entries.read().unwrap().iter().filter(|x| x.enabled).map(|x| x.plugin.id().to_owned()).collect()
    }

    /// What goes into `core.hello`.
    pub fn declarations(&self) -> Vec<PluginDecl> {
        self.entries
            .read()
            .unwrap()
            .iter()
            .filter(|x| x.enabled)
            .map(|x| PluginDecl { id: x.plugin.id().to_owned(), v: x.plugin.version() })
            .collect()
    }

    pub fn list(&self) -> Vec<PluginInfo> {
        self.entries
            .read()
            .unwrap()
            .iter()
            .map(|x| PluginInfo {
                id: x.plugin.id().to_owned(),
                title: x.plugin.title().to_owned(),
                description: x.plugin.description().to_owned(),
                version: x.plugin.version(),
                enabled: x.enabled,
                builtin: x.builtin,
            })
            .collect()
    }
}

/// Active plugins = same id and same major version on both sides.
pub fn intersect(ours: &[PluginDecl], theirs: &[PluginDecl]) -> Vec<String> {
    ours.iter().filter(|o| theirs.iter().any(|t| t.id == o.id && t.v == o.v)).map(|o| o.id.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intersection_requires_same_major() {
        let ours = vec![PluginDecl { id: "clipboard".into(), v: 1 }, PluginDecl { id: "files".into(), v: 1 }];
        let theirs = vec![PluginDecl { id: "files".into(), v: 2 }, PluginDecl { id: "clipboard".into(), v: 1 }];
        assert_eq!(intersect(&ours, &theirs), vec!["clipboard".to_string()]);
    }
}
