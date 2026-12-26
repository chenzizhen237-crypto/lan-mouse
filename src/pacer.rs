//! Keeps the pointer from jumping when motion arrives in bursts.
//!
//! On a wireless network, events often do not arrive one by one: nothing for
//! 50ms, then all of them at once. The sender tells when it sent each of them,
//! so it is known how much time of moving the hand the motion which was not
//! played yet covers. That time is played at a limited speed:
//!
//! - Motion which arrives in time is played at once.
//! - The rest of a burst is played in steps of [`STEP`], [`SPEED`] times as fast
//!   as the hand moved. A larger backlog is played even faster, so that the
//!   pointer does not visibly go on after the hand stopped.
//!
//! Anything but motion is never held back: all motion before it is played first.
//! Without the time of the sender, which older versions do not tell, everything
//! is played at once.
//!
//! The caller provides the clock.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use input_event::{Event, PointerEvent};

/// time between two steps of a burst, half a frame at 60Hz
const STEP: Duration = Duration::from_millis(8);
/// how much faster than the hand a burst is played
const SPEED: u32 = 2;
/// at least this share of a backlog is played in each step
const SHARE: f64 = 1. / 3.;

/// when an event was sent and received
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Timing {
    /// in microseconds of the sender's clock, which wraps around
    pub(crate) sent: Option<u32>,
    /// only for statistics
    pub(crate) received: Option<Instant>,
}

/// motion which was not played yet
#[derive(Clone, Copy, Debug)]
struct Pending {
    dx: f64,
    dy: f64,
    /// when the last part of it was sent
    sent: Option<u32>,
}

/// Paces the motion of a single peer.
#[derive(Debug, Default)]
pub(crate) struct Pacer {
    pending: Option<Pending>,
    /// everything up to this time of the sender was played, and when
    played: Option<(u32, Instant)>,
    /// events whose motion is pending, only for statistics
    waiting: VecDeque<Timing>,
}

/// how much later `b` is than `a`, zero if it is earlier
fn elapsed(a: u32, b: u32) -> Duration {
    let micros = b.wrapping_sub(a) as i32;
    Duration::from_micros(micros.max(0) as u64)
}

impl Pacer {
    /// Take the next event and add what has to be emulated now to `out`.
    pub(crate) fn push(
        &mut self,
        event: Event,
        timing: Timing,
        now: Instant,
        out: &mut Vec<Event>,
    ) {
        let Event::Pointer(PointerEvent::Motion { dx, dy, .. }) = event else {
            self.flush(now, out);
            out.push(event);
            return;
        };
        self.pending = Some(match self.pending {
            None => Pending {
                dx,
                dy,
                sent: timing.sent,
            },
            Some(pending) => Pending {
                dx: pending.dx + dx,
                dy: pending.dy + dy,
                sent: pending
                    .sent
                    .zip(timing.sent)
                    .map(|(a, b)| if elapsed(a, b).is_zero() { a } else { b }),
            },
        });
        if timing.received.is_some() {
            self.waiting.push_back(timing);
        }
        self.play(now, out);
    }

    /// when to call [`Pacer::play`]
    pub(crate) fn due(&self) -> Option<Instant> {
        self.pending?;
        let (backlog, last) = self.backlog()?;
        Some(last + STEP.min(backlog / SPEED))
    }

    /// time covered by the pending motion, and when motion was last played
    fn backlog(&self) -> Option<(Duration, Instant)> {
        let sent = self.pending?.sent?;
        let (played, at) = self.played?;
        Some((elapsed(played, sent), at))
    }

    /// Add the motion which is due to `out`.
    pub(crate) fn play(&mut self, now: Instant, out: &mut Vec<Event>) {
        let Some((pending, (backlog, last))) = self.pending.zip(self.backlog()) else {
            return self.flush(now, out);
        };
        let passed = now.saturating_duration_since(last);
        let playable = passed * SPEED;
        if playable >= backlog {
            return self.flush(now, out);
        }
        if passed < STEP {
            return;
        }
        let share = playable.div_duration_f64(backlog).max(SHARE);
        // The difference to a whole number is exact, so nothing gets lost.
        let (dx, dy) = ((pending.dx * share).trunc(), (pending.dy * share).trunc());
        if dx == 0. && dy == 0. {
            // not worth dividing
            return self.flush(now, out);
        }
        let played = self.played.map_or(0, |(played, _)| played);
        let played = played.wrapping_add(backlog.mul_f64(share).as_micros() as u32);
        self.played = Some((played, now));
        self.pending = Some(Pending {
            dx: pending.dx - dx,
            dy: pending.dy - dy,
            ..pending
        });
        out.push(motion(dx, dy));
    }

    /// Add all pending motion to `out`.
    pub(crate) fn flush(&mut self, now: Instant, out: &mut Vec<Event>) {
        if let Some(Pending { dx, dy, sent }) = self.pending.take() {
            self.played = sent.map(|sent| (sent, now));
            out.push(motion(dx, dy));
        }
    }

