//! Decides what to do when the service is gone. Knows neither processes nor
//! connections, only what happened to them.

use std::time::{Duration, Instant};

use crate::model::Stop;

/// The service is only started once by itself within this time: if it is gone
/// again so soon, starting it does not help.
const AUTOMATIC_START_INTERVAL: Duration = Duration::from_secs(600);

/// A service that was not started here and goes away this soon was probably
/// about to exit already, e.g. with the instance of the program that was closed
/// just before. This is longer than it may take to do so.
const LEFTOVER_TIME: Duration = Duration::from_secs(15);

/// The exit of the process and the end of its connection are noticed in any
/// order. If the connection still exists after this time, it is one to another
/// service: the process found it running and exited.
const LINK_DELAY: Duration = Duration::from_secs(2);

/// If a service was found running instead of starting one, connecting to it takes
/// much less than this. Otherwise it has exited in between.
const CONNECT_TIME: Duration = Duration::from_secs(3);

/// Why the process of the service exited.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DaemonExit {
    /// it froze repeatedly and must not be started again without being asked
    Frozen,
    Other,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DaemonStatus {
    /// not started here, or its exit was reported already
    None,
    Running,
    Exited(DaemonExit),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Start,
    Stop(Stop),
}

#[derive(Default)]
pub struct Recovery {
    connected_at: Option<Instant>,
    exited: Option<(DaemonExit, Instant)>,
    /// the connection was lost soon after it was made
    lost_early: bool,
    last_start: Option<Instant>,
    /// started, or found running, but not connected yet
    starting_since: Option<Instant>,
}

impl Recovery {
    pub fn connected(&mut self, now: Instant) {
        self.connected_at = Some(now);
        self.starting_since = None;
        self.lost_early = false;
    }

    pub fn lost(&mut self, now: Instant) {
        self.lost_early = self
            .connected_at
            .take()
            .is_some_and(|at| now.saturating_duration_since(at) < LEFTOVER_TIME);
    }

    /// The service is being started, so what happened before does not matter.
    pub fn starting(&mut self, now: Instant) {
        self.starting_since = Some(now);
        self.exited = None;
        self.lost_early = false;
    }

    /// To be called often, with the current status of the process.
    pub fn step(&mut self, status: DaemonStatus, now: Instant) -> Option<Action> {
        if let DaemonStatus::Exited(why) = status {
            self.exited = Some((why, now));
        }
        if self.connected_at.is_some() {
            self.exited
                .take_if(|(_, at)| now.saturating_duration_since(*at) >= LINK_DELAY);
            return None;
        }
        let exited = self.exited.take();
        if exited.is_some() {
            self.lost_early = false;
            self.starting_since = None;
        }
        let never_connected = self
            .starting_since
            .is_some_and(|at| now.saturating_duration_since(at) >= CONNECT_TIME);
        match exited {
            Some((DaemonExit::Frozen, _)) => Some(Action::Stop(Stop::Frozen)),
            Some((DaemonExit::Other, _)) if self.may_start(now) => Some(Action::Start),
            Some((DaemonExit::Other, _)) => Some(Action::Stop(Stop::Gone)),
            // whoever started it may do so again, so do not give up at once
            None if status == DaemonStatus::None && (self.lost_early || never_connected) => {
                self.lost_early = false;
                self.starting_since = None;
                self.may_start(now).then_some(Action::Start)
            }
            None => None,
        }
    }

