//! Which peers have just controlled this device.
//!
//! What a peer has moved the cursor by reaches our own capture a bit later. Without this,
//! it could push the cursor over the edge which leads to that very peer: before the
//! capture is told that the peer has entered, or right after it has left. Then each of the
//! two would control the other one.

use std::{
    cell::RefCell,
    collections::HashMap,
    net::SocketAddr,
    rc::Rc,
    time::{Duration, Instant},
};

/// Longer than motion is ever held back before it is emulated and captured again, and
/// too short to be noticed.
const SETTLE: Duration = Duration::from_millis(150);

/// Shared by the emulation, which knows first, and the capture.
#[derive(Clone, Default)]
pub(crate) struct Control(Rc<RefCell<HashMap<SocketAddr, Instant>>>);

impl Control {
    /// Input of this peer takes effect, or it has entered.
    pub(crate) fn taken(&self, addr: SocketAddr, now: Instant) {
        let mut peers = self.0.borrow_mut();
        peers.retain(|_, last| now.saturating_duration_since(*last) < SETTLE);
        peers.insert(addr, now);
    }

    /// Whether the cursor may still move because of a peer which `is_client`, so that this
    /// must not be entered.
    pub(crate) fn is_taken(&self, is_client: impl Fn(SocketAddr) -> bool, now: Instant) -> bool {
        self.0
            .borrow()
            .iter()
            .any(|(&addr, &last)| now.saturating_duration_since(last) < SETTLE && is_client(addr))
    }
}
