//! Optional statistics about where input spends its time.
//!
//! They are off unless the environment variable [`ENABLE_VAR`] is set. The only
//! cost is then to check for that. Reports consist of durations and counts, and
//! never say what was typed or who sent it.

use std::{
    cell::RefCell,
    env,
    fmt::{self, Display, Formatter},
    sync::OnceLock,
    time::{Duration, Instant},
};

/// enables the statistics, unless it is empty or `0`
const ENABLE_VAR: &str = "LAN_MOUSE_LATENCY_STATS";
const REPORT_INTERVAL: Duration = Duration::from_secs(10);
/// Per stage and report, so that memory is bounded. More than 6000 events per
/// second are not included in the percentiles.
const MAX_SAMPLES: usize = 1 << 16;
/// A larger difference between two arrivals is a pause, not jitter.
const MAX_SPACING: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    /// from the callback which intercepts an event until it was sent
    CaptureToSend,
    /// Difference between the time from one event to the next where they were
    /// sent and where they arrived. Needs no synchronized clocks.
    ArrivalJitter,
    /// from receiving an event until it is emulated
    ReceiveToEmulate,
    /// duration of the call which emulates an event
    Emulate,
}

impl Stage {
    const ALL: [Self; 4] = [
        Self::CaptureToSend,
        Self::ArrivalJitter,
        Self::ReceiveToEmulate,
        Self::Emulate,
    ];
}

impl Display for Stage {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::CaptureToSend => "capture to send",
            Self::ArrivalJitter => "arrival jitter",
            Self::ReceiveToEmulate => "receive to emulate",
            Self::Emulate => "emulate",
        })
    }
}

#[derive(Default)]
struct Samples {
    micros: Vec<u32>,
    count: usize,
    max: u32,
}

#[derive(Debug, PartialEq, Eq)]
struct Summary {
    count: usize,
    median: u32,
    p90: u32,
    p99: u32,
    max: u32,
}

impl Samples {
    fn add(&mut self, duration: Duration) {
        let micros = u32::try_from(duration.as_micros()).unwrap_or(u32::MAX);
        self.count += 1;
        self.max = self.max.max(micros);
        if self.micros.len() < MAX_SAMPLES {
            self.micros.push(micros);
        }
    }

    /// Start over, returns what was collected so far.
    fn take(&mut self) -> Option<Summary> {
        self.micros.sort_unstable();
        let last = self.micros.len().checked_sub(1)?;
        // the smallest value which is not exceeded by that share of all values
        let percentile = |p: usize| self.micros[((last + 1) * p).div_ceil(100).max(1) - 1];
        let summary = Summary {
            count: self.count,
            median: percentile(50),
            p90: percentile(90),
            p99: percentile(99),
            max: self.max,
        };
        self.micros.clear();
        self.count = 0;
        self.max = 0;
        Some(summary)
    }
}

impl Display for Summary {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let ms = |micros: u32| micros as f64 / 1000.;
        write!(
            f,
            "{} events, median {:.2} ms, p90 {:.2} ms, p99 {:.2} ms, max {:.2} ms",
            self.count,
            ms(self.median),
            ms(self.p90),
            ms(self.p99),
            ms(self.max)
        )
    }
}

struct Stats {
    since: Instant,
    samples: [Samples; Stage::ALL.len()],
}

impl Stats {
    fn new(now: Instant) -> Self {
        Self {
            since: now,
            samples: Default::default(),
        }
    }

    fn record(&mut self, stage: Stage, duration: Duration) {
        self.samples[stage as usize].add(duration);
    }

    /// what to report now, if it is time to
    fn report(&mut self, now: Instant) -> Vec<(Stage, Summary)> {
        if now.saturating_duration_since(self.since) < REPORT_INTERVAL {
            return vec![];
        }
        self.since = now;
        let samples = Stage::ALL.into_iter().zip(&mut self.samples);
        samples
            .filter_map(|(stage, samples)| Some((stage, samples.take()?)))
            .collect()
    }
}

thread_local! {
    // capture and emulation share a thread
    static STATS: RefCell<Stats> = RefCell::new(Stats::new(Instant::now()));
}

pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let enabled = env::var_os(ENABLE_VAR).is_some_and(|v| !v.is_empty() && v != "0");
        if enabled {
            log::info!("reporting latencies every {REPORT_INTERVAL:?}");
        }
        enabled
    })
}

/// the beginning of a measurement, `None` if there are no statistics
pub(crate) fn start() -> Option<Instant> {
    enabled().then(Instant::now)
}

/// the end of a measurement
pub(crate) fn record(stage: Stage, start: Option<Instant>) {
    if let Some(start) = start {
        record_duration(stage, start.elapsed());
    }
}

