//! When to kill and restart the daemon. Knows neither clocks nor processes:
//! times are durations since an arbitrary start.

use super::EXIT_REPEATED_FREEZES;
use std::{collections::VecDeque, io, time::Duration};

/// how often the daemon shows that it is running
pub(super) const BEAT_INTERVAL: Duration = Duration::from_millis(100);

/// how often to look at the daemon while it captures input and while it does not
const CAPTURE_POLL: Duration = Duration::from_millis(50);
const IDLE_POLL: Duration = Duration::from_millis(200);

/// A daemon which captures input but showed no sign of life for this long is
/// frozen ...
const FREEZE_TIMEOUT: Duration = Duration::from_millis(500);
/// ... provided that we looked at it this often in the meantime.
const MIN_SILENT_POLLS: u32 = 5;

/// If we did not run for this long ourselves, or the clocks disagree by this
/// much because the machine was asleep, the daemon probably did not run either.
const MAX_GAP: Duration = Duration::from_millis(350);
const MAX_CLOCK_JUMP: Duration = Duration::from_secs(1);
/// how long the daemon may take to continue after that
const GAP_TIMEOUT: Duration = Duration::from_millis(1500);

/// how long the daemon may take to exit
const EXIT_TIMEOUT: Duration = Duration::from_secs(5);

/// Delays before the daemon is started again. If it freezes more often than
/// this within `RESTART_WINDOW`, it is left alone.
const RESTART_DELAYS: [Duration; 4] = [
    Duration::ZERO,
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];
const RESTART_WINDOW: Duration = Duration::from_secs(600);

#[derive(Clone, Copy, Debug)]
pub(super) struct Time {
    /// does not advance while the machine sleeps
    pub(super) monotonic: Duration,
    pub(super) wall: Duration,
}

/// what the daemon tells about itself
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Status {
    /// increases every [`BEAT_INTERVAL`]
    pub(super) beats: u64,
    pub(super) capturing: bool,
}

/// the daemon as seen by its supervisor
pub(super) trait Daemon {
    fn start(&mut self) -> io::Result<()>;
    fn status(&self) -> Status;
    /// ask it to exit
    fn interrupt(&mut self);
    /// end it, whatever state it is in
    fn kill(&mut self) -> io::Result<()>;
    /// the exit code, once it has exited
    fn exited(&mut self) -> io::Result<Option<i32>>;
}

struct FreezeDetector {
    last_poll: Option<Time>,
    beats: u64,
    silent_since: Duration,
    silent_polls: u32,
    timeout: Duration,
}

impl FreezeDetector {
    fn new() -> Self {
        Self {
            last_poll: None,
            beats: 0,
            silent_since: Duration::ZERO,
            silent_polls: 0,
            timeout: GAP_TIMEOUT,
        }
    }

    fn is_frozen(&mut self, status: Status, now: Time) -> bool {
        let gap = self.last_poll.replace(now).is_none_or(|last| {
            let monotonic = now.monotonic.saturating_sub(last.monotonic);
            let wall = now.wall.saturating_sub(last.wall);
            monotonic > MAX_GAP || wall.abs_diff(monotonic) > MAX_CLOCK_JUMP
        });
        let beat = status.beats != self.beats;
        self.beats = status.beats;
        if gap || beat {
            self.silent_since = now.monotonic;
            self.silent_polls = 0;
            // what was counted before the gap says nothing about now
            self.timeout = if gap { GAP_TIMEOUT } else { FREEZE_TIMEOUT };
            return false;
        }
        self.silent_polls += 1;
        status.capturing
            && self.silent_polls >= MIN_SILENT_POLLS
            && now.monotonic.saturating_sub(self.silent_since) >= self.timeout
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Running,
    Killed,
    Restarting { at: Duration },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    /// call again after this time
    Continue(Duration),
    Exit(i32),
}

pub(super) struct Supervisor {
    phase: Phase,
    detector: FreezeDetector,
    /// when the daemon had to be killed
    freezes: VecDeque<Duration>,
    /// set once we were asked to stop
    exit_deadline: Option<Duration>,
}

impl Supervisor {
    pub(super) fn new() -> Self {
        Self {
            phase: Phase::Restarting { at: Duration::ZERO },
            detector: FreezeDetector::new(),
            freezes: VecDeque::new(),
            exit_deadline: None,
        }
    }

