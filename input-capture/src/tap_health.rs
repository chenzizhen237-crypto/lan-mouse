//! Judges the periodic health checks of an input interception.

use crate::gate::Failure;

/// a wall clock running this far ahead of the monotonic clock means the
/// machine was asleep in between
const SLEEP_GAP_MS: u64 = 2_000;

/// what the operating system currently reports
#[derive(Clone, Copy, Debug)]
pub(crate) struct Probe {
    /// permission to intercept input is granted
    pub(crate) trusted: bool,
    /// the interception is enabled
    pub(crate) enabled: bool,
    /// some process reads the keyboard exclusively (password field, lock screen)
    pub(crate) secure_input: bool,
    /// monotonic clock, stands still during sleep
    pub(crate) uptime_ms: u64,
    /// wall clock
    pub(crate) wall_ms: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Verdict {
    Healthy,
    /// release a capture, but keep the interception
    Release,
    /// release, discard the interception and report the failure
    Fail(Failure),
}

pub(crate) struct Health {
    last: Probe,
}

impl Health {
    pub(crate) fn new(initial: Probe) -> Self {
        Self { last: initial }
    }

    pub(crate) fn check(&mut self, probe: Probe) -> Verdict {
        let last = std::mem::replace(&mut self.last, probe);
        let uptime = probe.uptime_ms.saturating_sub(last.uptime_ms);
        let wall = probe.wall_ms.saturating_sub(last.wall_ms);

        if !probe.trusted {
            Verdict::Fail(Failure::PermissionRevoked)
        } else if !probe.enabled || wall > uptime + SLEEP_GAP_MS {
            // the interception is recreated after sleep, it may not work anymore
            Verdict::Fail(Failure::TapDisabled)
        } else if probe.secure_input && !last.secure_input {
            // only on the change: some applications keep secure input enabled
            Verdict::Release
        } else {
            Verdict::Healthy
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(ms: u64) -> Probe {
        Probe {
            trusted: true,
            enabled: true,
            secure_input: false,
            uptime_ms: ms,
            wall_ms: 1_000_000 + ms,
        }
    }

    #[test]
    fn healthy() {
        let mut health = Health::new(probe(0));
        assert_eq!(health.check(probe(100)), Verdict::Healthy);
    }

    #[test]
    fn disabled_tap() {
        let mut health = Health::new(probe(0));
        let disabled = Probe {
            enabled: false,
            ..probe(100)
        };
        assert_eq!(health.check(disabled), Verdict::Fail(Failure::TapDisabled));
    }

    #[test]
    fn revoked_permission_wins_over_disabled_tap() {
        let mut health = Health::new(probe(0));
        let revoked = Probe {
            trusted: false,
            enabled: false,
            ..probe(100)
        };
        assert_eq!(
            health.check(revoked),
            Verdict::Fail(Failure::PermissionRevoked)
        );
    }

    #[test]
    fn wake_from_sleep() {
        let mut health = Health::new(probe(0));
        let woken = Probe {
            wall_ms: probe(100).wall_ms + 60_000,
            ..probe(100)
        };
        assert_eq!(health.check(woken), Verdict::Fail(Failure::TapDisabled));
        // judged against the previous check only
        let next = Probe {
            wall_ms: woken.wall_ms + 100,
            ..probe(200)
        };
        assert_eq!(health.check(next), Verdict::Healthy);
    }

    #[test]
    fn secure_input_releases_once() {
        let mut health = Health::new(probe(0));
        let secure = |ms| Probe {
            secure_input: true,
            ..probe(ms)
        };
        assert_eq!(health.check(secure(100)), Verdict::Release);
        assert_eq!(health.check(secure(200)), Verdict::Healthy);
    }
}
