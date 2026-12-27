use super::{
    Barrier, Capture, CaptureError, CaptureEvent, CaptureHandle, CrossedAt, Display, Edge,
    Position,
    error::MacosCaptureCreationError,
    gate::{
        Consumer, Cursor, Failure, Gate, Gesture, Held, Producer, QUEUE_CAPACITY, Route, SLOTS,
        Slot, WATCHDOG_INTERVAL_MS,
    },
    push::{Line, Motion, Push},
    tap_health::{Health, Probe, Verdict},
};
use async_trait::async_trait;
use bitflags::bitflags;
use core_foundation::{
    base::{CFRelease, TCFType, kCFAllocatorDefault},
    date::CFTimeInterval,
    number::{CFBooleanRef, kCFBooleanTrue},
    runloop::{CFRunLoop, CFRunLoopSource, kCFRunLoopCommonModes, kCFRunLoopDefaultMode},
    string::{CFStringCreateWithCString, CFStringRef, kCFStringEncodingUTF8},
};
use core_graphics::{
    base::{CGError, kCGErrorSuccess},
    display::{CGDisplay, CGPoint},
    event::{
        CGEvent, CGEventField, CGEventFlags, CGEventTap, CGEventTapLocation, CGEventTapOptions,
        CGEventTapPlacement, CGEventTapProxy, CGEventType, CallbackResult, EventField,
    },
    event_source::{CGEventSource, CGEventSourceStateID},
};
use futures_core::Stream;
use input_event::{
    BTN_BACK, BTN_FORWARD, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, Event, KeyboardEvent, PointerEvent,
    Scroll, ScrollPhase, scancode,
};
use keycode::{KeyMap, KeyMapping};
use libc::c_void;
use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::{CString, c_char},
    pin::Pin,
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    task::{Context, Poll, ready},
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc;

/// how often the event tap thread checks on the tap
const HEALTH_INTERVAL: Duration = Duration::from_millis(100);

/// monotonic milliseconds for the capture lease
fn now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

static CAPTURES: OnceLock<&'static AtomicU32> = OnceLock::new();

/// Count the captures in progress in `counter`. It is raised before a capture
/// takes any effect and lowered after it was released completely, so memory
/// shared with another process tells that one what a frozen process left behind.
pub fn report_captures_to(counter: &'static AtomicU32) {
    let _ = CAPTURES.set(counter);
}

struct MacCursor;

impl Cursor for MacCursor {
    fn hide(&self) {
        if let Some(captures) = CAPTURES.get() {
            captures.fetch_add(1, Ordering::SeqCst);
        }
        if let Err(e) = CGDisplay::hide_cursor(&CGDisplay::main()) {
            log::warn!("failed to hide cursor: {e}");
        }
    }