    fn may_start(&mut self, now: Instant) -> bool {
        let too_soon = self
            .last_start
            .is_some_and(|at| now.saturating_duration_since(at) < AUTOMATIC_START_INTERVAL);
        if !too_soon {
            self.last_start = Some(now);
        }
        !too_soon
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use DaemonStatus::{Exited, Running};

    const GONE: Option<Action> = Some(Action::Stop(Stop::Gone));
    const START: Option<Action> = Some(Action::Start);
    const CRASHED: DaemonStatus = Exited(DaemonExit::Other);

    fn secs(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    #[test]
    fn repeated_freezes_are_reported_at_once_and_not_restarted() {
        let (mut recovery, now) = (Recovery::default(), Instant::now());
        // froze shortly after the previous restart
        recovery.connected(now + secs(58));
        assert_eq!(recovery.step(Running, now + secs(58)), None);
        recovery.lost(now + secs(60));
        assert_eq!(recovery.step(Running, now + secs(60)), None);
        let frozen = Exited(DaemonExit::Frozen);
        assert_eq!(
            recovery.step(frozen, now + secs(61)),
            Some(Action::Stop(Stop::Frozen))
        );
        // only the user starts it now
        assert_eq!(recovery.step(DaemonStatus::None, now + secs(62)), None);
        assert_eq!(recovery.step(DaemonStatus::None, now + secs(6000)), None);
    }

    #[test]
    fn a_service_that_exits_is_started_once() {
        let (mut recovery, now) = (Recovery::default(), Instant::now());
        recovery.connected(now);
        recovery.lost(now + secs(60));
        assert_eq!(recovery.step(CRASHED, now + secs(60)), START);
        recovery.starting(now + secs(60));
        assert_eq!(recovery.step(Running, now + secs(61)), None);
        // exits again, without ever listening
        assert_eq!(recovery.step(CRASHED, now + secs(62)), GONE);
        assert_eq!(recovery.step(DaemonStatus::None, now + secs(63)), None);
        // much later that is a different problem
        recovery.starting(now + secs(70));
        recovery.connected(now + secs(70));
        recovery.lost(now + secs(700));
        assert_eq!(recovery.step(CRASHED, now + secs(700)), START);
    }

    #[test]
    fn exit_may_be_noticed_before_the_end_of_the_connection() {
        let (mut recovery, now) = (Recovery::default(), Instant::now());
        recovery.connected(now);
        assert_eq!(recovery.step(CRASHED, now + secs(30)), None);
        recovery.lost(now + secs(30));
        assert_eq!(recovery.step(DaemonStatus::None, now + secs(31)), START);
    }

    #[test]
    fn a_service_about_to_exit_is_replaced() {
        // found running at the start, so nothing was started here
        let (mut recovery, now) = (Recovery::default(), Instant::now());
        recovery.starting(now);
        recovery.connected(now);
        assert_eq!(recovery.step(DaemonStatus::None, now + secs(1)), None);
        recovery.lost(now + secs(5));
        assert_eq!(recovery.step(DaemonStatus::None, now + secs(5)), START);
        recovery.starting(now + secs(5));
        assert_eq!(recovery.step(DaemonStatus::None, now + secs(5)), None);

        // the same if ours exited because it found the other one
        let mut recovery = Recovery::default();
        recovery.connected(now);
        assert_eq!(recovery.step(CRASHED, now), None);
        assert_eq!(recovery.step(DaemonStatus::None, now + secs(3)), None);
        recovery.lost(now + secs(5));
        assert_eq!(recovery.step(DaemonStatus::None, now + secs(5)), START);
    }

    #[test]
    fn a_service_that_exits_before_it_is_connected_is_replaced() {
        let (mut recovery, now) = (Recovery::default(), Instant::now());
        recovery.starting(now);
        assert_eq!(recovery.step(DaemonStatus::None, now + secs(1)), None);
        assert_eq!(recovery.step(DaemonStatus::None, now + secs(3)), START);
        // a process of our own may take longer
        recovery.starting(now + secs(3));
        assert_eq!(recovery.step(Running, now + secs(9)), None);
        // never more than once
        assert_eq!(recovery.step(DaemonStatus::None, now + secs(10)), None);
        assert_eq!(recovery.step(DaemonStatus::None, now + secs(700)), None);
    }

    #[test]
    fn a_service_managed_by_others_is_left_to_them() {
        let (mut recovery, now) = (Recovery::default(), Instant::now());
        recovery.connected(now);
        recovery.lost(now + secs(100));
        assert_eq!(recovery.step(DaemonStatus::None, now + secs(100)), None);
        assert_eq!(recovery.step(DaemonStatus::None, now + secs(200)), None);
    }
}
