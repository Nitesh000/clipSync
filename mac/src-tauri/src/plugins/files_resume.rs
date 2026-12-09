//! Notes that let an interrupted transfer continue (PROTOCOL-NOTES.md →
//! "files v1 additions: resume").
//!
//! Only unfinished work is written down, one small JSON file each:
//! - `part-<h>.json`: a partial file kept after a dropped connection.
//! - `batch-<h>.json`: a batch that hasn't finished yet: the folders it made
//!   and the files that already arrived, so sending it again continues it.
//!
//! `<h>` is a hash of (peer id, key), so nothing the peer sends becomes a file
//! name. Notes untouched for [`KEEP`] are deleted with their partial file.
//! Finished files are never deleted.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::core::crypto::sha256_hex;

/// How long an untouched note (and its partial file) is kept.
pub const KEEP: Duration = Duration::from_secs(24 * 60 * 60);

/// A partial file kept after a dropped connection.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PartNote {
    pub peer: String,
    pub key: String,
    pub size: u64,
    pub part: PathBuf,
    pub name: String,
    pub touched: u64,
}

/// A file of an unfinished batch that already arrived.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DoneFile {
    pub path: PathBuf,
    pub size: u64,
    pub sha256: String,
}

/// An unfinished batch.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BatchNote {
    pub peer: String,
    pub key: String,
    /// Top-level folder in the offers → the folder made for it.
    pub roots: HashMap<String, PathBuf>,
    /// `resumeKey` → the finished file.
    pub done: HashMap<String, DoneFile>,
    pub touched: u64,
}

/// A valid `resumeKey` / `batch.key`: 16–128 chars of `[0-9a-z-]`.
pub fn valid_key(k: &str) -> bool {
    (16..=128).contains(&k.len()) && k.bytes().all(|b| b.is_ascii_digit() || b.is_ascii_lowercase() || b == b'-')
}

/// The first 32 hex chars of SHA-256(`text`).
pub fn short_hash(text: &str) -> String {
    sha256_hex(text.as_bytes())[..32].to_owned()
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(data_dir: &Path) -> Self {
        Self { dir: data_dir.join("resume") }
    }

    fn file(&self, kind: &str, peer: &str, key: &str) -> PathBuf {
        self.dir.join(format!("{kind}-{}.json", short_hash(&format!("{peer}\n{key}"))))
    }

    fn read<T: for<'de> Deserialize<'de>>(&self, path: &Path) -> Option<T> {
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()
    }

    fn write<T: Serialize>(&self, path: &Path, v: &T) {
        let res = std::fs::create_dir_all(&self.dir).and_then(|_| {
            let tmp = path.with_extension("tmp");
            std::fs::write(&tmp, serde_json::to_vec(v).unwrap_or_default())?;
            std::fs::rename(&tmp, path)
        });
        if let Err(e) = res {
            tracing::warn!("can't save resume note {}: {e}", path.display());
        }
    }

    // -- partial files --

    /// The kept partial for (peer, key), if it's still there.
    pub fn part(&self, peer: &str, key: &str) -> Option<PartNote> {
        let path = self.file("part", peer, key);
        let note: PartNote = self.read(&path)?;
        if note.peer != peer || note.key != key || !note.part.is_file() {
            let _ = std::fs::remove_file(&path);
            return None;
        }
        Some(note)
    }

    pub fn put_part(&self, mut note: PartNote) {
        note.touched = now_secs();
        self.write(&self.file("part", &note.peer, &note.key), &note);
    }

    /// Forget a partial (its file is the caller's business).
    pub fn forget_part(&self, peer: &str, key: &str) {
        let _ = std::fs::remove_file(self.file("part", peer, key));
    }

    // -- unfinished batches --

    pub fn batch(&self, peer: &str, key: &str) -> Option<BatchNote> {
        let note: BatchNote = self.read(&self.file("batch", peer, key))?;
        (note.peer == peer && note.key == key).then_some(note)
    }

    /// Change (or start) the note for (peer, key).
    pub fn update_batch(&self, peer: &str, key: &str, f: impl FnOnce(&mut BatchNote)) {
        let mut note = self.batch(peer, key).unwrap_or_else(|| BatchNote { peer: peer.into(), key: key.into(), ..Default::default() });
        f(&mut note);
        note.touched = now_secs();
        self.write(&self.file("batch", peer, key), &note);
    }

    pub fn forget_batch(&self, peer: &str, key: &str) {
        let _ = std::fs::remove_file(self.file("batch", peer, key));
    }

    /// Delete notes untouched for longer than `keep`, with their partial
    /// files. Returns how many notes went.
    pub fn sweep(&self, keep: Duration) -> usize {
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return 0 };
        let cutoff = now_secs().saturating_sub(keep.as_secs());
        let mut gone = 0;
        for e in entries.flatten() {
            let path = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            let touched = if name.starts_with("part-") {
                self.read::<PartNote>(&path).map(|n| (n.touched, Some(n.part)))
            } else if name.starts_with("batch-") {
                self.read::<BatchNote>(&path).map(|n| (n.touched, None))
            } else {
                None
            };
            match touched {
                Some((t, _)) if t >= cutoff => continue,
                Some((_, Some(part))) => {
                    let _ = std::fs::remove_file(part);
                }
                Some((_, None)) | None => {} // a batch note, or unreadable / leftover .tmp
            }
            if std::fs::remove_file(&path).is_ok() {
                gone += 1;
            }
        }
        gone
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_checked() {
        assert!(valid_key("0123456789abcdef"));
        assert!(valid_key(&"a".repeat(128)));
        assert!(!valid_key("short"));
        assert!(!valid_key(&"a".repeat(129)));
        assert!(!valid_key("../../etc/passwd-x"));
        assert!(!valid_key("ABCDEF0123456789"));
    }

    #[test]
    fn notes_round_trip_and_expire_with_their_partial() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let part = dir.path().join("movie.mp4.part");
        std::fs::write(&part, b"half").unwrap();
        let key = "0123456789abcdef0123";
        store.put_part(PartNote { peer: "p".into(), key: key.into(), size: 8, part: part.clone(), name: "movie.mp4".into(), touched: 0 });
        assert_eq!(store.part("p", key).unwrap().size, 8);
        assert!(store.part("other-peer", key).is_none(), "another peer can't see it");

        store.update_batch("p", key, |b| {
            b.roots.insert("Photos".into(), dir.path().join("Photos"));
        });
        assert!(store.batch("p", key).unwrap().roots.contains_key("Photos"));

        assert_eq!(store.sweep(KEEP), 0, "fresh notes stay");
        // Age them.
        for kind in ["part", "batch"] {
            let f = store.file(kind, "p", key);
            let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
            v["touched"] = 1.into();
            std::fs::write(&f, serde_json::to_vec(&v).unwrap()).unwrap();
        }
        assert_eq!(store.sweep(KEEP), 2);
        assert!(!part.exists(), "expired partial file is deleted");
        assert!(store.part("p", key).is_none() && store.batch("p", key).is_none());
    }

    #[test]
    fn a_missing_partial_file_drops_its_note() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let key = "0123456789abcdef0123";
        store.put_part(PartNote { peer: "p".into(), key: key.into(), size: 8, part: dir.path().join("gone.part"), name: "gone".into(), touched: 0 });
        assert!(store.part("p", key).is_none());
        assert_eq!(std::fs::read_dir(dir.path().join("resume")).unwrap().count(), 0);
    }
}