    /// Next event whose motion was played completely, returns when it was
    /// received. Only if there are statistics.
    pub(crate) fn completed(&mut self) -> Option<Instant> {
        let first = self.waiting.front()?;
        if self.pending.is_some() {
            let (sent, (played, _)) = first.sent.zip(self.played)?;
            if !elapsed(played, sent).is_zero() {
                return None;
            }
        }
        self.waiting.pop_front()?.received
    }
}

fn motion(dx: f64, dy: f64) -> Event {
    Event::Pointer(PointerEvent::Motion { time: 0, dx, dy })
}

#[cfg(test)]
mod tests {
    use super::*;
    use input_event::{BTN_LEFT, KeyboardEvent};

    const MS: Duration = Duration::from_millis(1);
    /// 120 events per second
    const PERIOD: Duration = Duration::from_micros(8_333);
    const FRAME: Duration = Duration::from_micros(16_667);

    #[derive(Clone, Copy)]
    struct Packet {
        /// both since the start
        sent: Duration,
        arrives: Duration,
        dx: f64,
        dy: f64,
    }

    /// Motion at a constant speed. While the network stalls, everything is held
    /// back and then arrives at once.
    fn packets(count: u32, period: Duration, stalls: &[(Duration, Duration)]) -> Vec<Packet> {
        const LATENCY: Duration = Duration::from_millis(5);
        (0..count)
            .map(|i| {
                let sent = period * i;
                let mut arrives = sent + LATENCY;
                for &(start, duration) in stalls {
                    if (start..start + duration).contains(&arrives) {
                        arrives = start + duration;
                    }
                }
                Packet {
                    sent,
                    arrives,
                    // a pixel per millisecond, more or less
                    dx: 8.375,
                    dy: -0.125,
                }
            })
            .collect()
    }

    /// The clock of the sender wraps around soon after the start.
    fn timing(sent: Duration) -> Timing {
        Timing {
            sent: Some(0xffff_0000u32.wrapping_add(sent.as_micros() as u32)),
            received: None,
        }
    }

    type Played = Vec<(Duration, f64, f64)>;

    /// what the emulation does, with a simulated clock
    fn replay(packets: &[Packet]) -> Played {
        let start = Instant::now();
        let mut pacer = Pacer::default();
        let mut played = vec![];
        let mut events = vec![];
        let mut packets = packets.iter().peekable();
        loop {
            let due = pacer.due().map(|due| due - start);
            let now = match (packets.peek(), due) {
                (Some(packet), due) if due.is_none_or(|due| packet.arrives <= due) => {
                    let now = packet.arrives;
                    let event = motion(packet.dx, packet.dy);
                    pacer.push(event, timing(packet.sent), start + now, &mut events);
                    packets.next();
                    now
                }
                (_, Some(due)) => {
                    pacer.play(start + due, &mut events);
                    due
                }
                (_, None) => return played,
            };
            for event in events.drain(..) {
                let Event::Pointer(PointerEvent::Motion { dx, dy, .. }) = event else {
                    panic!("{event:?}");
                };
                played.push((now, dx, dy));
            }
        }
    }

    fn total(played: &Played) -> (f64, f64) {
        let add = |a: (f64, f64), &(_, dx, dy): &(Duration, f64, f64)| (a.0 + dx, a.1 + dy);
        played.iter().fold((0., 0.), add)
    }

    /// largest distance within a frame of a 60Hz display
    fn largest_jump(played: &Played) -> f64 {
        let mut frames = std::collections::HashMap::new();
        for (at, dx, _) in played {
            *frames
                .entry(at.as_micros() / FRAME.as_micros())
                .or_insert(0.) += dx;
        }
        frames.into_values().fold(0., f64::max)
    }

    /// For each packet, how long after its arrival the pointer was (within a
    /// pixel) where it belongs.
    fn delays(packets: &[Packet], played: &Played) -> Vec<Duration> {
        let mut events = played.iter();
        let (mut at, mut x, mut target) = (Duration::ZERO, 0., 0.);
        let mut delays = vec![];
        for packet in packets {
            target += packet.dx;
            while x < target - 1. {
                let (time, dx, _) = events.next().expect("motion got lost");
                at = *time;
                x += dx;
            }
            delays.push(at.saturating_sub(packet.arrives));
        }
        delays.sort();
        delays
    }

    #[test]
    fn steady_network_adds_no_delay() {
        let packets = packets(500, PERIOD, &[]);
        let played = replay(&packets);
        assert_eq!(played.len(), packets.len());
        assert_eq!(delays(&packets, &played).last(), Some(&Duration::ZERO));
    }

    #[test]
    fn usual_jitter_adds_less_than_a_frame() {
        for period in [MS, PERIOD] {
            let mut packets = packets(500, period, &[]);
            for (i, packet) in packets.iter_mut().enumerate() {
                packet.arrives += MS * [0, 3, 1, 5, 2, 4][i % 6];
            }
            packets.sort_by_key(|packet| packet.arrives);
            let played = replay(&packets);
            let delays = delays(&packets, &played);
            assert!(*delays.last().unwrap() <= STEP, "{delays:?}");
            assert_eq!(total(&played), total(&unpaced(&packets)));
        }
    }

