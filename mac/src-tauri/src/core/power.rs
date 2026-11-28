//! Power: by default ClipSync lets macOS App Nap it and sleep the machine.
//! Only while a file is moving do we hold an activity assertion, so the
//! transfer runs at full speed and the Mac doesn't idle-sleep mid-transfer.

use std::sync::atomic::{AtomicUsize, Ordering};

use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

/// Ends the activity when dropped.
pub struct Activity(Retained<ProtocolObject<dyn NSObjectProtocol>>);

// SAFETY: NSProcessInfo's activity API is thread-safe; the token is an opaque
// object we only hand back to `endActivity`.
unsafe impl Send for Activity {}
unsafe impl Sync for Activity {}

static ACTIVE: AtomicUsize = AtomicUsize::new(0);
static PENDING: AtomicUsize = AtomicUsize::new(0);
static RX_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Count bytes ClipSync received from peers, so other traffic on the same
/// interface (e.g. an internet download) can be told apart from ours.
pub fn note_rx(n: usize) {
    RX_BYTES.fetch_add(n as u64, Ordering::Relaxed);
}

pub fn rx_total() -> u64 {
    RX_BYTES.load(Ordering::Relaxed)
}

/// Transfers in flight right now (each holds an [`Activity`]).
pub fn active_transfers() -> usize {
    ACTIVE.load(Ordering::SeqCst)
}

/// Transfers in flight, plus ones queued, offered and waiting for an
/// answer, or waiting for the user to accept. A fast link must stay up for
/// all of these.
pub fn busy() -> bool {
    ACTIVE.load(Ordering::SeqCst) + PENDING.load(Ordering::SeqCst) > 0
}

/// Held from the moment a transfer is queued (or offered to us) until it
/// finishes or fails. No power assertion: just counts toward [`busy`].
pub struct Pending(());

impl Pending {
    pub fn new() -> Self {
        PENDING.fetch_add(1, Ordering::SeqCst);
        Self(())
    }
}

impl Default for Pending {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        PENDING.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Activity {
    pub fn begin(reason: &str) -> Self {
        let token = NSProcessInfo::processInfo()
            .beginActivityWithOptions_reason(NSActivityOptions::UserInitiated, &NSString::from_str(reason));
        ACTIVE.fetch_add(1, Ordering::SeqCst);
        Self(token)
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
        // SAFETY: the token came from beginActivityWithOptions_reason.
        unsafe { NSProcessInfo::processInfo().endActivity(&self.0) };
    }
}