    fn show(&self) {
        if let Err(e) = CGDisplay::associate_mouse_and_mouse_cursor_position(true) {
            log::warn!("failed to re-associate cursor: {e}");
        }
        if let Err(e) = CGDisplay::show_cursor(&CGDisplay::main()) {
            log::warn!("failed to show cursor: {e}");
        }
        if let Some(captures) = CAPTURES.get() {
            captures.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn warp(&self, x: f64, y: f64) {
        if let Err(e) = CGDisplay::warp_mouse_cursor_position(CGPoint::new(x, y)) {
            log::warn!("failed to warp mouse cursor: {e}");
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Bounds {
    xmin: f64,
    xmax: f64,
    ymin: f64,
    ymax: f64,
}

impl Bounds {
    /// around all displays
    fn around(displays: &[Display]) -> Option<Self> {
        let min = |edge: fn(&Display) -> i32| displays.iter().map(edge).min().map(f64::from);
        let max = |edge: fn(&Display) -> i32| displays.iter().map(edge).max().map(f64::from);
        Some(Self {
            xmin: min(|d| d.x)?,
            xmax: max(|d| d.x + d.width)?,
            ymin: min(|d| d.y)?,
            ymax: max(|d| d.y + d.height)?,
        })
    }

    fn side(&self, pos: Position) -> f64 {
        match pos {
            Position::Left => self.xmin,
            Position::Right => self.xmax,
            Position::Top => self.ymin,
            Position::Bottom => self.ymax,
        }
    }
}

/// see [`crate::displays`]
pub(crate) fn displays() -> Option<Vec<Display>> {
    let ids = CGDisplay::active_displays()
        .inspect_err(|e| log::warn!("error getting active displays: {e}"))
        .ok()?;
    let displays = ids.into_iter().map(|id| {
        let bounds = CGDisplay::new(id).bounds();
        Display {
            x: bounds.origin.x.round() as i32,
            y: bounds.origin.y.round() as i32,
            width: bounds.size.width.round() as i32,
            height: bounds.size.height.round() as i32,
        }
    });
    // empty for displays which do not exist anymore
    let displays = displays.filter(|d| d.width > 0 && d.height > 0);
    Some(displays.collect())
}

impl Motion {
    /// Whether it goes beyond an edge. The cursor can rest exactly on the left / top
    /// edge, so the motion must also point towards it. Otherwise moving along the
    /// edge would count as crossing it.
    fn crosses(&self, pos: Position, at: f64) -> bool {
        let Self { x, y, dx, dy } = *self;
        match pos {
            Position::Left => dx < 0. && x + dx <= at,
            Position::Right => dx > 0. && x + dx >= at,
            Position::Top => dy < 0. && y + dy <= at,
            Position::Bottom => dy > 0. && y + dy >= at,
        }
    }

    fn crosses_barrier(&self, barrier: &Barrier) -> bool {
        let at = f64::from(barrier.at);
        let (across, along) = match barrier.pos {
            Position::Left | Position::Right => (self.x, self.y),
            Position::Top | Position::Bottom => (self.y, self.x),
        };
        // there may be another display on the other side
        let inside = match barrier.pos {
            Position::Left | Position::Top => across >= at - 1.,
            Position::Right | Position::Bottom => across <= at + 1.,
        };
        inside
            && self.crosses(barrier.pos, at)
            && (f64::from(barrier.from)..f64::from(barrier.to)).contains(&along)
    }
}

/// Everything this edge is made of.
fn lines(slot: Slot, edge: &Edge, bounds: &Bounds) -> Vec<Line> {
    let barriers = edge.barriers.iter().map(|b| (b.pos, f64::from(b.at)));
    let whole = edge.whole.map(|pos| (pos, bounds.side(pos)));
    let all = barriers.chain(whole);
    all.map(|(pos, at)| Line { slot, pos, at }).collect()
}

/// What is in the way of this motion, see [`Push`] for whether it is crossed. What the
/// user has put at a part of an edge comes before what is at the whole side. Beyond that,
/// in a corner for instance, an open one is preferred.
fn crossed(
    edges: &[(Slot, Edge)],
    bounds: &Bounds,
    is_open: impl Fn(Slot) -> bool,
    motion: Motion,
) -> Option<Line> {
    let barriers = edges.iter().flat_map(|(slot, edge)| {
        let barriers = edge.barriers.iter();
        let crossed = barriers.filter(|barrier| motion.crosses_barrier(barrier));
        crossed.map(move |barrier| {
            let rank = if edge.first { 0 } else { 2 };
            (rank, *slot, barrier.pos, f64::from(barrier.at))
        })
    });
    let sides = edges.iter().filter_map(|(slot, edge)| {
        let (pos, rank) = (edge.whole?, if edge.first { 0 } else { 4 });
        let at = bounds.side(pos);
        motion.crosses(pos, at).then_some((rank, *slot, pos, at))
    });
    let (_, slot, pos, at) = barriers
        .chain(sides)
        .min_by_key(|&(rank, slot, ..)| rank + u8::from(!is_open(slot)))?;
    Some(Line { slot, pos, at })
}

type EdgesReceiver = std::sync::mpsc::Receiver<Vec<(Slot, Edge)>>;

/// state owned by the event tap thread
struct InputCaptureState {
    /// position where the cursor was captured
    enter_position: Option<CGPoint>,
    displays: Vec<Display>,
    /// bounds of the input capture area
    bounds: Bounds,
    /// where each capture begins
    edges: Vec<(Slot, Edge)>,
    /// Changes of that. A channel, because this thread must not wait for a lock.
    edges_rx: EdgesReceiver,
    push: Push,
    /// current state of modifier keys
    modifier_state: XMods,
    /// who saw which key go down
    held: Held,
    /// who sees the current scroll gesture
    gesture: Gesture,
    producer: Producer,
}

/// What was left of a gesture when the last event tap was discarded, and when that
/// was. Momentum may still be running when there is a new one.
static INTERRUPTED: Mutex<Option<(u64, Gesture)>> = Mutex::new(None);

/// longer than momentum is expected to last
const MAX_MOMENTUM_MS: u64 = 5_000;

impl Drop for InputCaptureState {
    fn drop(&mut self) {
        let gesture = self.gesture.interrupted();
        *INTERRUPTED.lock().unwrap_or_else(PoisonError::into_inner) = Some((now_ms(), gesture));
    }
}

fn resume_gesture(interrupted: Option<(u64, Gesture)>, now: u64) -> Gesture {
    interrupted
        .filter(|&(at, _)| now.saturating_sub(at) < MAX_MOMENTUM_MS)
        .map_or_else(Gesture::default, |(_, gesture)| gesture)
}

impl InputCaptureState {
    fn new(producer: Producer, edges_rx: EdgesReceiver) -> Result<Self, MacosCaptureCreationError> {
        let interrupted = INTERRUPTED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let mut res = Self {
            enter_position: None,
            displays: vec![],
            bounds: Bounds::default(),
            edges: vec![],
            edges_rx,
            push: Default::default(),
            modifier_state: Default::default(),
            held: Default::default(),
            gesture: resume_gesture(interrupted, now_ms()),
            producer,
        };
        res.update_bounds()?;
        Ok(res)
    }

    fn set_edges(&mut self, edges: Vec<(Slot, Edge)>) {
        let changed = edges.iter().filter(|edge| !self.edges.contains(edge));
        let changed = changed.flat_map(|(slot, edge)| lines(*slot, edge, &self.bounds));
        self.push.changed(changed);
        self.edges = edges;
    }

    /// The cursor has moved while nothing was captured. Returns what it has crossed.
    fn crossed(&mut self, gate: &Gate, event: &CGEvent, dragged: bool, now: u64) -> Option<Line> {
        let location = event.location();
        let motion = Motion {
            x: location.x,
            y: location.y,
            dx: event.get_double_value_field(EventField::MOUSE_EVENT_DELTA_X),
            dy: event.get_double_value_field(EventField::MOUSE_EVENT_DELTA_Y),
        };
        if dragged {
            self.push.moved(motion);
            return None;
        }
        let line = crossed(&self.edges, &self.bounds, |slot| gate.is_open(slot), motion);
        let crosses = self.push.crosses(line, motion, &self.displays, now);
        line.filter(|_| crosses)
    }

    // Get the max bounds of all displays
    fn update_bounds(&mut self) -> Result<(), MacosCaptureCreationError> {
        // not from the previous bounds, as displays may have been removed
        let displays = displays().unwrap_or_default();
        if let Some(bounds) = Bounds::around(&displays) {
            self.bounds = bounds;
            self.displays = displays;
        }
        log::debug!("Updated displays bounds: {0:?}", self.bounds);
        Ok(())
    }

    /// remember where the cursor has to stay while captured
    fn start_capture(&mut self, gate: &Gate, event: &CGEvent, crossing: Line) {
        let edges = self.edges.iter();
        let lines = edges.flat_map(|(slot, edge)| lines(*slot, edge, &self.bounds));
        self.push.crossed(lines.collect());
        let Line { pos, at, .. } = crossing;
        let mut location = event.location();
        let edge_offset = 1.0;
        // move cursor location to display bounds
        match pos {
            Position::Left => location.x = at + edge_offset,
            Position::Right => location.x = at - edge_offset,
            Position::Top => location.y = at + edge_offset,
            Position::Bottom => location.y = at - edge_offset,
        };
        self.enter_position = Some(location);
        self.reset_cursor(gate);
    }

    /// resets the cursor to the position, where the capture started
    fn reset_cursor(&self, gate: &Gate) {
        let Some(pos) = self.enter_position else {
            return;
        };
        log::trace!("Resetting cursor position to: {}, {}", pos.x, pos.y);
        gate.warp_cursor(pos.x, pos.y);
    }
}

fn get_events(
    ev_type: &CGEventType,
    ev: &CGEvent,
    result: &mut Vec<CaptureEvent>,
    modifier_state: &mut XMods,
) -> Result<(), CaptureError> {
    fn map_pointer_event(ev: &CGEvent) -> PointerEvent {
        PointerEvent::Motion {
            time: 0,
            dx: ev.get_double_value_field(EventField::MOUSE_EVENT_DELTA_X),
            dy: ev.get_double_value_field(EventField::MOUSE_EVENT_DELTA_Y),
        }
    }

    fn map_key(ev: &CGEvent) -> Result<u32, CaptureError> {
        let code = ev.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE);
        match KeyMap::from_key_mapping(KeyMapping::Mac(code as u16)) {
            Ok(k) => Ok(k.evdev as u32),
            Err(()) => Err(CaptureError::KeyMapError),
        }
    }

    match ev_type {
        CGEventType::KeyDown => {
            let k = map_key(ev)?;
            result.push(CaptureEvent::Input(Event::Keyboard(KeyboardEvent::Key {
                time: 0,
                key: k,
                state: 1,
            })));
        }
        CGEventType::KeyUp => {
            let k = map_key(ev)?;
            result.push(CaptureEvent::Input(Event::Keyboard(KeyboardEvent::Key {
                time: 0,
                key: k,
                state: 0,
            })));
        }
        CGEventType::FlagsChanged => {
            let mut depressed = XMods::empty();
            let mut mods_locked = XMods::empty();
            let cg_flags = ev.get_flags();

            if cg_flags.contains(CGEventFlags::CGEventFlagShift) {
                depressed |= XMods::ShiftMask;
            }
            if cg_flags.contains(CGEventFlags::CGEventFlagControl) {
                depressed |= XMods::ControlMask;
            }
            if cg_flags.contains(CGEventFlags::CGEventFlagAlternate) {
                depressed |= XMods::Mod1Mask;
            }
            if cg_flags.contains(CGEventFlags::CGEventFlagCommand) {
                depressed |= XMods::Mod4Mask;
            }
            if cg_flags.contains(CGEventFlags::CGEventFlagAlphaShift) {
                depressed |= XMods::LockMask;
                mods_locked |= XMods::LockMask;
            }

            // check if pressed or released
            let changed = if depressed > *modifier_state { 1 } else { 0 };
            *modifier_state = depressed;

            if let Ok(key) = map_key(ev) {
                let state = modifier_key_state(key, cg_flags).map_or(changed, u8::from);
                let key_event = CaptureEvent::Input(Event::Keyboard(KeyboardEvent::Key {
                    time: 0,
                    key,
                    state,
                }));
                result.push(key_event);
            }

            let modifier_event = KeyboardEvent::Modifiers {
                depressed: depressed.bits(),
                latched: 0,
                locked: mods_locked.bits(),
                group: 0,
            };

            result.push(CaptureEvent::Input(Event::Keyboard(modifier_event)));
        }
        CGEventType::MouseMoved => {
            result.push(CaptureEvent::Input(Event::Pointer(map_pointer_event(ev))))
        }
        CGEventType::LeftMouseDragged => {
            result.push(CaptureEvent::Input(Event::Pointer(map_pointer_event(ev))))
        }
        CGEventType::RightMouseDragged => {
            result.push(CaptureEvent::Input(Event::Pointer(map_pointer_event(ev))))
        }
        CGEventType::OtherMouseDragged => {
            result.push(CaptureEvent::Input(Event::Pointer(map_pointer_event(ev))))
        }
        CGEventType::LeftMouseDown => {
            result.push(CaptureEvent::Input(Event::Pointer(PointerEvent::Button {
                time: 0,
                button: BTN_LEFT,
                state: 1,
            })))
        }
        CGEventType::LeftMouseUp => {
            result.push(CaptureEvent::Input(Event::Pointer(PointerEvent::Button {
                time: 0,
                button: BTN_LEFT,
                state: 0,
            })))
        }
        CGEventType::RightMouseDown => {
            result.push(CaptureEvent::Input(Event::Pointer(PointerEvent::Button {
                time: 0,
                button: BTN_RIGHT,
                state: 1,
            })))
        }
        CGEventType::RightMouseUp => {
            result.push(CaptureEvent::Input(Event::Pointer(PointerEvent::Button {
                time: 0,
                button: BTN_RIGHT,
                state: 0,
            })))
        }
        CGEventType::OtherMouseDown => {
            let btn_num = ev.get_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER);
            let button = match btn_num {
                3 => BTN_BACK,
                4 => BTN_FORWARD,
                _ => BTN_MIDDLE,
            };
            result.push(CaptureEvent::Input(Event::Pointer(PointerEvent::Button {
                time: 0,
                button,
                state: 1,
            })))
        }
        CGEventType::OtherMouseUp => {
            let btn_num = ev.get_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER);
            let button = match btn_num {
                3 => BTN_BACK,
                4 => BTN_FORWARD,
                _ => BTN_MIDDLE,
            };
            result.push(CaptureEvent::Input(Event::Pointer(PointerEvent::Button {
                time: 0,
                button,
                state: 0,
            })))
        }
        CGEventType::ScrollWheel => {
            // macOS scroll deltas use the opposite sign convention
            // from evdev when Natural Scrolling is OFF. When it is ON
            // the system already negates the deltas, matching evdev.
            // Field 137 = isDirectionInvertedFromDevice (non-zero when
            // Natural Scrolling is active).
            const DIRECTION_INVERTED_FROM_DEVICE: CGEventField = 137;
            let natural = ev.get_integer_value_field(DIRECTION_INVERTED_FROM_DEVICE) != 0;
            let sign: i64 = if natural { 1 } else { -1 };

            if ev.get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_IS_CONTINUOUS) != 0 {
                let scroll = fine_scroll(natural, |field| ev.get_double_value_field(field));
                if let Some(scroll) = scroll {
                    result.push(CaptureEvent::Input(Event::Pointer(PointerEvent::Scroll(
                        scroll,
                    ))));
                }
            } else {
                // line based scrolling
                const LINES_PER_STEP: i32 = 3;
                const V120_STEPS_PER_LINE: i32 = 120 / LINES_PER_STEP;
                let v =
                    sign * ev.get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_1);
                let h =
                    sign * ev.get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_2);
                if v != 0 {
                    result.push(CaptureEvent::Input(Event::Pointer(
                        PointerEvent::AxisDiscrete120 {
                            axis: 0, // Vertical
                            value: V120_STEPS_PER_LINE * v as i32,
                        },
                    )));
                }
                if h != 0 {
                    result.push(CaptureEvent::Input(Event::Pointer(
                        PointerEvent::AxisDiscrete120 {
                            axis: 1, // Horizontal
                            value: V120_STEPS_PER_LINE * h as i32,
                        },
                    )));
                }
            }
        }
        _ => (),
    }
    Ok(())
}