    /// what happened without the pacer
    fn unpaced(packets: &[Packet]) -> Played {
        packets.iter().map(|p| (p.arrives, p.dx, p.dy)).collect()
    }

    /// Bursts like those measured between a laptop on Wi-Fi and a wired one:
    /// median 6ms, 90% below 47ms, up to 93ms.
    #[test]
    fn bursts_become_smooth() {
        let stalls: Vec<_> = [90, 45, 20, 90, 60, 30, 90, 45, 10, 70]
            .into_iter()
            .cycle()
            .take(60)
            .enumerate()
            .map(|(i, duration)| (MS * (100 + 400 * i as u32), MS * duration))
            .collect();
        let packets = packets(3000, PERIOD, &stalls);
        let before = unpaced(&packets);
        let after = replay(&packets);
        let delays = delays(&packets, &after);
        let percentile = |p: usize| delays[(delays.len() * p).div_ceil(100) - 1];
        println!(
            "largest jump in a 60Hz frame: {:.1} -> {:.1} px",
            largest_jump(&before),
            largest_jump(&after)
        );
        println!(
            "added delay: median {:?}, p90 {:?}, p99 {:?}, max {:?}",
            percentile(50),
            percentile(90),
            percentile(99),
            percentile(100)
        );
        println!("total: {:?} -> {:?}", total(&before), total(&after));

        assert_eq!(total(&before), total(&after));
        assert!(largest_jump(&after) < largest_jump(&before) * 0.6);
        assert_eq!(percentile(50), Duration::ZERO);
        assert!(percentile(100) <= MS * 40);
    }

    #[test]
    fn pointer_stops_soon_after_a_long_stall() {
        // almost as long as it takes until the capture is released
        let packets = packets(70, PERIOD, &[(MS * 10, MS * 590)]);
        let played = replay(&packets);
        let (last, ..) = *played.last().unwrap();
        assert!(last - MS * 600 <= MS * 90, "{:?}", last - MS * 600);
        assert_eq!(total(&played), total(&unpaced(&packets)));
    }

    #[test]
    fn first_event_after_a_pause_is_played_at_once() {
        let mut packets = packets(2, MS * 3_000, &[]);
        packets[1].arrives -= MS * 4;
        assert_eq!(replay(&packets), unpaced(&packets));
    }

    /// a pacer with pending motion
    fn pending(start: Instant) -> Pacer {
        let mut pacer = Pacer::default();
        let mut out = vec![];
        for i in 0..5 {
            pacer.push(motion(4.25, 1.), timing(PERIOD * i), start, &mut out);
        }
        assert_eq!(out, [motion(4.25, 1.)]);
        assert_eq!(pacer.due(), Some(start + STEP));
        pacer
    }

    #[test]
    fn everything_else_is_delivered_at_once_and_in_order() {
        let button = Event::Pointer(PointerEvent::Button {
            time: 0,
            button: BTN_LEFT,
            state: 1,
        });
        let key = Event::Keyboard(KeyboardEvent::Key {
            time: 0,
            key: 30,
            state: 1,
        });
        let scroll = Event::Pointer(PointerEvent::AxisDiscrete120 {
            axis: 0,
            value: 120,
        });
        for event in [button, key, scroll] {
            let start = Instant::now();
            let mut pacer = pending(start);
            let mut out = vec![];
            pacer.push(event, timing(PERIOD * 5), start, &mut out);
            assert_eq!(out, [motion(17., 4.), event]);
            assert_eq!(pacer.due(), None);
        }
    }

    #[test]
    fn nothing_is_left_after_a_flush() {
        let start = Instant::now();
        let mut pacer = pending(start);
        let mut out = vec![];
        pacer.flush(start, &mut out);
        assert_eq!(out, [motion(17., 4.)]);
        assert_eq!(pacer.due(), None);
        pacer.flush(start + STEP, &mut out);
        pacer.play(start + STEP, &mut out);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn older_senders_are_not_paced() {
        let start = Instant::now();
        let mut pacer = Pacer::default();
        let mut out = vec![];
        for _ in 0..5 {
            pacer.push(motion(1.5, 0.), Timing::default(), start, &mut out);
        }
        assert_eq!(out, [motion(1.5, 0.); 5]);
        assert_eq!(pacer.due(), None);
    }

    #[test]
    fn statistics_cover_every_event_once() {
        let start = Instant::now();
        let mut pacer = Pacer::default();
        let mut out = vec![];
        for i in 0..5 {
            let timing = Timing {
                received: Some(start),
                ..timing(PERIOD * i)
            };
            pacer.push(motion(9., 0.), timing, start, &mut out);
        }
        let completed = |pacer: &mut Pacer| std::iter::from_fn(|| pacer.completed()).count();
        assert_eq!(completed(&mut pacer), 1);
        // half of the backlog
        pacer.play(start + STEP, &mut out);
        assert_eq!(completed(&mut pacer), 1);
        pacer.flush(start + STEP * 2, &mut out);
        assert_eq!(completed(&mut pacer), 3);
    }
}
