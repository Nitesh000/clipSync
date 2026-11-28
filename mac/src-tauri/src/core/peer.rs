//! Per-connection peer state: outgoing queue, negotiated plugins, replay window.

use std::collections::{HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::Mutex;

use bytes::Bytes;
use tokio::sync::mpsc;

use super::crypto::Cipher;
use super::frame::{now_ms, Envelope, Plain};
use crate::plugin::{PeerRef, PluginDecl};

pub const MAX_CLOCK_SKEW_MS: i64 = 120_000;
pub const REPLAY_WINDOW: usize = 256;

#[derive(Debug)]
pub enum Outgoing {
    /// Already sealed by the sending task, so encryption runs in parallel
    /// with socket writes instead of inside the I/O loop.
    Sealed(Bytes),
    Close(u16, &'static str),
}

#[derive(Default)]
pub struct NegotiatedState {
    pub hello_received: bool,
    pub remote_plugins: Vec<PluginDecl>,
    pub active: HashSet<String>,
}

pub struct Conn {
    pub peer: PeerRef,
    pub addr: SocketAddr,
    pub connected_at: i64,
    tx: mpsc::Sender<Outgoing>,
    cipher: std::sync::Arc<Cipher>,
    pub state: Mutex<NegotiatedState>,
}

impl Conn {
    pub fn new(peer: PeerRef, addr: SocketAddr, tx: mpsc::Sender<Outgoing>, cipher: std::sync::Arc<Cipher>) -> Self {
        Self { peer, addr, connected_at: now_ms(), tx, cipher, state: Mutex::default() }
    }

    pub fn is_active(&self, ns: &str) -> bool {
        self.state.lock().unwrap().active.contains(ns)
    }

    pub fn active(&self) -> Vec<String> {
        let mut v: Vec<_> = self.state.lock().unwrap().active.iter().cloned().collect();
        v.sort();
        v
    }

    pub async fn send(&self, plain: Plain) -> anyhow::Result<()> {
        if self.tx.is_closed() {
            anyhow::bail!("peer disconnected");
        }
        let sealed = Bytes::from(self.cipher.seal_plain(&plain));
        self.tx.send(Outgoing::Sealed(sealed)).await.map_err(|_| anyhow::anyhow!("peer disconnected"))
    }

    pub async fn send_envelope(&self, env: Envelope) -> anyhow::Result<()> {
        self.send(Plain::Envelope(env)).await
    }

    pub fn close(&self, code: u16, reason: &'static str) {
        // try_send: never block the caller; if the queue is full, the
        // connection is wedged anyway and the ping timeout will reap it.
        let _ = self.tx.try_send(Outgoing::Close(code, reason));
    }
}

/// Remembers the last N envelope ids and rejects stale timestamps.
pub struct ReplayGuard {
    order: VecDeque<String>,
    seen: HashSet<String>,
}

impl Default for ReplayGuard {
    fn default() -> Self {
        Self { order: VecDeque::with_capacity(REPLAY_WINDOW), seen: HashSet::with_capacity(REPLAY_WINDOW) }
    }
}

impl ReplayGuard {
    /// True if the envelope should be processed.
    pub fn accept(&mut self, env: &Envelope) -> bool {
        self.accept_at(env, now_ms())
    }

    pub fn accept_at(&mut self, env: &Envelope, now: i64) -> bool {
        if (env.ts - now).abs() > MAX_CLOCK_SKEW_MS {
            return false;
        }
        if self.seen.contains(&env.id) {
            return false;
        }
        if self.order.len() == REPLAY_WINDOW {
            if let Some(old) = self.order.pop_front() {
                self.seen.remove(&old);
            }
        }
        self.order.push_back(env.id.clone());
        self.seen.insert(env.id.clone());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(id: &str, ts: i64) -> Envelope {
        Envelope { id: id.into(), ns: "x".into(), ty: "y".into(), ts, body: serde_json::Value::Null }
    }

    #[test]
    fn rejects_replays_and_skew() {
        let mut g = ReplayGuard::default();
        let now = 1_000_000_000;
        assert!(g.accept_at(&env("a", now), now));
        assert!(!g.accept_at(&env("a", now), now));
        assert!(!g.accept_at(&env("b", now - 121_000), now));
        assert!(!g.accept_at(&env("c", now + 121_000), now));
        assert!(g.accept_at(&env("d", now + 119_000), now));
    }

    #[test]
    fn window_is_bounded() {
        let mut g = ReplayGuard::default();
        let now = 0;
        for i in 0..REPLAY_WINDOW + 10 {
            assert!(g.accept_at(&env(&i.to_string(), now), now));
        }
        assert_eq!(g.order.len(), REPLAY_WINDOW);
        // The oldest ids fell out of the window.
        assert!(g.accept_at(&env("0", now), now));
    }
}
