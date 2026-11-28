//! Own identity, JSON config, and peer keys (Keychain).
//!
//! Keys never go in the JSON config. Config lives in
//! `~/Library/Application Support/ClipSync/config.json` (override the directory
//! with `CLIPSYNC_HOME`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::crypto::{b64url, b64url_decode, KeyBytes, KEY_LEN};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PeerRecord {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub paired_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub device_id: String,
    pub name: String,
    /// `None` = never configured → every built-in plugin is enabled.
    pub enabled_plugins: Option<Vec<String>>,
    pub peers: Vec<PeerRecord>,
    /// Accept incoming files without asking.
    pub files_auto_accept: bool,
    /// Where received files go. `None` = `~/Downloads`.
    pub download_dir: Option<PathBuf>,
    /// The port we last listened on; reused so "connect by IP" stays stable.
    pub last_port: u16,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            device_id: uuid::Uuid::new_v4().to_string(),
            name: default_device_name(),
            enabled_plugins: None,
            peers: Vec::new(),
            files_auto_accept: true,
            download_dir: None,
            last_port: 0,
        }
    }
}

fn default_device_name() -> String {
    // "Yuu's MacBook Pro" rather than "Yuus-MacBook-Pro.local".
    if let Ok(out) = std::process::Command::new("/usr/sbin/scutil").args(["--get", "ComputerName"]).output() {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if out.status.success() && !s.is_empty() {
            return s;
        }
    }
    hostname::get()
        .ok()
        .and_then(|h| h.into_string().ok())
        .map(|h| h.trim_end_matches(".local").to_owned())
        .unwrap_or_else(|| "Mac".into())
}

pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("CLIPSYNC_HOME") {
        return PathBuf::from(dir);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| "/tmp".into());
    home.join("Library/Application Support/ClipSync")
}

pub fn downloads_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| "/tmp".into());
    home.join("Downloads")
}

// ---------------------------------------------------------------------------
// Key storage

pub trait KeyStore: Send + Sync {
    fn get(&self, peer_id: &str) -> Option<KeyBytes>;
    fn set(&self, peer_id: &str, key: &KeyBytes) -> Result<()>;
    fn delete(&self, peer_id: &str) -> Result<()>;
}

fn parse_key(s: &str) -> Option<KeyBytes> {
    b64url_decode(s).and_then(|v| <[u8; KEY_LEN]>::try_from(v.as_slice()).ok())
}

/// macOS Keychain, one generic-password item per peer.
pub struct KeychainStore {
    service: String,
}

impl KeychainStore {
    pub fn new(service: impl Into<String>) -> Self {
        Self { service: service.into() }
    }
    fn entry(&self, peer_id: &str) -> keyring::Result<keyring::Entry> {
        keyring::Entry::new(&self.service, peer_id)
    }
}

impl KeyStore for KeychainStore {
    fn get(&self, peer_id: &str) -> Option<KeyBytes> {
        let pw = self.entry(peer_id).ok()?.get_password().ok()?;
        parse_key(&pw)
    }
    fn set(&self, peer_id: &str, key: &KeyBytes) -> Result<()> {
        self.entry(peer_id)?.set_password(&b64url(key)).context("saving key to Keychain")
    }
    fn delete(&self, peer_id: &str) -> Result<()> {
        match self.entry(peer_id)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e).context("deleting key from Keychain"),
        }
    }
}

/// In-memory store for tests.
#[derive(Default)]
pub struct MemoryStore(Mutex<HashMap<String, KeyBytes>>);

impl KeyStore for MemoryStore {
    fn get(&self, peer_id: &str) -> Option<KeyBytes> {
        self.0.lock().unwrap().get(peer_id).copied()
    }
    fn set(&self, peer_id: &str, key: &KeyBytes) -> Result<()> {
        self.0.lock().unwrap().insert(peer_id.into(), *key);
        Ok(())
    }
    fn delete(&self, peer_id: &str) -> Result<()> {
        self.0.lock().unwrap().remove(peer_id);
        Ok(())
    }
}