/// Scrolling with a touchpad, `None` if nothing happens. `field` returns the fields
/// of the event.
///
/// The whole points are what most apps scroll by. The fixed-point fields contain
/// lines with a fraction, even though their name does not say so.
fn fine_scroll(natural: bool, field: impl Fn(CGEventField) -> f64) -> Option<Scroll> {
    // CGEventTypes.h
    const SCROLL_PHASE: CGEventField = 99;
    const MOMENTUM_PHASE: CGEventField = 123;
    // `CGScrollPhase` and `CGMomentumScrollPhase`
    let phase = match (field(SCROLL_PHASE) as i64, field(MOMENTUM_PHASE) as i64) {
        (1, _) => ScrollPhase::Began,
        (2, _) => ScrollPhase::Changed,
        (4, _) => ScrollPhase::Ended,
        (8, _) => ScrollPhase::Cancelled,
        (128, _) => ScrollPhase::MayBegin,
        (_, 1) => ScrollPhase::MomentumBegan,
        (_, 2) => ScrollPhase::MomentumChanged,
        (_, 3) => ScrollPhase::MomentumEnded,
        _ => ScrollPhase::None,
    };
    let delta = |axis| {
        let value = field(axis) as f32;
        // adding zero turns -0 into 0
        if natural { -value + 0. } else { value }
    };
    let scroll = Scroll {
        phase,
        dx: delta(EventField::SCROLL_WHEEL_EVENT_POINT_DELTA_AXIS_2),
        dy: delta(EventField::SCROLL_WHEEL_EVENT_POINT_DELTA_AXIS_1),
        lines_x: delta(EventField::SCROLL_WHEEL_EVENT_FIXED_POINT_DELTA_AXIS_2),
        lines_y: delta(EventField::SCROLL_WHEEL_EVENT_FIXED_POINT_DELTA_AXIS_1),
    };
    (scroll != Scroll::default()).then_some(scroll)
}

/// Whether a modifier key is down. The usual flags only tell that one of the two
/// keys of a kind is, so that pressing the second one would look like a release.
/// `None` if `key` is not such a key or the event does not say which one it is,
/// which may be the case if a program created it.
fn modifier_key_state(key: u32, flags: CGEventFlags) -> Option<bool> {
    use scancode::Linux::*;
    // device-dependent bits: this key, both keys (IOLLEvent.h)
    let (bit, keys, kind) = match scancode::Linux::try_from(key).ok()? {
        KeyLeftCtrl => (0x0001, 0x2001, CGEventFlags::CGEventFlagControl),
        KeyRightCtrl => (0x2000, 0x2001, CGEventFlags::CGEventFlagControl),
        KeyLeftShift => (0x0002, 0x0006, CGEventFlags::CGEventFlagShift),
        KeyRightShift => (0x0004, 0x0006, CGEventFlags::CGEventFlagShift),
        KeyLeftMeta => (0x0008, 0x0018, CGEventFlags::CGEventFlagCommand),
        KeyRightMeta => (0x0010, 0x0018, CGEventFlags::CGEventFlagCommand),
        KeyLeftAlt => (0x0020, 0x0060, CGEventFlags::CGEventFlagAlternate),
        KeyRightAlt => (0x0040, 0x0060, CGEventFlags::CGEventFlagAlternate),
        _ => return None,
    };
    if !flags.contains(kind) {
        return Some(false);
    }
    (flags.bits() & keys != 0).then_some(flags.bits() & bit != 0)
}