    pub(super) fn step(
        &mut self,
        daemon: &mut impl Daemon,
        stop: bool,
        now: Time,
    ) -> io::Result<Step> {
        if stop && self.exit_deadline.is_none() {
            self.exit_deadline = Some(now.monotonic + EXIT_TIMEOUT);
            if matches!(self.phase, Phase::Running) {
                daemon.interrupt();
            }
        }
        match self.phase {
            Phase::Restarting { .. } if self.exit_deadline.is_some() => Ok(Step::Exit(0)),
            Phase::Restarting { at } if now.monotonic < at => Ok(Step::Continue(CAPTURE_POLL)),
            Phase::Restarting { .. } => {
                daemon.start()?;
                self.detector = FreezeDetector::new();
                self.phase = Phase::Running;
                Ok(Step::Continue(CAPTURE_POLL))
            }
            Phase::Running => self.step_running(daemon, now),
            Phase::Killed => {
                if daemon.exited()?.is_none() {
                    return Ok(Step::Continue(CAPTURE_POLL));
                }
                if self.exit_deadline.is_some() {
                    return Ok(Step::Exit(1));
                }
                Ok(self.schedule_restart(now.monotonic))
            }
        }
    }

    fn step_running(&mut self, daemon: &mut impl Daemon, now: Time) -> io::Result<Step> {
        // an exit on its own, even a crash, releases all input
        if let Some(code) = daemon.exited()? {
            return Ok(Step::Exit(code));
        }
        let status = daemon.status();
        if self.detector.is_frozen(status, now) {
            log::error!("the daemon is frozen while capturing input: killing it");
            daemon.kill()?;
            self.phase = Phase::Killed;
            return Ok(Step::Continue(CAPTURE_POLL));
        }
        if self.exit_deadline.is_some_and(|at| now.monotonic >= at) {
            log::warn!("the daemon did not exit in time: killing it");
            daemon.kill()?;
            self.phase = Phase::Killed;
            return Ok(Step::Continue(CAPTURE_POLL));
        }
        Ok(Step::Continue(if status.capturing {
            CAPTURE_POLL
        } else {
            IDLE_POLL
        }))
    }

