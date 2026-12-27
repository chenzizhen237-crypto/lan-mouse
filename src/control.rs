//! Which peers have just controlled this device.
//!
//! What a peer has moved the cursor by reaches our own capture a bit later. Without this,
//! it could push the cursor over the edge which leads to that very peer: before the
//! capture is told that the peer has entered, or right after it has left. Then each of the
//! two would control the other one.

use std::{
    cell::RefCell,
    collections::HashMap,
    rc::Rc,
    time::{Duration, Instant},
};

/// Longer than motion is ever held back before it is emulated and captured again, and
/// too short to be noticed.
const SETTLE: Duration = Duration::from_millis(150);

/// Shared by the emulation, which knows first, and the capture.
///
/// Peers are known by the fingerprint of their certificate. They may use different
/// addresses for the connections in both directions.
#[derive(Clone, Default)]
pub(crate) struct Control(Rc<RefCell<HashMap<String, Instant>>>);

impl Control {
    /// Input of this peer takes effect, or it has entered.
    pub(crate) fn taken(&self, fingerprint: &str, now: Instant) {
        let mut peers = self.0.borrow_mut();
        if let Some(last) = peers.get_mut(fingerprint) {
            *last = now;
            return;
        }
        peers.retain(|_, last| now.saturating_duration_since(*last) < SETTLE);
        peers.insert(fingerprint.to_owned(), now);
    }

    /// Whether the cursor may still move because of this peer, so that it must not be
    /// entered.
    pub(crate) fn is_taken(&self, fingerprint: &str, now: Instant) -> bool {
        let peers = self.0.borrow();
        let last = peers.get(fingerprint);
        last.is_some_and(|&last| now.saturating_duration_since(last) < SETTLE)
    }
}