/// The event tap callback. Local input waits for this to return, so nothing in
/// here may block.
fn handle_tap_event(
    gate: &Gate,
    state: &mut InputCaptureState,
    event_type: CGEventType,
    cg_ev: &CGEvent,
) -> CallbackResult {
    log::trace!("Got event from tap: {event_type:?}");

    if matches!(
        event_type,
        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput
    ) {
        log::error!("CGEventTap disabled ({event_type:?}), releasing capture");
        // events were and will be missed, what is held is unknown now
        state.held = Default::default();
        state.gesture = state.gesture.interrupted();
        gate.fail(Failure::TapDisabled);
        return CallbackResult::Keep;
    }

    let now = now_ms();
    gate.expire(now);

    let mut events = vec![];
    if let Err(e) = get_events(&event_type, cg_ev, &mut events, &mut state.modifier_state) {
        match gate.session() {
            Some(_) => log::error!("Failed to get events: {e}"),
            None => log::debug!("Failed to get events: {e}"),
        }
    }

    let mut session = gate.session();

    // Did we cross a barrier?
    let dragged = matches!(
        event_type,
        CGEventType::LeftMouseDragged
            | CGEventType::RightMouseDragged
            | CGEventType::OtherMouseDragged
    );
    if session.is_none() && (dragged || matches!(event_type, CGEventType::MouseMoved)) {
        if let Some(crossing) = state.crossed(gate, cg_ev, dragged, now) {
            let (slot, location) = (crossing.slot, cg_ev.location());
            gate.set_crossed_at(CrossedAt {
                pos: crossing.pos,
                x: location.x.floor() as i32,
                y: location.y.floor() as i32,
            });
            if let Some(generation) = gate.grab(slot, now) {
                state.start_capture(gate, cg_ev, crossing);
                state
                    .producer
                    .send(gate, generation, slot, CaptureEvent::Begin);
                return match gate.session() {
                    Some(_) => swallow(cg_ev),
                    None => CallbackResult::Keep,
                };
            }
            if !gate.is_open(slot) {
                gate.report_crossing(slot);
            }
        }
    }

    let capturing = session.is_some();
    let flags_changed = matches!(event_type, CGEventType::FlagsChanged);
    let repeat = matches!(event_type, CGEventType::KeyDown)
        && cg_ev.get_integer_value_field(EventField::KEYBOARD_EVENT_AUTOREPEAT) != 0;

    // whether the local system must not see this event
    let mut withhold = capturing;
    if let [CaptureEvent::Input(Event::Pointer(PointerEvent::Scroll(scroll)))] = &mut events[..] {
        let capture = session.map(|(generation, _)| generation);
        let route = state.gesture.route(scroll.phase, capture);
        withhold = route != Route::Local;
        match route {
            Route::Peer(phase) => scroll.phase = phase,
            Route::Local | Route::Nowhere => events.clear(),
        }
    }
    for event in &events {
        let (code, pressed) = match *event {
            // caps lock reports its lock state, not whether it is held
            CaptureEvent::Input(Event::Keyboard(KeyboardEvent::Key { key, .. }))
                if key == scancode::Linux::KeyCapsLock as u32 =>
            {
                continue;
            }
            CaptureEvent::Input(Event::Keyboard(KeyboardEvent::Key { key, state, .. })) => {
                (key, state != 0)
            }
            CaptureEvent::Input(Event::Pointer(PointerEvent::Button { button, state, .. })) => {
                (button, state != 0)
            }
            _ => continue,
        };
        withhold = if pressed {
            state.held.press(code, capturing, repeat)
        } else {
            state.held.release(code, capturing, flags_changed)
        };
        if capturing && pressed && state.held.release_bind_held(gate) {
            log::info!("releasing capture: release-bind pressed");
            gate.release();
            return swallow(cg_ev);
        }
    }

    if let Some((generation, slot)) = session.take() {
        for event in events {
            state.producer.send(gate, generation, slot, event);
        }
        // Keep (hidden) cursor at the edge of the screen
        if matches!(
            event_type,
            CGEventType::MouseMoved
                | CGEventType::LeftMouseDragged
                | CGEventType::RightMouseDragged
                | CGEventType::OtherMouseDragged
        ) && gate.session().is_some()
        {
            state.reset_cursor(gate);
        }
    }

    if withhold {
        swallow(cg_ev)
    } else {
        CallbackResult::Keep
    }
}

fn swallow(cg_ev: &CGEvent) -> CallbackResult {
    // Returning Drop should stop the event from being processed
    // but core fundation still returns the event
    cg_ev.set_type(CGEventType::Null);
    CallbackResult::Drop
}

fn create_event_tap(
    gate: Arc<Gate>,
    state: InputCaptureState,
    bounds_dirty: Arc<AtomicBool>,
) -> Result<(CGEventTap<'static>, CFRunLoopSource), MacosCaptureCreationError> {
    let cg_events_of_interest: Vec<CGEventType> = vec![
        CGEventType::LeftMouseDown,
        CGEventType::LeftMouseUp,
        CGEventType::RightMouseDown,
        CGEventType::RightMouseUp,
        CGEventType::OtherMouseDown,
        CGEventType::OtherMouseUp,
        CGEventType::MouseMoved,
        CGEventType::LeftMouseDragged,
        CGEventType::RightMouseDragged,
        CGEventType::OtherMouseDragged,
        CGEventType::ScrollWheel,
        CGEventType::KeyDown,
        CGEventType::KeyUp,
        CGEventType::FlagsChanged,
    ];

    // only ever borrowed on the tap thread
    let state = RefCell::new(state);
    let event_tap_callback =
        move |_proxy: CGEventTapProxy, event_type: CGEventType, cg_ev: &CGEvent| {
            let Ok(mut state) = state.try_borrow_mut() else {
                return CallbackResult::Keep;
            };
            if bounds_dirty.swap(false, Ordering::SeqCst) {
                // The macOS display configuration changed — a monitor was plugged
                // in/out, the resolution changed, the arrangement was rearranged,
                // etc. Use the current geometry for barrier crossings and the
                // cursor-warp on capture-start.
                if let Err(e) = state.update_bounds() {
                    log::warn!("failed to refresh display bounds: {e}");
                } else {
                    log::info!("display reconfigured: {:?}", state.bounds);
                }
            }
            while let Ok(edges) = state.edges_rx.try_recv() {
                state.set_edges(edges);
            }
            handle_tap_event(&gate, &mut state, event_type, cg_ev)
        };

    let tap = CGEventTap::new(
        CGEventTapLocation::Session,
        CGEventTapPlacement::HeadInsertEventTap,
        CGEventTapOptions::Default,
        cg_events_of_interest,
        event_tap_callback,
    )
    .map_err(|_| MacosCaptureCreationError::EventTapCreation)?;

    let tap_source: CFRunLoopSource = tap
        .mach_port()
        .create_runloop_source(0)
        .map_err(|_| MacosCaptureCreationError::EventTapCreation)?;

    unsafe {
        CFRunLoop::get_current().add_source(&tap_source, kCFRunLoopCommonModes);
    }

    Ok((tap, tap_source))
}

fn probe(tap: &CGEventTap) -> Probe {
    let port = tap.mach_port().as_concrete_TypeRef() as *mut c_void;
    Probe {
        trusted: unsafe { AXIsProcessTrusted() },
        enabled: unsafe { CGEventTapIsEnabled(port) },
        secure_input: unsafe { IsSecureEventInputEnabled() } != 0,
        uptime_ms: now_ms(),
        wall_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64),
    }
}