    fn schedule_restart(&mut self, now: Duration) -> Step {
        self.freezes
            .retain(|&at| now.saturating_sub(at) < RESTART_WINDOW);
        let Some(delay) = RESTART_DELAYS.get(self.freezes.len()) else {
            log::error!(
                "the daemon froze {} times within {} minutes: giving up. \
                 Start Lan Mouse again to use it.",
                self.freezes.len() + 1,
                RESTART_WINDOW.as_secs() / 60
            );
            return Step::Exit(EXIT_REPEATED_FREEZES);
        };
        self.freezes.push_back(now);
        log::warn!("restarting the daemon in {delay:?}");
        self.phase = Phase::Restarting { at: now + *delay };
        Step::Continue(Duration::ZERO)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[derive(Default)]
    struct FakeDaemon {
        status: Status,
        running: bool,
        frozen: bool,
        /// ignores requests to exit
        stubborn: bool,
        exit_code: Option<i32>,
        starts: Vec<Duration>,
        kills: Vec<Duration>,
        now: Duration,
    }

    impl Daemon for FakeDaemon {
        fn start(&mut self) -> io::Result<()> {
            assert!(!self.running, "two daemons at once");
            self.running = true;
            self.frozen = false;
            self.exit_code = None;
            self.status = Status::default();
            self.starts.push(self.now);
            Ok(())
        }
        fn status(&self) -> Status {
            self.status
        }
        fn interrupt(&mut self) {
            if !self.frozen && !self.stubborn {
                self.running = false;
                self.exit_code = Some(0);
            }
        }
        fn kill(&mut self) -> io::Result<()> {
            assert!(self.running, "killed something which does not run");
            self.running = false;
            self.exit_code = Some(137);
            self.kills.push(self.now);
            Ok(())
        }
        fn exited(&mut self) -> io::Result<Option<i32>> {
            Ok(self.exit_code)
        }
    }

    struct Sim {
        supervisor: Supervisor,
        daemon: FakeDaemon,
        now: Time,
        next_step: Duration,
        exit: Option<i32>,
        stop: bool,
    }

    impl Sim {
        fn new() -> Self {
            let now = Time {
                monotonic: 5_000 * MS,
                wall: 1_000_000 * MS,
            };
            Self {
                supervisor: Supervisor::new(),
                daemon: FakeDaemon::default(),
                now,
                next_step: Duration::ZERO,
                exit: None,
                stop: false,
            }
        }

        fn advance(&mut self, time: Duration) {
            self.now.monotonic += time;
            self.now.wall += time;
            self.daemon.now = self.now.monotonic;
        }

        /// both processes run
        fn run(&mut self, time: Duration) {
            let end = self.now.monotonic + time;
            while self.now.monotonic < end && self.exit.is_none() {
                self.advance(10 * MS);
                let beat = self.now.monotonic.as_millis() % 100 < 10;
                if self.daemon.running && !self.daemon.frozen && beat {
                    self.daemon.status.beats += 1;
                }
                if self.now.monotonic < self.next_step {
                    continue;
                }
                match self
                    .supervisor
                    .step(&mut self.daemon, self.stop, self.now)
                    .unwrap()
                {
                    Step::Continue(delay) => self.next_step = self.now.monotonic + delay,
                    Step::Exit(code) => self.exit = Some(code),
                }
            }
        }

        /// runs until the daemon was killed once more and returns how long that took
        fn time_to_kill(&mut self) -> Duration {
            let start = self.now.monotonic;
            let kills = self.daemon.kills.len();
            while self.daemon.kills.len() == kills {
                self.run(10 * MS);
                assert!(self.now.monotonic - start < 5_000 * MS, "not killed");
            }
            self.now.monotonic - start
        }
    }

    #[test]
    fn freeze_while_capturing_is_ended_within_a_second() {
        // whenever it happens relative to the polls
        for offset in 0..30 {
            let mut sim = Sim::new();
            sim.run(3_000 * MS + offset * 10 * MS);
            // freezes directly after it started to capture
            sim.daemon.status.capturing = true;
            sim.daemon.frozen = true;
            let time = sim.time_to_kill();
            assert!(time <= 800 * MS, "killed after {time:?}");
            sim.run(200 * MS);
            assert_eq!(sim.daemon.starts.len(), 2);
            // nothing is captured now, and nothing else is killed
            sim.run(60_000 * MS);
            assert_eq!(sim.daemon.kills.len(), 1);
        }
    }

    #[test]
    fn freeze_while_idle_is_ignored() {
        let mut sim = Sim::new();
        sim.run(3_000 * MS);
        sim.daemon.frozen = true;
        sim.run(60_000 * MS);
        assert!(sim.daemon.kills.is_empty());
    }

    #[test]
    fn capturing_daemon_is_left_alone() {
        let mut sim = Sim::new();
        sim.run(3_000 * MS);
        sim.daemon.status.capturing = true;
        sim.run(600_000 * MS);
        assert!(sim.daemon.kills.is_empty());
    }

    #[test]
    fn paused_supervisor_needs_fresh_evidence() {
        let mut sim = Sim::new();
        sim.run(3_000 * MS);
        sim.daemon.status.capturing = true;
        sim.run(1_000 * MS);
        // everything stands still, the daemon continues a second later than we do
        sim.advance(30_000 * MS);
        sim.daemon.frozen = true;
        sim.run(1_000 * MS);
        assert!(sim.daemon.kills.is_empty());
        sim.daemon.frozen = false;
        sim.run(10_000 * MS);
        assert!(sim.daemon.kills.is_empty());

        // but if it does not continue at all, it is killed
        sim.advance(30_000 * MS);
        sim.daemon.frozen = true;
        assert!(sim.time_to_kill() <= 1_800 * MS);
    }

    #[test]
    fn starved_supervisor_does_not_kill() {
        let mut sim = Sim::new();
        sim.run(3_000 * MS);
        sim.daemon.status.capturing = true;
        sim.daemon.frozen = true;
        // we rarely get to run, so the daemon may just be starved as well
        for _ in 0..50 {
            sim.advance(400 * MS);
            sim.run(10 * MS);
        }
        assert!(sim.daemon.kills.is_empty());
    }

    #[test]
    fn sleep_does_not_count_as_a_freeze() {
        let mut sim = Sim::new();
        sim.run(3_000 * MS);
        sim.daemon.status.capturing = true;
        sim.run(1_000 * MS);
        sim.daemon.frozen = true;
        sim.run(300 * MS);
        // only the wall clock continues while the machine sleeps
        sim.now.wall += Duration::from_secs(3600);
        sim.run(1_000 * MS);
        assert!(sim.daemon.kills.is_empty());
        sim.daemon.frozen = false;
        sim.run(10_000 * MS);
        assert!(sim.daemon.kills.is_empty());
    }

    #[test]
    fn slow_start_is_not_a_freeze() {
        let mut sim = Sim::new();
        sim.run(100 * MS);
        // no beat for a long time after it was started
        sim.daemon.frozen = true;
        sim.run(30_000 * MS);
        sim.daemon.frozen = false;
        sim.run(10_000 * MS);
        assert!(sim.daemon.kills.is_empty());
        assert_eq!(sim.daemon.starts.len(), 1);
    }

    #[test]
    fn repeated_freezes_end_in_giving_up() {
        let mut sim = Sim::new();
        let mut delays = vec![];
        for _ in 0..RESTART_DELAYS.len() {
            sim.run(5_000 * MS);
            sim.daemon.status.capturing = true;
            sim.daemon.frozen = true;
            sim.time_to_kill();
            let killed = sim.now.monotonic;
            sim.run(4_500 * MS);
            delays.push(*sim.daemon.starts.last().unwrap() - killed);
        }
        for (delay, expected) in delays.iter().zip(RESTART_DELAYS) {
            assert!((expected..expected + 200 * MS).contains(delay));
        }
        sim.run(5_000 * MS);
        sim.daemon.status.capturing = true;
        sim.daemon.frozen = true;
        sim.run(10_000 * MS);
        assert_eq!(sim.exit, Some(EXIT_REPEATED_FREEZES));
        assert_eq!(sim.daemon.kills.len(), 5);
        assert_eq!(sim.daemon.starts.len(), 5);
        assert!(!sim.daemon.running);
    }

    #[test]
    fn rare_freezes_do_not_add_up() {
        let mut sim = Sim::new();
        for _ in 0..10 {
            sim.run(RESTART_WINDOW);
            sim.daemon.status.capturing = true;
            sim.daemon.frozen = true;
            sim.time_to_kill();
        }
        sim.run(1_000 * MS);
        assert_eq!(sim.exit, None);
        assert_eq!(sim.daemon.starts.len(), 11);
    }

    #[test]
    fn asked_to_stop_it_leaves_nothing_behind() {
        let mut sim = Sim::new();
        sim.run(3_000 * MS);
        sim.stop = true;
        sim.run(1_000 * MS);
        assert_eq!(sim.exit, Some(0));
        assert!(sim.daemon.kills.is_empty());

        // also if the daemon does not react
        let mut sim = Sim::new();
        sim.run(3_000 * MS);
        sim.daemon.stubborn = true;
        sim.stop = true;
        sim.run(10_000 * MS);
        assert_eq!(sim.exit, Some(1));
        assert!(!sim.daemon.running);
        assert_eq!(sim.daemon.starts.len(), 1);

        // or is about to be started again
        let mut sim = Sim::new();
        sim.run(3_000 * MS);
        sim.daemon.status.capturing = true;
        sim.daemon.frozen = true;
        sim.time_to_kill();
        sim.stop = true;
        sim.run(10_000 * MS);
        assert!(sim.exit.is_some());
        assert!(!sim.daemon.running);
        assert_eq!(sim.daemon.starts.len(), 1);
    }

    #[test]
    fn exit_and_crash_of_the_daemon_are_passed_on() {
        for code in [0, 101, 139] {
            let mut sim = Sim::new();
            sim.run(3_000 * MS);
            sim.daemon.running = false;
            sim.daemon.exit_code = Some(code);
            sim.run(1_000 * MS);
            assert_eq!(sim.exit, Some(code));
            assert_eq!(sim.daemon.starts.len(), 1);
        }
    }
}