fn record_duration(stage: Stage, duration: Duration) {
    STATS.with_borrow_mut(|stats| stats.record(stage, duration));
}

/// Has to be called regularly.
pub(crate) fn report() {
    if !enabled() {
        return;
    }
    for (stage, summary) in STATS.with_borrow_mut(|stats| stats.report(Instant::now())) {
        log::info!("latency: {stage}: {summary}");
    }
}

/// Time for [`lan_mouse_proto::Frame::sent`]: microseconds since an arbitrary
/// start, wraps around every 71 minutes.
pub(crate) fn clock_micros() -> u32 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_micros() as u32
}

/// Compares when the events of one peer were sent and when they arrived.
#[derive(Debug, Default)]
pub(crate) struct Arrivals {
    last: Option<(u32, Instant)>,
}

impl Arrivals {
    /// `received` is `None` if there are no statistics
    pub(crate) fn record(&mut self, sent: u32, received: Option<Instant>) {
        if let Some(jitter) = received.and_then(|received| self.jitter(sent, received)) {
            record_duration(Stage::ArrivalJitter, jitter);
        }
    }

    fn jitter(&mut self, sent: u32, received: Instant) -> Option<Duration> {
        let Some((last_sent, last_received)) = self.last else {
            self.last = Some((sent, received));
            return None;
        };
        let between = received.saturating_duration_since(last_received);
        // negative if this one was overtaken or sent again
        let micros = sent.wrapping_sub(last_sent) as i32;
        if micros <= 0 && between <= MAX_SPACING {
            return None;
        }
        self.last = Some((sent, received));
        let sent = Duration::from_micros(u64::try_from(micros).ok()?);
        (sent <= MAX_SPACING).then(|| sent.abs_diff(between))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn percentiles_are_measured_values() {
        let mut samples = Samples::default();
        assert_eq!(samples.take(), None);
        for ms in (1..=200).rev() {
            samples.add(MS * ms);
        }
        let summary = samples.take().unwrap();
        assert_eq!(
            summary,
            Summary {
                count: 200,
                median: 100_000,
                p90: 180_000,
                p99: 198_000,
                max: 200_000
            }
        );
        assert_eq!(
            summary.to_string(),
            "200 events, median 100.00 ms, p90 180.00 ms, p99 198.00 ms, max 200.00 ms"
        );
        // starts over
        assert_eq!(samples.take(), None);
        samples.add(MS);
        assert_eq!(samples.take().unwrap().median, 1_000);
    }

    #[test]
    fn number_of_samples_is_limited() {
        let mut samples = Samples::default();
        for _ in 0..MAX_SAMPLES {
            samples.add(MS);
        }
        samples.add(MS * 7);
        assert_eq!(samples.micros.len(), MAX_SAMPLES);
        let summary = samples.take().unwrap();
        assert_eq!((summary.count, summary.max), (MAX_SAMPLES + 1, 7_000));
    }

    #[test]
    fn stages_are_reported_periodically() {
        let start = Instant::now();
        let mut stats = Stats::new(start);
        stats.record(Stage::Emulate, MS);
        assert!(stats.report(start + REPORT_INTERVAL - MS).is_empty());
        let report = stats.report(start + REPORT_INTERVAL);
        let stages: Vec<_> = report.iter().map(|(stage, _)| *stage).collect();
        // nothing about stages without events
        assert_eq!(stages, [Stage::Emulate]);
        // nor the same events twice
        assert!(stats.report(start + REPORT_INTERVAL * 2).is_empty());
    }

    #[test]
    fn jitter_is_independent_of_the_clocks() {
        let start = Instant::now();
        let mut arrivals = Arrivals::default();
        // the clock of the sender is about to wrap around
        let sent = |ms: u32| (u32::MAX - 5_000).wrapping_add(ms * 1_000);
        assert_eq!(arrivals.jitter(sent(0), start), None);
        // sent every 8ms, the second one is held back and arrives with the third
        let steps = [(8, 8, 0), (16, 40, 24), (24, 40, 8), (32, 48, 0)];
        for (at, received, jitter) in steps {
            assert_eq!(
                arrivals.jitter(sent(at), start + MS * received),
                Some(MS * jitter)
            );
        }
        // sent again, the next one is compared with the last one before that
        assert_eq!(arrivals.jitter(sent(24), start + MS * 49), None);
        assert_eq!(arrivals.jitter(sent(40), start + MS * 50), Some(MS * 6));
        // a pause
        assert_eq!(arrivals.jitter(sent(2_000), start + MS * 2_100), None);
    }
}