fn event_tap_thread(
    gate: Arc<Gate>,
    state: InputCaptureState,
    shutdown: Arc<AtomicBool>,
    ready: std::sync::mpsc::Sender<Result<(), MacosCaptureCreationError>>,
) {
    let bounds_dirty = Arc::new(AtomicBool::new(false));
    let (tap, tap_source) = match create_event_tap(gate.clone(), state, bounds_dirty.clone()) {
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
        Ok(tap) => tap,
    };
    let _ = ready.send(Ok(()));

    // Register a Quartz display-reconfiguration callback so the capture
    // bounds get refreshed when the displays change. The callback runs on
    // this thread's CFRunLoop.
    let display_user_info = Arc::as_ptr(&bounds_dirty) as *mut c_void;
    unsafe {
        CGDisplayRegisterReconfigurationCallback(
            display_reconfiguration_callback,
            display_user_info,
        );
    }

    log::debug!("running CFRunLoop...");
    let mut health = Health::new(probe(&tap));
    // run in slices: `CFRunLoop::stop` is lost if it happens before the loop runs
    while !shutdown.load(Ordering::SeqCst) {
        CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, HEALTH_INTERVAL, false);
        match health.check(probe(&tap)) {
            Verdict::Healthy => {}
            Verdict::Release => {
                log::info!("releasing capture: secure input enabled");
                gate.release();
            }
            Verdict::Fail(failure) => {
                log::error!("event tap unusable: {failure:?}");
                gate.fail(failure);
                break;
            }
        }
    }
    log::debug!("event tap thread exiting!...");

    unsafe {
        CGDisplayRemoveReconfigurationCallback(display_reconfiguration_callback, display_user_info);
        CFRunLoop::get_current().remove_source(&tap_source, kCFRunLoopCommonModes);
    }
    // dropping the tap invalidates its mach port
    drop(tap);
}

/// releases an expired capture even if no input event arrives and the rest of
/// the process hangs
fn watchdog_thread(gate: Arc<Gate>, shutdown: Arc<AtomicBool>) {
    while !shutdown.load(Ordering::SeqCst) {
        gate.expire(now_ms());
        thread::park_timeout(Duration::from_millis(WATCHDOG_INTERVAL_MS));
    }
}

/// Quartz display-reconfiguration callback. Fires twice per change:
/// once with `kCGDisplayBeginConfigurationFlag` set (BEFORE the
/// change is applied — the bounds are still stale at this point),
/// then again afterwards with the actual change flags (Add, Remove,
/// Mode, DesktopShapeChanged, etc.). Skip the begin phase; on the
/// real notification, kick the producer task to refresh bounds.
extern "C" fn display_reconfiguration_callback(_display: u32, flags: u32, user_info: *mut c_void) {
    const K_CG_DISPLAY_BEGIN_CONFIGURATION_FLAG: u32 = 1 << 0;
    if flags & K_CG_DISPLAY_BEGIN_CONFIGURATION_FLAG != 0 {
        return;
    }
    if user_info.is_null() {
        return;
    }
    // SAFETY: user_info points into the Arc held by `event_tap_thread`, which
    // removes this registration before dropping it.
    let bounds_dirty = unsafe { &*(user_info as *const AtomicBool) };
    bounds_dirty.store(true, Ordering::SeqCst);
}

pub struct MacOSInputCapture {
    gate: Arc<Gate>,
    consumer: Consumer,
    edges_tx: std::sync::mpsc::Sender<Vec<(Slot, Edge)>>,
    slots: Slots,
    /// the capture the last item belongs to
    source: Option<CaptureHandle>,
    shutdown: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

/// Which slot of the gate belongs to which capture.
#[derive(Default)]
struct Slots {
    used: Vec<(Slot, CaptureHandle)>,
    next: Slot,
}

impl Slots {
    /// Returns the slots which are not used anymore.
    fn update(&mut self, handles: impl Iterator<Item = CaptureHandle>) -> Vec<Slot> {
        let mut handles: Vec<_> = handles.collect();
        handles.sort_unstable();
        let (used, unused) = std::mem::take(&mut self.used)
            .into_iter()
            .partition(|(_, handle)| handles.contains(handle));
        self.used = used;
        for handle in handles {
            if self.slot(handle).is_some() {
                continue;
            }
            // Not one which has just become free, as the thread of the tap may still
            // believe that it belongs to an edge which is gone.
            let next = (0..SLOTS)
                .map(|i| (self.next + i) % SLOTS)
                .find(|&slot| self.handle(slot).is_none());
            let Some(slot) = next else {
                log::warn!("too many captures, ignoring {handle}");
                break;
            };
            self.used.push((slot, handle));
            self.next = (slot + 1) % SLOTS;
        }
        unused.into_iter().map(|(slot, _)| slot).collect()
    }

    fn iter(&self) -> impl Iterator<Item = (Slot, CaptureHandle)> + '_ {
        self.used.iter().copied()
    }

    fn slot(&self, handle: CaptureHandle) -> Option<Slot> {
        self.iter()
            .find(|&(_, h)| h == handle)
            .map(|(slot, _)| slot)
    }

    fn handle(&self, slot: Slot) -> Option<CaptureHandle> {
        self.iter()
            .find(|&(s, _)| s == slot)
            .map(|(_, handle)| handle)
    }
}

impl MacOSInputCapture {
    pub async fn new() -> Result<Self, MacosCaptureCreationError> {
        request_macos_capture_permissions()?;

        let gate = Arc::new(Gate::new(Box::new(MacCursor)));
        let (event_tx, event_rx) = mpsc::channel(QUEUE_CAPACITY);
        let (edges_tx, edges_rx) = std::sync::mpsc::channel();
        let state = InputCaptureState::new(Producer::new(event_tx), edges_rx)?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();

        // process wide, and leaks: only once, however often the tap is recreated
        static CONFIGURED: AtomicBool = AtomicBool::new(false);
        if !CONFIGURED.load(Ordering::SeqCst) {
            unsafe {
                configure_cf_settings()?;
            }
            CONFIGURED.store(true, Ordering::SeqCst);
        }

        log::info!("Enabling CGEvent tap");
        let mut capture = Self {
            gate: gate.clone(),
            consumer: Consumer::new(event_rx),
            edges_tx,
            slots: Default::default(),
            source: None,
            shutdown: shutdown.clone(),
            threads: vec![],
        };
        let watchdog = (gate.clone(), shutdown.clone());
        capture.threads.push(thread::spawn(move || {
            watchdog_thread(watchdog.0, watchdog.1)
        }));
        capture.threads.push(thread::spawn(move || {
            event_tap_thread(gate, state, shutdown, ready_tx)
        }));

        // wait for event tap creation result
        ready_rx
            .recv()
            .map_err(|_| MacosCaptureCreationError::EventTapCreation)??;

        Ok(capture)
    }

    /// release the capture and tear down both threads
    fn shutdown(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.gate.release();
        for thread in self.threads.drain(..) {
            thread.thread().unpark();
            if thread.join().is_err() {
                log::error!("capture thread panicked");
            }
        }
        // the tap may have grabbed once more before its thread stopped
        self.gate.release();
    }
}

fn request_macos_capture_permissions() -> Result<(), MacosCaptureCreationError> {
    // Call both request functions unconditionally so macOS surfaces both
    // TCC prompts on the very first launch. TCC always returns `false` the
    // first time a permission is requested (the grant only becomes visible
    // on the next process launch), so returning early on the first failure
    // would skip the second prompt and force the user through an extra
    // relaunch just to see it.
    let accessibility = request_accessibility_permission();
    let input_monitoring = request_input_monitoring_permission();

    if !accessibility {
        return Err(MacosCaptureCreationError::AccessibilityPermission);
    }
    if !input_monitoring {
        return Err(MacosCaptureCreationError::InputMonitoringPermission);
    }
    Ok(())
}

fn request_accessibility_permission() -> bool {
    // Silent check. The GUI owns the one-time user-visible prompt at
    // startup (see lan_mouse_gtk::macos_privacy) so retries triggered by
    // clicking the "Reenable" button don't pop a fresh Accessibility
    // alert every time.
    unsafe { AXIsProcessTrusted() }
}