/// Development-only file store (`keys.json`, mode 0600), enabled with
/// `CLIPSYNC_DEV_KEYSTORE=1`. Unsigned debug builds change their code
/// signature on every rebuild, which makes the Keychain re-prompt; this avoids
/// that while iterating. Never use it for a real install.
pub struct DevFileStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl DevFileStore {
    pub fn new(dir: &Path) -> Self {
        Self { path: dir.join("keys.dev.json"), lock: Mutex::new(()) }
    }
    fn load(&self) -> HashMap<String, String> {
        std::fs::read(&self.path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }
    fn store(&self, map: &HashMap<String, String>) -> Result<()> {
        write_private(&self.path, &serde_json::to_vec_pretty(map)?)
    }
}

impl KeyStore for DevFileStore {
    fn get(&self, peer_id: &str) -> Option<KeyBytes> {
        let _g = self.lock.lock().unwrap();
        self.load().get(peer_id).and_then(|s| parse_key(s))
    }
    fn set(&self, peer_id: &str, key: &KeyBytes) -> Result<()> {
        let _g = self.lock.lock().unwrap();
        let mut m = self.load();
        m.insert(peer_id.into(), b64url(key));
        self.store(&m)
    }
    fn delete(&self, peer_id: &str) -> Result<()> {
        let _g = self.lock.lock().unwrap();
        let mut m = self.load();
        m.remove(peer_id);
        self.store(&m)
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("tmp");
    {
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

// ---------------------------------------------------------------------------

pub struct Identity {
    dir: PathBuf,
    config: Mutex<Config>,
    keys: Arc<dyn KeyStore>,
}

impl Identity {
    /// Load (or create) config in `dir`, using `keys` for peer keys.
    pub fn load(dir: PathBuf, keys: Arc<dyn KeyStore>) -> Result<Self> {
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join("config.json");
        let config = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("parsing config.json")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
            Err(e) => return Err(e).context("reading config.json"),
        };
        let me = Self { dir, config: Mutex::new(config), keys };
        me.save()?;
        Ok(me)
    }

    /// Keychain normally; the dev file store when `CLIPSYNC_DEV_KEYSTORE=1`.
    pub fn default_keystore(dir: &Path) -> Arc<dyn KeyStore> {
        if std::env::var("CLIPSYNC_DEV_KEYSTORE").as_deref() == Ok("1") {
            tracing::warn!("using the development file keystore (CLIPSYNC_DEV_KEYSTORE=1)");
            Arc::new(DevFileStore::new(dir))
        } else {
            Arc::new(KeychainStore::new("in.thecodingant.clipsync"))
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn config(&self) -> MutexGuard<'_, Config> {
        self.config.lock().unwrap()
    }

    pub fn snapshot(&self) -> Config {
        self.config().clone()
    }

    /// Mutate the config and persist it.
    pub fn update<R>(&self, f: impl FnOnce(&mut Config) -> R) -> Result<R> {
        let (r, bytes) = {
            let mut c = self.config();
            let r = f(&mut c);
            (r, serde_json::to_vec_pretty(&*c)?)
        };
        write_private(&self.dir.join("config.json"), &bytes)?;
        Ok(r)
    }

    pub fn save(&self) -> Result<()> {
        self.update(|_| ())
    }

    pub fn device_id(&self) -> String {
        self.config().device_id.clone()
    }

    pub fn name(&self) -> String {
        self.config().name.clone()
    }

    pub fn peer(&self, id: &str) -> Option<PeerRecord> {
        self.config().peers.iter().find(|p| p.id == id).cloned()
    }

    /// Key for a paired peer. A peer must be in the config *and* have a key.
    pub fn peer_key(&self, id: &str) -> Option<KeyBytes> {
        self.peer(id)?;
        self.keys.get(id)
    }

    pub fn add_peer(&self, record: PeerRecord, key: &KeyBytes) -> Result<()> {
        self.keys.set(&record.id, key)?;
        self.update(|c| {
            c.peers.retain(|p| p.id != record.id);
            c.peers.push(record);
        })
    }

    pub fn remove_peer(&self, id: &str) -> Result<bool> {
        self.keys.delete(id)?;
        self.update(|c| {
            let before = c.peers.len();
            c.peers.retain(|p| p.id != id);
            before != c.peers.len()
        })
    }

    pub fn rename_peer(&self, id: &str, name: &str) -> Result<bool> {
        self.update(|c| match c.peers.iter_mut().find(|p| p.id == id) {
            Some(p) => {
                p.name = name.to_owned();
                true
            }
            None => false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_persists_and_keys_stay_out_of_it() {
        let dir = tempfile::tempdir().unwrap();
        let keys: Arc<dyn KeyStore> = Arc::new(MemoryStore::default());
        let id = Identity::load(dir.path().into(), keys.clone()).unwrap();
        let key = [7u8; 32];
        id.add_peer(PeerRecord { id: "p1".into(), name: "Pixel".into(), platform: "android".into(), paired_at: 1 }, &key)
            .unwrap();
        let device_id = id.device_id();
        drop(id);

        let raw = std::fs::read_to_string(dir.path().join("config.json")).unwrap();
        assert!(!raw.contains(&b64url(&key)));

        let id = Identity::load(dir.path().into(), keys).unwrap();
        assert_eq!(id.device_id(), device_id);
        assert_eq!(id.peer_key("p1"), Some(key));
        assert!(id.remove_peer("p1").unwrap());
        assert_eq!(id.peer_key("p1"), None);
    }
}
