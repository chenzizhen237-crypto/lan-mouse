//! When is the other end considered hung?
//!
//! [`peer_silent`] is for the peer we send input to, [`PeerSilence`] for a peer
//! sending input to us.

use std::time::{Duration, Instant};

/// how often the capture loop renews its lease and checks on the peer
pub(crate) const HEARTBEAT_INTERVAL: Duration = Duration::from_millis(100);

/// a captured peer which has not sent anything for this long is hung
const PEER_TIMEOUT: Duration = Duration::from_millis(600);

/// `since` is when the peer was entered: it gets the full timeout to respond
/// from then on, however long it was quiet before.
pub(crate) fn peer_silent(since: Instant, last_heard: Option<Instant>, now: Instant) -> bool {
    let reference = last_heard.map_or(since, |heard| heard.max(since));
    now.saturating_duration_since(reference) > PEER_TIMEOUT
}

/// Release the keys held by a peer after this much silence. Idle peers ping
/// every 500ms, so a single lost ping leaves a gap of 1s plus jitter, which
/// must not make a held key come up.
const KEY_RELEASE_TIMEOUT: Duration = Duration::from_millis(1200);

/// Consider a peer gone after this much silence. This removes the barrier which
/// leads back to it until it enters again, so it tolerates 5 lost pings in a
/// row. It is also longer than the 2s after which the peer itself gives up on
/// an unanswered connection.
const DISCONNECT_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SilenceAction {
    /// release what the peer holds down, it may still come back
    ReleaseKeys,
    /// the peer is gone
    Disconnect,
}

/// tracks for how long a peer sending input to us has been silent
#[derive(Debug)]
pub(crate) struct PeerSilence {
    last_heard: Instant,
    keys_released: bool,
}

impl PeerSilence {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            last_heard: now,
            keys_released: false,
        }
    }

    pub(crate) fn heard(&mut self, now: Instant) {
        *self = Self::new(now);
    }

    /// What to do about the silence now. Keys are released once per silence.
    pub(crate) fn check(&mut self, now: Instant) -> Option<SilenceAction> {
        let silence = now.saturating_duration_since(self.last_heard);
        if silence > DISCONNECT_TIMEOUT {
            Some(SilenceAction::Disconnect)
        } else if silence > KEY_RELEASE_TIMEOUT && !self.keys_released {
            self.keys_released = true;
            Some(SilenceAction::ReleaseKeys)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// checks every 100ms in `from..=to` and returns when something was due
    fn run(
        peer: &mut PeerSilence,
        start: Instant,
        from: u64,
        to: u64,
    ) -> Vec<(u64, SilenceAction)> {
        (from..=to)
            .step_by(100)
            .filter_map(|ms| Some((ms, peer.check(start + Duration::from_millis(ms))?)))
            .collect()
    }

    #[test]
    fn one_lost_ping_has_no_effect() {
        let start = Instant::now();
        let mut peer = PeerSilence::new(start);
        // the ping at 500ms is lost, the next one is late
        assert_eq!(run(&mut peer, start, 100, 1_100), []);
        peer.heard(start + Duration::from_millis(1_150));
        assert_eq!(run(&mut peer, start, 1_200, 2_300), []);
    }

    #[test]
    fn resuming_peer_only_loses_its_held_keys() {
        let start = Instant::now();
        let mut peer = PeerSilence::new(start);
        // released once, not on every check
        assert_eq!(
            run(&mut peer, start, 100, 2_900),
            [(1_300, SilenceAction::ReleaseKeys)]
        );
        peer.heard(start + Duration::from_millis(2_900));
        assert_eq!(run(&mut peer, start, 3_000, 4_100), []);
        // the next silence counts from the start again
        assert_eq!(
            run(&mut peer, start, 4_200, 5_900),
            [(4_200, SilenceAction::ReleaseKeys)]
        );
    }

    #[test]
    fn gone_peer_is_disconnected() {
        let start = Instant::now();
        let mut peer = PeerSilence::new(start);
        assert_eq!(
            run(&mut peer, start, 100, 3_100),
            [
                (1_300, SilenceAction::ReleaseKeys),
                (3_100, SilenceAction::Disconnect)
            ]
        );
    }

    #[test]
    fn peer_gets_time_to_answer_after_being_entered() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let entered = start + ms(10_000);
        assert!(!peer_silent(entered, Some(start), entered + ms(600)));
        assert!(peer_silent(entered, Some(start), entered + ms(601)));
        assert!(peer_silent(entered, None, entered + ms(601)));
    }

    #[test]
    fn answering_peer_is_not_silent() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        assert!(!peer_silent(
            start,
            Some(start + ms(5_000)),
            start + ms(5_500)
        ));
        assert!(peer_silent(
            start,
            Some(start + ms(5_000)),
            start + ms(5_700)
        ));
    }

    #[test]
    fn worst_case_stays_below_one_second() {
        assert!(PEER_TIMEOUT + HEARTBEAT_INTERVAL < Duration::from_secs(1));
    }
}