fn request_input_monitoring_permission() -> bool {
    // Silent check, same reasoning as above.
    unsafe { CGPreflightListenEventAccess() }
}

impl Drop for MacOSInputCapture {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[async_trait]
impl Capture for MacOSInputCapture {
    async fn create(&mut self, pos: Position) -> Result<(), CaptureError> {
        // see `set_edges`
        log::debug!("creating capture, {pos}");
        Ok(())
    }

    async fn destroy(&mut self, pos: Position) -> Result<(), CaptureError> {
        log::debug!("destroying capture {pos}");
        Ok(())
    }

    async fn release(&mut self) -> Result<(), CaptureError> {
        self.gate.release_by_consumer();
        Ok(())
    }

    async fn terminate(&mut self) -> Result<(), CaptureError> {
        self.shutdown();
        Ok(())
    }

    fn renew_lease(&mut self) {
        self.gate.renew(now_ms());
    }

    fn set_edges(&mut self, edges: &HashMap<CaptureHandle, Edge>) {
        for slot in self.slots.update(edges.keys().copied()) {
            self.gate.set_open(slot, false);
        }
        let edge = |(slot, handle)| Some((slot, edges.get(&handle)?.clone()));
        let edges = self.slots.iter().filter_map(edge).collect();
        // fails if the thread has ended, then nothing is captured anyway
        let _ = self.edges_tx.send(edges);
    }

    fn set_open(&mut self, id: CaptureHandle, open: bool) {
        if let Some(slot) = self.slots.slot(id) {
            self.gate.set_open(slot, open);
        }
    }

    fn source(&self) -> Option<CaptureHandle> {
        self.source
    }

    fn crossed_at(&self) -> Option<CrossedAt> {
        Some(self.gate.crossed_at())
    }

    fn place_cursor(&mut self, x: i32, y: i32) {
        // may have been captured again
        if self.gate.session().is_some() {
            return;
        }
        let point = CGPoint::new(x.into(), y.into());
        if let Err(e) = CGDisplay::warp_mouse_cursor_position(point) {
            log::warn!("failed to warp mouse cursor: {e}");
        }
        // otherwise the mouse would have no effect for a moment
        if let Err(e) = CGDisplay::associate_mouse_and_mouse_cursor_position(true) {
            log::warn!("failed to re-associate cursor: {e}");
        }
    }

    fn set_release_bind(&mut self, keys: &[scancode::Linux]) {
        self.gate.set_release_bind(keys.iter().map(|&k| k as u32));
    }

    fn measure(&mut self, measure: bool) {
        self.gate.measure(measure);
    }

    fn captured_at(&self) -> Option<Instant> {
        self.consumer.captured_at
    }
}

impl Stream for MacOSInputCapture {
    type Item = Result<(Position, CaptureEvent), CaptureError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        loop {
            let item = ready!(this.gate.poll(cx, &mut this.consumer));
            return Poll::Ready(match item {
                None => None,
                Some(Err(Failure::TapDisabled)) => Some(Err(CaptureError::EventTapDisabled)),
                Some(Err(Failure::PermissionRevoked)) => Some(Err(CaptureError::PermissionRevoked)),
                Some(Ok((slot, event))) => {
                    this.source = match this.slots.handle(slot) {
                        // it was destroyed, but the consumer has to know about a release
                        None if event == CaptureEvent::Released => Some(CaptureHandle::MAX),
                        None => continue,
                        source => source,
                    };
                    // `source` tells more
                    Some(Ok((Position::Left, event)))
                }
            });
        }
    }
}

type CGSConnectionID = u32;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn CGSSetConnectionProperty(
        cid: CGSConnectionID,
        targetCID: CGSConnectionID,
        key: CFStringRef,
        value: CFBooleanRef,
    ) -> CGError;
    fn _CGSDefaultConnection() -> CGSConnectionID;
}

extern "C" {
    fn CGEventSourceSetLocalEventsSuppressionInterval(
        event_source: CGEventSource,
        seconds: CFTimeInterval,
    );
    fn CGPreflightListenEventAccess() -> bool;
    /// `tap` is a `CFMachPortRef`
    fn CGEventTapIsEnabled(tap: *mut c_void) -> bool;

    /// Register a callback invoked when the display configuration
    /// changes (monitor add/remove, resolution change, mirror,
    /// rearrange, etc). See Quartz Display Services Reference.
    fn CGDisplayRegisterReconfigurationCallback(
        callback: extern "C" fn(u32, u32, *mut c_void),
        user_info: *mut c_void,
    ) -> CGError;
    fn CGDisplayRemoveReconfigurationCallback(
        callback: extern "C" fn(u32, u32, *mut c_void),
        user_info: *mut c_void,
    ) -> CGError;
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
}

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    /// `Boolean` from HIToolbox
    fn IsSecureEventInputEnabled() -> u8;
}

unsafe fn configure_cf_settings() -> Result<(), MacosCaptureCreationError> {
    // When we warp the cursor using CGWarpMouseCursorPosition local events are suppressed for a short time
    // this leeds to the cursor not flowing when crossing back from a clinet, set this to to 0 stops the warp
    // from working, set a low value by trial and error, 0.05s seems good. 0.25s is the default
    let event_source = CGEventSource::new(CGEventSourceStateID::CombinedSessionState)
        .map_err(|_| MacosCaptureCreationError::EventSourceCreation)?;
    CGEventSourceSetLocalEventsSuppressionInterval(event_source, 0.05);
    // FIXME Memory Leak

    // This is a private settings that allows the cursor to be hidden while in the background.
    // It is used by Barrier and other apps.
    let key = CString::new("SetsCursorInBackground").unwrap();
    let cf_key = CFStringCreateWithCString(
        kCFAllocatorDefault,
        key.as_ptr() as *const c_char,
        kCFStringEncodingUTF8,
    );
    if CGSSetConnectionProperty(
        _CGSDefaultConnection(),
        _CGSDefaultConnection(),
        cf_key,
        kCFBooleanTrue,
    ) != kCGErrorSuccess
    {
        return Err(MacosCaptureCreationError::CGCursorProperty);
    }
    CFRelease(cf_key as *const c_void);
    Ok(())
}

