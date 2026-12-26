//! When to create input capture anew after it stopped.

use std::time::Duration;

use input_capture::InputCaptureError;

const FIRST_DELAY: Duration = Duration::from_millis(500);
const MAX_DELAY: Duration = Duration::from_secs(30);
/// a capture which ran this long was not part of a failure loop
const STABLE: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Exit {
    /// a working capture was taken away, e.g. the event tap was disabled
    Lost,
    /// the user has to grant a permission
    PermissionMissing,
    /// anything else
    Failed,
}

impl From<&InputCaptureError> for Exit {
    fn from(error: &InputCaptureError) -> Self {
        match error {
            InputCaptureError::Capture(e) if e.is_recoverable() => Exit::Lost,
            InputCaptureError::Capture(e) if e.permission_missing() => Exit::PermissionMissing,
            InputCaptureError::Create(e) if e.permission_missing() => Exit::PermissionMissing,
            _ => Exit::Failed,
        }
    }
}

#[derive(Default)]
pub(crate) struct Recovery {
    attempts: u32,
    recovering: bool,
}

impl Recovery {
    /// Returns after which delay to try again, `None` to wait for the user.
    pub(crate) fn on_exit(&mut self, exit: Exit, ran_for: Duration) -> Option<Duration> {
        match exit {
            Exit::Lost => {
                if ran_for >= STABLE {
                    self.attempts = 0;
                }
                self.recovering = true;
            }
            // only retry what has worked before
            Exit::Failed if self.recovering => {}
            Exit::Failed | Exit::PermissionMissing => {
                self.reset();
                return None;
            }
        }
        let delay = FIRST_DELAY.saturating_mul(1 << self.attempts.min(16));
        self.attempts = self.attempts.saturating_add(1);
        Some(delay.min(MAX_DELAY))
    }

    /// the user asked for a fresh start
    pub(crate) fn reset(&mut self) {
        *self = Default::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHORT: Duration = Duration::from_millis(10);

    #[test]
    fn disabled_is_retried_with_backoff_until_recovered() {
        let mut recovery = Recovery::default();
        assert_eq!(recovery.on_exit(Exit::Lost, STABLE), Some(FIRST_DELAY));
        assert_eq!(recovery.on_exit(Exit::Failed, SHORT), Some(FIRST_DELAY * 2));
        assert_eq!(recovery.on_exit(Exit::Failed, SHORT), Some(FIRST_DELAY * 4));
        // recovered, ran for a while and got disabled again
        assert_eq!(recovery.on_exit(Exit::Lost, STABLE), Some(FIRST_DELAY));
    }

    #[test]
    fn flapping_backs_off_and_stays_bounded() {
        let mut recovery = Recovery::default();
        let mut last = Duration::ZERO;
        for _ in 0..100 {
            let delay = recovery.on_exit(Exit::Lost, SHORT).expect("retry");
            assert!(delay >= last.max(FIRST_DELAY) && delay <= MAX_DELAY);
            last = delay;
        }
        assert_eq!(last, MAX_DELAY);
    }

    #[test]
    fn revoked_permission_stops_retrying() {
        let mut recovery = Recovery::default();
        assert!(recovery.on_exit(Exit::Lost, STABLE).is_some());
        assert_eq!(recovery.on_exit(Exit::PermissionMissing, SHORT), None);
        assert_eq!(recovery.on_exit(Exit::Failed, SHORT), None);
    }

    #[test]
    fn capture_which_never_worked_is_not_retried() {
        let mut recovery = Recovery::default();
        assert_eq!(recovery.on_exit(Exit::Failed, SHORT), None);
    }
}