// From X11/X.h
bitflags! {
    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
    struct XMods: u32 {
        const ShiftMask = (1<<0);
        const LockMask = (1<<1);
        const ControlMask = (1<<2);
        const Mod1Mask = (1<<3);
        const Mod2Mask = (1<<4);
        const Mod3Mask = (1<<5);
        const Mod4Mask = (1<<6);
        const Mod5Mask = (1<<7);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gate::Queued;
    use core_graphics::event::{CGMouseButton, ScrollEventUnit};

    /// where it was moved to
    #[derive(Clone, Default)]
    struct FakeCursor(Arc<Mutex<Vec<(f64, f64)>>>);

    impl Cursor for FakeCursor {
        fn hide(&self) {}
        fn show(&self) {}
        fn warp(&self, x: f64, y: f64) {
            self.0.lock().unwrap().push((x, y));
        }
    }

    fn tap_state(
        edges: Vec<(Slot, Edge)>,
        bounds: Bounds,
    ) -> (InputCaptureState, mpsc::Receiver<Queued>) {
        let (tx, rx) = mpsc::channel(QUEUE_CAPACITY);
        let state = InputCaptureState {
            enter_position: None,
            displays: vec![],
            bounds,
            edges,
            // nothing changes
            edges_rx: std::sync::mpsc::channel().1,
            push: Default::default(),
            modifier_state: Default::default(),
            held: Default::default(),
            gesture: Default::default(),
            producer: Producer::new(tx),
        };
        (state, rx)
    }

    /// Like below, these events only exist in memory.
    #[test]
    fn pointer_only_crosses_where_a_device_is() {
        let cursor = FakeCursor::default();
        let gate = Gate::new(Box::new(cursor.clone()));
        // a slow test must not release the capture
        gate.renew(now_ms() + 60_000);
        gate.set_open(1, true);
        // the one below it does not respond
        let edges = vec![(1, right(0, 400)), (2, right(400, 700))];
        let bounds = Bounds {
            xmin: 0.,
            xmax: 1500.,
            ymin: 0.,
            ymax: 1000.,
        };
        let (mut state, rx) = tap_state(edges, bounds);
        let mut consumer = Consumer::new(rx);
        for (y, dx, keep, begins) in [
            // beside both of them
            (800., 20, true, None),
            // away from it
            (100., -5, true, None),
            // only reported
            (500., 20, true, Some((2, CaptureEvent::Crossed))),
            (100., 20, false, Some((1, CaptureEvent::Begin))),
        ] {
            let source = CGEventSource::new(CGEventSourceStateID::Private).expect("event source");
            let at = CGPoint::new(1499.5, y);
            let event =
                CGEvent::new_mouse_event(source, CGEventType::MouseMoved, at, CGMouseButton::Left)
                    .expect("mouse event");
            // each of these is on its own, the cursor has not moved there from the last one
            state.push = Default::default();
            event.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_X, dx);
            let result = handle_tap_event(&gate, &mut state, CGEventType::MouseMoved, &event);
            assert_eq!(matches!(result, CallbackResult::Keep), keep, "{y} {dx}");
            let mut cx = Context::from_waker(std::task::Waker::noop());
            let item = match gate.poll(&mut cx, &mut consumer) {
                Poll::Ready(Some(Ok(item))) => Some(item),
                _ => None,
            };
            assert_eq!(item, begins, "{y} {dx}");
            if begins.is_some() {
                let crossed = CrossedAt {
                    pos: Position::Right,
                    x: 1499,
                    y: y as i32,
                };
                assert_eq!(gate.crossed_at(), crossed);
            }
            assert_eq!(gate.session().is_some(), !keep);
        }
        // it is kept at the edge
        assert_eq!(*cursor.0.lock().unwrap(), [(1499., 100.)]);
        // it would leave its gesture to the other test
        std::mem::forget(state);
    }

    /// These only exist in memory as well.
    #[test]
    fn touching_an_edge_does_not_cross_it() {
        let gate = Gate::new(Box::new(FakeCursor::default()));
        gate.renew(now_ms() + 60_000);
        gate.set_open(1, true);
        let display = Display {
            x: 0,
            y: 0,
            width: 1500,
            height: 1000,
        };
        let bounds = Bounds::around(&[display]).expect("bounds");
        let (mut state, _rx) = tap_state(vec![], bounds);
        state.displays = vec![display];
        state.set_edges(vec![(1, right(0, 1000))]);
        let mut moved = |event_type, x: f64, y: f64, dx: i64| {
            let source = CGEventSource::new(CGEventSourceStateID::Private).expect("event source");
            let at = CGPoint::new(x, y);
            let event = CGEvent::new_mouse_event(source, event_type, at, CGMouseButton::Left)
                .expect("mouse event");
            event.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_X, dx);
            handle_tap_event(&gate, &mut state, event_type, &event);
            let captured = gate.session().is_some();
            gate.release();
            captured
        };
        use CGEventType::{LeftMouseDragged, MouseMoved};
        // into the corner, and against it
        for (x, dx) in [(1300., 150), (1450., 150), (1499., 100), (1499., 30)] {
            assert!(!moved(MouseMoved, x, 5., dx), "{x}");
        }
        // something is dragged there
        assert!(!moved(LeftMouseDragged, 1499., 500., 300));
        assert!(!moved(MouseMoved, 1400., 500., -99));
        // it is not there yet
        assert!(!moved(MouseMoved, 1450., 500., 50));
        assert!(moved(MouseMoved, 1499., 500., 80));
        // back again, and a hand which is not steady
        for (x, dx) in [(1499., 2), (1498., -1), (1499., 5), (1499., 5), (1499., 5)] {
            assert!(!moved(MouseMoved, x, 500., dx), "{x} {dx}");
        }
        assert!(moved(MouseMoved, 1499., 500., 60));
        // it would leave its gesture to the other test
        std::mem::forget(state);
    }

    /// Calls the callback with events which only exist in memory. There is no tap, so
    /// nothing is captured.
    #[test]
    fn scroll_events_go_where_their_gesture_began() {
        const LOCAL: bool = false;
        const CAPTURED: bool = true;
        let gate = Gate::new(Box::new(FakeCursor::default()));
        // a slow test must not release the capture
        gate.renew(now_ms() + 60_000);
        gate.set_open(0, true);
        let (mut state, rx) = tap_state(vec![], Bounds::default());
        let mut consumer = Consumer::new(rx);
        // phase of the fingers and of the momentum, whether there is a capture,
        // whether the local system sees it, and what the peer gets
        for (phase, momentum, capture, keep, sent) in [
            (1, 0, LOCAL, true, None),
            (2, 0, CAPTURED, false, None),
            (4, 0, CAPTURED, true, None),
            (1, 0, CAPTURED, false, Some(ScrollPhase::Began)),
            (4, 0, CAPTURED, false, Some(ScrollPhase::Ended)),
            (0, 1, CAPTURED, false, Some(ScrollPhase::MomentumBegan)),
            (0, 2, LOCAL, false, None),
            (0, 3, LOCAL, false, None),
            // without a beginning
            (2, 0, LOCAL, true, None),
            (2, 0, CAPTURED, false, Some(ScrollPhase::None)),
            // still going on when the tap is disabled
            (1, 0, CAPTURED, false, Some(ScrollPhase::Began)),
        ] {
            match capture {
                CAPTURED if gate.session().is_none() => {
                    gate.grab(0, now_ms()).expect("grab");
                }
                LOCAL => {
                    gate.release();
                }
                _ => {}
            }
            let source = CGEventSource::new(CGEventSourceStateID::Private).expect("event source");
            let event = CGEvent::new_scroll_event(source, ScrollEventUnit::PIXEL, 1, 5, 0, 0)
                .expect("scroll event");
            event.set_integer_value_field(99, phase);
            event.set_integer_value_field(123, momentum);
            let result = handle_tap_event(&gate, &mut state, CGEventType::ScrollWheel, &event);
            let step = (phase, momentum, capture);
            assert_eq!(matches!(result, CallbackResult::Keep), keep, "{step:?}");

            let mut received = vec![];
            let mut cx = Context::from_waker(std::task::Waker::noop());
            while let Poll::Ready(Some(Ok((_, event)))) = gate.poll(&mut cx, &mut consumer) {
                if let CaptureEvent::Input(Event::Pointer(PointerEvent::Scroll(scroll))) = event {
                    received.push(scroll.phase);
                }
            }
            assert_eq!(received, Vec::from_iter(sent), "{step:?}");
        }

        // the next tap takes over what is left. No other test drops a state.
        let disabled =
            CGEvent::new(CGEventSource::new(CGEventSourceStateID::Private).expect("event source"))
                .expect("event");
        handle_tap_event(
            &gate,
            &mut state,
            CGEventType::TapDisabledByTimeout,
            &disabled,
        );
        drop(state);
        let interrupted = *INTERRUPTED.lock().unwrap();
        let (at, _) = interrupted.expect("gesture");
        for (ms, route) in [
            (500, Route::Nowhere),
            // it cannot be the same gesture anymore
            (MAX_MOMENTUM_MS, Route::Local),
        ] {
            let mut gesture = resume_gesture(interrupted, at + ms);
            assert_eq!(gesture.route(ScrollPhase::Changed, None), route);
        }
    }

    #[test]
    fn scrolling_keeps_its_fractions_and_phases() {
        // what the fields of a CGEvent return
        let event = |phase: f64, momentum: f64| {
            move |field: CGEventField| match field {
                93 => -1.0 / 65536.0,
                94 => 0.25,
                96 => -7.,
                97 => 3.,
                99 => phase,
                123 => momentum,
                _ => panic!("{field}"),
            }
        };
        let scroll = |phase, sign: f32| Scroll {
            phase,
            dx: 3. * sign,
            dy: -7. * sign,
            lines_x: 0.25 * sign,
            lines_y: -sign / 65536.0,
        };
        for (cg_phase, cg_momentum, phase) in [
            (0., 0., ScrollPhase::None),
            (128., 0., ScrollPhase::MayBegin),
            (1., 0., ScrollPhase::Began),
            (2., 0., ScrollPhase::Changed),
            (4., 0., ScrollPhase::Ended),
            (8., 0., ScrollPhase::Cancelled),
            (0., 1., ScrollPhase::MomentumBegan),
            (0., 2., ScrollPhase::MomentumChanged),
            (0., 3., ScrollPhase::MomentumEnded),
        ] {
            let event = event(cg_phase, cg_momentum);
            assert_eq!(fine_scroll(false, event), Some(scroll(phase, 1.)));
            // the system has inverted it, which is not what the fingers did
            assert_eq!(fine_scroll(true, event), Some(scroll(phase, -1.)));
        }
    }

    #[test]
    fn end_of_a_gesture_has_no_distance() {
        let event = |phase| move |field| if field == 99 { phase } else { 0. };
        assert_eq!(fine_scroll(true, event(0.)), None);
        let end = Scroll {
            phase: ScrollPhase::Ended,
            ..Default::default()
        };
        assert_eq!(fine_scroll(true, event(4.)), Some(end));
    }

    #[test]
    fn both_modifier_keys_of_a_kind_are_told_apart() {
        const LEFT: u32 = scancode::Linux::KeyLeftShift as u32;
        const RIGHT: u32 = scancode::Linux::KeyRightShift as u32;
        let shift = CGEventFlags::CGEventFlagShift.bits();
        let state = |key, bits| modifier_key_state(key, CGEventFlags::from_bits_retain(bits));
        // left pressed, right pressed, left released, right released
        assert_eq!(state(LEFT, shift | 2), Some(true));
        assert_eq!(state(RIGHT, shift | 6), Some(true));
        assert_eq!(state(LEFT, shift | 4), Some(false));
        assert_eq!(state(RIGHT, 0), Some(false));
        // unknown which one it is
        assert_eq!(state(LEFT, shift), None);
        assert_eq!(state(scancode::Linux::KeyCapsLock as u32, shift | 2), None);
        assert_eq!(state(scancode::Linux::KeyA as u32, 0), None);
    }

    fn motion(x: f64, y: f64, dx: f64, dy: f64) -> Motion {
        Motion { x, y, dx, dy }
    }

    fn right(from: i32, to: i32) -> Edge {
        Edge {
            barriers: vec![Barrier {
                pos: Position::Right,
                at: 1500,
                from,
                to,
            }],
            ..Default::default()
        }
    }

    fn whole(pos: Position) -> Edge {
        Edge {
            whole: Some(pos),
            ..Default::default()
        }
    }

    const BOUNDS: Bounds = Bounds {
        xmin: 0.,
        xmax: 4000.,
        ymin: -200.,
        ymax: 1200.,
    };

    #[test]
    fn only_the_stretch_of_a_device_is_crossed() {
        let edges = [(1, right(0, 400)), (2, right(400, 700))];
        let slot = |motion| crossed(&edges, &BOUNDS, |_| true, motion).map(|c| c.slot);
        assert_eq!(slot(motion(1499.9, 0., 1., 0.)), Some(1));
        assert_eq!(slot(motion(1499.9, 399.9, 1., 0.)), Some(1));
        assert_eq!(slot(motion(1499.9, 400., 1., 0.)), Some(2));
        // beside it
        assert_eq!(slot(motion(1499.9, 700., 1., 0.)), None);
        assert_eq!(slot(motion(1499.9, -0.1, 1., 0.)), None);
        // along the edge, and away from it
        assert_eq!(slot(motion(1499.9, 100., 0., 5.)), None);
        assert_eq!(slot(motion(1499.9, 100., -1., 0.)), None);
        // on another display, behind what is at this edge
        assert_eq!(slot(motion(2500., 100., 5., 0.)), None);
    }

    #[test]
    fn device_which_does_not_respond_does_not_block_others() {
        let edges = [(1, right(0, 400)), (2, right(400, 700))];
        let slot = |y| crossed(&edges, &BOUNDS, |slot| slot == 2, motion(1499., y, 9., 0.));
        // only reported
        assert_eq!(slot(100.).map(|c| c.slot), Some(1));
        assert_eq!(slot(500.).map(|c| c.slot), Some(2));
        // both at the same place
        let edges = [(1, whole(Position::Right)), (2, whole(Position::Right))];
        let at = motion(3999., 100., 1., 0.);
        for open in [1, 2] {
            let crossing = crossed(&edges, &BOUNDS, |slot| slot == open, at);
            assert_eq!(crossing.map(|c| c.slot), Some(open));
        }
    }

    #[test]
    fn placed_devices_come_before_whole_sides() {
        let mut edges = [(1, whole(Position::Right)), (2, right(0, 400))];
        edges[1].1.barriers[0].at = 4000;
        let slot = |edges: &[_], y| {
            let crossing = crossed(edges, &BOUNDS, |slot| slot == 1, motion(3999., y, 1., 0.));
            crossing.map(|c| c.slot)
        };
        assert_eq!(slot(&edges, 100.), Some(2));
        assert_eq!(slot(&edges, 500.), Some(1));
        // the way back to a device which controls this one comes first
        edges.swap(0, 1);
        let way_back = Edge {
            first: true,
            ..whole(Position::Right)
        };
        let edges = [&edges[..], &[(3, way_back)]].concat();
        assert_eq!(slot(&edges, 100.), Some(3));
    }

    #[test]
    fn bounds_shrink_when_a_display_is_removed() {
        let laptop = Display {
            x: 0,
            y: 0,
            width: 1500,
            height: 1000,
        };
        let monitor = Display {
            x: 1500,
            y: -200,
            width: 2500,
            height: 1400,
        };
        assert_eq!(Bounds::around(&[laptop, monitor]), Some(BOUNDS));
        let xmax = |displays: &[_]| Bounds::around(displays).map(|b| (b.xmin, b.xmax));
        assert_eq!(xmax(&[laptop]), Some((0., 1500.)));
        assert_eq!(xmax(&[monitor]), Some((1500., 4000.)));
        assert_eq!(xmax(&[]), None);
    }

    #[test]
    fn slots_are_not_reused_at_once() {
        let mut slots = Slots::default();
        assert!(slots.update([7, 5].into_iter()).is_empty());
        assert_eq!((slots.slot(5), slots.slot(7)), (Some(0), Some(1)));
        assert_eq!(slots.update([7, 9].into_iter()), [0]);
        assert_eq!((slots.slot(7), slots.slot(9)), (Some(1), Some(2)));
        assert_eq!((slots.handle(0), slots.handle(2)), (None, Some(9)));
        // more than there is room for
        slots.update(0..1000);
        assert_eq!(slots.used.len(), usize::from(SLOTS));
        assert_eq!(slots.slot(7), Some(1));
    }
}
