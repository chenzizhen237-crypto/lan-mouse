use crate::scroll_accumulator::Scroll120Accumulator;

use super::{
    Emulation, EmulationHandle,
    cursor::{CursorTracker, Display, Point, Screen},
    error::EmulationError,
    key_repeat::{KeyRepeat, Keyboard},
};
use async_trait::async_trait;
use bitflags::bitflags;
use core_foundation::{base::TCFType, string::CFString};
use core_foundation_sys::preferences::{
    CFPreferencesGetAppBooleanValue, kCFPreferencesAnyApplication,
};
use core_graphics::display::{CGDisplay, CGPoint};
use core_graphics::event::{
    CGEvent, CGEventField, CGEventFlags, CGEventTapLocation, CGEventType, CGKeyCode, CGMouseButton,
    EventField, ScrollEventUnit,
};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use input_event::{
    BTN_BACK, BTN_FORWARD, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, Event, KeyboardEvent, PointerEvent,
    Scroll, ScrollPhase, scancode,
};
use keycode::{KeyMap, KeyMapping};
use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;
use std::time::{Duration, Instant};

use super::error::MacOSEmulationCreationError;

const DOUBLE_CLICK_INTERVAL: Duration = Duration::from_millis(500);

/// lines scrolled per wheel detent (120 units)
const LINES_PER_STEP: i32 = 3;

pub(crate) struct MacOSEmulation {
    /// global event source for all events
    event_source: CGEventSource,
    cursor: CursorTracker,
    key_repeat: KeyRepeat<MacKeyboard>,
    /// current state of the mouse buttons (tracked by evdev button code)
    pressed_buttons: HashSet<u32>,
    /// button previously pressed (evdev button code)
    previous_button: Option<u32>,
    /// timestamp of previous click (button down)
    previous_button_click: Option<Instant>,
    /// click state, i.e. number of clicks in quick succession
    button_click_state: i64,
    /// Which modifier keys are held, as device-dependent bits: there may be two of
    /// each kind.
    modifier_keys: u64,
    /// current modifier state
    modifier_state: Rc<Cell<XMods>>,
    /// cached key for `natural_scroll_enabled`
    natural_scroll_key: CFString,
    /// accumulates high-resolution scroll into whole lines
    scroll_accumulator: Scroll120Accumulator,
    /// see [`scroll_event`]
    scroll_rest: (f32, f32),
}

/// Maps an evdev button code to the CGEventType used for drag events.
fn drag_event_type(button: u32) -> CGEventType {
    match button {
        BTN_LEFT => CGEventType::LeftMouseDragged,
        BTN_RIGHT => CGEventType::RightMouseDragged,
        // middle, back, forward, and any other button all use OtherMouseDragged
        _ => CGEventType::OtherMouseDragged,
    }
}

/// Whether "Natural Scrolling" (`com.apple.swipescrolldirection`) is on. Real HID devices get
/// this applied before their CGEvent exists; synthetic events bypass it, so we replicate it here
/// to match what a real mouse would do on this Mac. See lan-mouse#481.
fn natural_scroll_enabled(key: &CFString) -> bool {
    let mut key_exists_and_valid = 0;
    let value = unsafe {
        CFPreferencesGetAppBooleanValue(
            key.as_concrete_TypeRef(),
            kCFPreferencesAnyApplication,
            &mut key_exists_and_valid,
        )
    };
    // default to enabled (macOS's factory default) if unset/invalid
    key_exists_and_valid == 0 || value != 0
}

unsafe impl Send for MacOSEmulation {}

struct MacScreen<'a>(&'a CGEventSource);

impl Screen for MacScreen<'_> {
    fn cursor(&self) -> Option<Point> {
        let event = CGEvent::new(self.0.clone()).ok()?;
        let CGPoint { x, y } = event.location();
        Some(Point { x, y })
    }

    fn displays(&self) -> Option<Vec<Display>> {
        let ids = CGDisplay::active_displays()
            .inspect_err(|e| log::warn!("error getting active displays: {e}"))
            .ok()?;
        let displays = ids.into_iter().filter_map(|id| {
            let bounds = CGDisplay::new(id).bounds();
            let (origin, size) = (bounds.origin, bounds.size);
            Display::new(origin.x, origin.y, size.width, size.height)
        });
        Some(displays.collect())
    }
}

impl MacOSEmulation {
    pub(crate) fn new() -> Result<Self, MacOSEmulationCreationError> {
        request_macos_emulation_permissions()?;
        Self::without_permissions()
    }

    /// Nothing it posts has an effect without the permissions.
    fn without_permissions() -> Result<Self, MacOSEmulationCreationError> {
        let event_source = CGEventSource::new(CGEventSourceStateID::CombinedSessionState)
            .map_err(|_| MacOSEmulationCreationError::EventSourceCreation)?;
        let modifier_state = Rc::new(Cell::new(XMods::empty()));
        let keyboard = MacKeyboard {
            event_source: event_source.clone(),
            modifiers: modifier_state.clone(),
        };
        Ok(Self {
            event_source,
            cursor: CursorTracker::default(),
            pressed_buttons: HashSet::new(),
            previous_button: None,
            previous_button_click: None,
            button_click_state: 0,
            key_repeat: KeyRepeat::new(keyboard),
            modifier_keys: 0,
            modifier_state,
            natural_scroll_key: CFString::new("com.apple.swipescrolldirection"),
            scroll_accumulator: Scroll120Accumulator::new(120 / LINES_PER_STEP),
            scroll_rest: (0., 0.),
        })
    }
}

#[derive(Clone)]
struct MacKeyboard {
    event_source: CGEventSource,
    modifiers: Rc<Cell<XMods>>,
}

impl Keyboard for MacKeyboard {
    /// Posts a key with the current modifiers.
    ///
    /// Do NOT call update_modifiers here: `key` is a Mac CGKeyCode but
    /// update_modifiers expects a Linux evdev scancode, and the two codespaces
    /// collide (e.g. Mac LeftShift=56 == Linux KeyLeftAlt=56, Mac Down=125 ==
    /// Linux KeyLeftMeta=125), corrupting modifier state for chords like
    /// Shift+Option+X or Cmd+Down. Modifier state is owned by consume(), which
    /// calls update_modifiers with the Linux scancode of the client's event.
    fn post(&self, key: u16, pressed: bool) {
        key_event(
            self.event_source.clone(),
            key,
            pressed.into(),
            self.modifiers.get(),
        );
    }
}

fn request_macos_emulation_permissions() -> Result<(), MacOSEmulationCreationError> {
    // Request both permissions up front so the user sees both TCC prompts
    // on the first launch. See the matching comment in input-capture/src/
    // macos.rs::request_macos_capture_permissions for the rationale.
    let accessibility = request_accessibility_permission();
    let input_control = request_input_control_permission();

    if !accessibility {
        return Err(MacOSEmulationCreationError::AccessibilityPermission);
    }
    if !input_control {
        return Err(MacOSEmulationCreationError::InputControlPermission);
    }
    Ok(())
}

fn request_accessibility_permission() -> bool {
    // Silent check. The GUI owns the one-time user-visible prompt at
    // startup (see lan_mouse_gtk::macos_privacy).
    unsafe { AXIsProcessTrusted() }
}

fn request_input_control_permission() -> bool {
    unsafe { CGPreflightPostEventAccess() }
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightPostEventAccess() -> bool;
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
}

/// Mac virtual key codes for the four arrow keys.
const MAC_KEY_LEFT: u16 = 0x7B;
const MAC_KEY_RIGHT: u16 = 0x7C;
const MAC_KEY_DOWN: u16 = 0x7D;
const MAC_KEY_UP: u16 = 0x7E;

/// Creates the event a touchpad of this device would cause.
///
/// Apps scroll by the whole points (`NSEvent.scrollingDeltaY`) or by the lines
/// (`NSEvent.deltaY`), which have a fraction. `rest` are the fractions of points
/// which were not scrolled yet, a Mac does not send any.
fn scroll_event(
    source: CGEventSource,
    scroll: Scroll,
    natural: bool,
    rest: &mut (f32, f32),
) -> Option<CGEvent> {
    // CGEventTypes.h, except for the last one: `isDirectionInvertedFromDevice`
    const SCROLL_PHASE: CGEventField = 99;
    const MOMENTUM_PHASE: CGEventField = 123;
    const DIRECTION_INVERTED_FROM_DEVICE: CGEventField = 137;
    // `CGScrollPhase` and `CGMomentumScrollPhase`
    let (phase, momentum) = match scroll.phase {
        ScrollPhase::None => (0, 0),
        ScrollPhase::Began => (1, 0),
        ScrollPhase::Changed => (2, 0),
        ScrollPhase::Ended => (4, 0),
        ScrollPhase::Cancelled => (8, 0),
        ScrollPhase::MayBegin => (128, 0),
        ScrollPhase::MomentumBegan => (0, 1),
        ScrollPhase::MomentumChanged => (0, 2),
        ScrollPhase::MomentumEnded => (0, 3),
    };
    if scroll.phase.begins() {
        *rest = (0., 0.);
    }
    let whole = |value: f32, rest: &mut f32| {
        let sum = value + *rest;
        *rest = sum.fract();
        let sum = sum as i32;
        if natural { sum.saturating_neg() } else { sum }
    };
    let lines = |value: f32| f64::from(if natural { -value } else { value });
    let (x, y) = (whole(scroll.dx, &mut rest.0), whole(scroll.dy, &mut rest.1));
    // also sets the lines, but only to a tenth of the whole points
    let event = CGEvent::new_scroll_event(source, ScrollEventUnit::PIXEL, 2, y, x, 0).ok()?;
    for (field, value) in [
        (
            EventField::SCROLL_WHEEL_EVENT_FIXED_POINT_DELTA_AXIS_1,
            lines(scroll.lines_y),
        ),
        (
            EventField::SCROLL_WHEEL_EVENT_FIXED_POINT_DELTA_AXIS_2,
            lines(scroll.lines_x),
        ),
    ] {
        event.set_double_value_field(field, value);
    }
    for (field, value) in [
        (SCROLL_PHASE, phase),
        (MOMENTUM_PHASE, momentum),
        (DIRECTION_INVERTED_FROM_DEVICE, natural.into()),
    ] {
        event.set_integer_value_field(field, value);
    }
    Some(event)
}

fn is_arrow_key(key: u16) -> bool {
    matches!(
        key,
        MAC_KEY_LEFT | MAC_KEY_RIGHT | MAC_KEY_DOWN | MAC_KEY_UP
    )
}

/// Mac virtual key codes for F1 through F20.
const MAC_FUNCTION_KEYS: [u16; 20] = [
    0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, // F1-F10
    0x67, 0x6F, 0x69, 0x6B, 0x71, 0x6A, 0x40, 0x4F, 0x50, 0x5A, // F11-F20
];

fn is_function_key(key: u16) -> bool {
    MAC_FUNCTION_KEYS.contains(&key)
}

fn key_event(event_source: CGEventSource, key: u16, state: u8, modifiers: XMods) {
    let event = match CGEvent::new_keyboard_event(event_source, key, state != 0) {
        Ok(e) => e,
        Err(_) => {
            log::warn!("unable to create key event");
            return;
        }
    };
    let mut flags = to_cgevent_flags(modifiers);
    // Hardware-generated arrow keys on macOS carry NumericPad + SecondaryFn.
    // CGEventTap-based hotkey matchers (e.g. tiling window managers) check
    // these flags to recognize navigation keys; without them synthesized
    // arrow chords fall through to the focused app.
    if is_arrow_key(key) {
        flags |= CGEventFlags::CGEventFlagNumericPad | CGEventFlags::CGEventFlagSecondaryFn;
    }
    // Hardware-generated F-keys carry SecondaryFn, and macOS stores F-key
    // shortcuts (System Settings > Keyboard Shortcuts) with that flag, so
    // without it e.g. a screenshot bound to F13 never fires.
    if is_function_key(key) {
        flags |= CGEventFlags::CGEventFlagSecondaryFn;
    }
    event.set_flags(flags);
    event.post(CGEventTapLocation::HID);
}

/// Posts a `FlagsChanged` event for a modifier key.
///
/// The event MUST carry the modifier's real virtual keycode. A bare
/// `CGEvent::new()` defaults to keycode 0 (`kVK_ANSI_A`), so every modifier
/// change arrived in apps as a phantom "A" key event — holding Ctrl registered
/// as Ctrl+A and shortcut recorders captured "A" (issue #450).
///
/// Carrying the real keycode also matters for consumers that track *physical*
/// modifier transitions through AppKit's `flagsChanged(with:)` rather than the
/// flags on the key-down event — notably Apple Virtualization.framework guest
/// views (`VZVirtualMachineView`), which derive guest modifier state from these
/// `FlagsChanged` events. The event is built as a key-down so it gets a valid
/// keycode; the type is then overridden to `FlagsChanged` and the *current*
/// modifier flags (already updated by the caller) describe the new state.
fn modifier_key_event(event_source: CGEventSource, key: u16, depressed: XMods, held: u64) {
    let Ok(event) = CGEvent::new_keyboard_event(event_source, key, true) else {
        log::warn!("could not create modifier key event");
        return;
    };
    event.set_type(CGEventType::FlagsChanged);
    event.set_flags(modifier_flags_changed_flags(depressed, held));
    event.post(CGEventTapLocation::HID);
}

// device-dependent bits of the modifier keys (IOLLEvent.h)
const NX_DEVICE_L_CTRL: u64 = 0x0000_0001;
const NX_DEVICE_L_SHIFT: u64 = 0x0000_0002;
const NX_DEVICE_R_SHIFT: u64 = 0x0000_0004;
const NX_DEVICE_L_CMD: u64 = 0x0000_0008;
const NX_DEVICE_R_CMD: u64 = 0x0000_0010;
const NX_DEVICE_L_ALT: u64 = 0x0000_0020;
const NX_DEVICE_R_ALT: u64 = 0x0000_0040;
const NX_DEVICE_R_CTRL: u64 = 0x0000_2000;

const SHIFT_KEYS: u64 = NX_DEVICE_L_SHIFT | NX_DEVICE_R_SHIFT;
const CTRL_KEYS: u64 = NX_DEVICE_L_CTRL | NX_DEVICE_R_CTRL;
const ALT_KEYS: u64 = NX_DEVICE_L_ALT | NX_DEVICE_R_ALT;
const CMD_KEYS: u64 = NX_DEVICE_L_CMD | NX_DEVICE_R_CMD;

/// Builds the flag set for a modifier `FlagsChanged` event.
///
/// Combines the device-INDEPENDENT modifier word (what ordinary AppKit apps
/// read) with the device-DEPENDENT low-word bits (IOKit `NX_DEVICE*KEYMASK` from
/// `IOKit/hidsystem/IOLLEvent.h`) that a real hardware keyboard sets.
///
/// This matters for Apple Virtualization.framework guest views
/// (`VZVirtualMachineView`, used by UTM's Apple backend, Parallels' macOS
/// guests, VirtualBuddy, etc.): they derive the guest's modifier state from the
/// `flagsChanged(with:)` responder method and read the device-dependent low
/// word, not the per-key flags. macOS does NOT synthesize the low-word bits for
/// posted (synthetic) events, so until we set them ourselves Cmd/Ctrl/Shift/Opt
/// chords reached the guest unmodified (Shift+2 → "2", Cmd+C did nothing).
///
/// Ordinary apps mask incoming events to the device-independent word
/// (`deviceIndependentFlagsMask`) and ignore these bits, so emitting them is
/// hardware-faithful and safe for every app — no VM/bundle-id detection is
/// required. See issue #450 and https://developer.apple.com/forums/thread/766014
///
/// `held` are the device-dependent bits of the keys which are down. A peer may
/// report a modifier without the key it belongs to. The left one is assumed then,
/// except for AltGr (Mod5 / ISO_Level3_Shift), which is physically the right Alt.
fn modifier_flags_changed_flags(depressed: XMods, held: u64) -> CGEventFlags {
    let mut device_bits: u64 = 0;
    for (mask, keys, default) in [
        (XMods::ShiftMask, SHIFT_KEYS, NX_DEVICE_L_SHIFT),
        (XMods::ControlMask, CTRL_KEYS, NX_DEVICE_L_CTRL),
        (XMods::Mod1Mask, ALT_KEYS, NX_DEVICE_L_ALT),
        (XMods::Mod5Mask, ALT_KEYS, NX_DEVICE_R_ALT),
        (XMods::Mod4Mask, CMD_KEYS, NX_DEVICE_L_CMD),
    ] {
        if depressed.contains(mask) {
            device_bits |= match held & keys {
                0 => default,
                keys => keys,
            };
        }
    }

    // CGEventFlagNonCoalesced is bit 8 (0x100), the marker a real hardware
    // FlagsChanged carries on both press and release; VZ expects it present.
    let flags = to_cgevent_flags(depressed) | CGEventFlags::CGEventFlagNonCoalesced;
    CGEventFlags::from_bits_retain(flags.bits() | device_bits)
}

#[async_trait]
impl Emulation for MacOSEmulation {
    async fn consume(
        &mut self,
        event: Event,
        _handle: EmulationHandle,
    ) -> Result<(), EmulationError> {
        log::trace!("{event:?}");
        match event {
            Event::Pointer(pointer_event) => {
                match pointer_event {
                    PointerEvent::Motion { time: _, dx, dy } => {
                        let screen = MacScreen(&self.event_source);
                        let moved = self.cursor.move_by(dx, dy, Instant::now(), &screen);
                        let Some(moved) = moved else {
                            log::warn!("could not get mouse location!");
                            return Ok(());
                        };

                        // If any button is held, emit a drag event for it;
                        // otherwise emit a normal mouse-moved event.
                        let event_type = self
                            .pressed_buttons
                            .iter()
                            .next()
                            .map(|&btn| drag_event_type(btn))
                            .unwrap_or(CGEventType::MouseMoved);
                        let event = match CGEvent::new_mouse_event(
                            self.event_source.clone(),
                            event_type,
                            CGPoint::new(moved.to.x, moved.to.y),
                            CGMouseButton::Left,
                        ) {
                            Ok(e) => e,
                            Err(_) => {
                                log::warn!("mouse event creation failed!");
                                return Ok(());
                            }
                        };
                        event.set_integer_value_field(
                            EventField::MOUSE_EVENT_DELTA_X,
                            moved.delta.0,
                        );
                        event.set_integer_value_field(
                            EventField::MOUSE_EVENT_DELTA_Y,
                            moved.delta.1,
                        );
                        event.post(CGEventTapLocation::HID);
                    }
                    PointerEvent::Button {
                        time: _,
                        button,
                        state,
                    } => {
                        // button number for OtherMouse events (3 = back, 4 = forward, etc.)
                        let cg_button_number: Option<i64> = match button {
                            BTN_BACK => Some(3),
                            BTN_FORWARD => Some(4),
                            _ => None,
                        };
                        let (event_type, mouse_button) = match (button, state) {
                            (BTN_LEFT, 1) => (CGEventType::LeftMouseDown, CGMouseButton::Left),
                            (BTN_LEFT, 0) => (CGEventType::LeftMouseUp, CGMouseButton::Left),
                            (BTN_RIGHT, 1) => (CGEventType::RightMouseDown, CGMouseButton::Right),
                            (BTN_RIGHT, 0) => (CGEventType::RightMouseUp, CGMouseButton::Right),
                            (BTN_MIDDLE, 1) => (CGEventType::OtherMouseDown, CGMouseButton::Center),
                            (BTN_MIDDLE, 0) => (CGEventType::OtherMouseUp, CGMouseButton::Center),
                            (BTN_BACK, 1) | (BTN_FORWARD, 1) => {
                                (CGEventType::OtherMouseDown, CGMouseButton::Center)
                            }
                            (BTN_BACK, 0) | (BTN_FORWARD, 0) => {
                                (CGEventType::OtherMouseUp, CGMouseButton::Center)
                            }
                            _ => {
                                log::warn!("invalid button event: {button},{state}");
                                return Ok(());
                            }
                        };
                        // store button state using the evdev button code so
                        // back, forward, and middle are tracked independently
                        if state == 1 {
                            self.pressed_buttons.insert(button);
                        } else {
                            self.pressed_buttons.remove(&button);
                        }

                        // update double-click tracking using the evdev button
                        // code so that back/forward don't alias with middle
                        if state == 1 {
                            if self.previous_button == Some(button)
                                && self
                                    .previous_button_click
                                    .is_some_and(|i| i.elapsed() < DOUBLE_CLICK_INTERVAL)
                            {
                                self.button_click_state += 1;
                            } else {
                                self.button_click_state = 1;
                            }
                            self.previous_button = Some(button);
                            self.previous_button_click = Some(Instant::now());
                        }

                        log::debug!("click_state: {}", self.button_click_state);
                        let screen = MacScreen(&self.event_source);
                        let Some(location) = self.cursor.position(Instant::now(), &screen) else {
                            log::warn!("could not get mouse location!");
                            return Ok(());
                        };
                        let event = match CGEvent::new_mouse_event(
                            self.event_source.clone(),
                            event_type,
                            CGPoint::new(location.x, location.y),
                            mouse_button,
                        ) {
                            Ok(e) => e,
                            Err(()) => {
                                log::warn!("mouse event creation failed!");
                                return Ok(());
                            }
                        };
                        event.set_integer_value_field(
                            EventField::MOUSE_EVENT_CLICK_STATE,
                            self.button_click_state,
                        );
                        // Set the button number for extra buttons (back=3, forward=4)
                        if let Some(btn_num) = cg_button_number {
                            event.set_integer_value_field(
                                EventField::MOUSE_EVENT_BUTTON_NUMBER,
                                btn_num,
                            );
                        }
                        event.post(CGEventTapLocation::HID);
                    }
                    PointerEvent::Axis {
                        time: _,
                        axis,
                        value,
                    } => {
                        let value = if natural_scroll_enabled(&self.natural_scroll_key) {
                            -value as i32
                        } else {
                            value as i32
                        };
                        let (count, wheel1, wheel2, wheel3) = match axis {
                            0 => (1, value, 0, 0), // 0 = vertical => 1 scroll wheel device (y axis)
                            1 => (2, 0, value, 0), // 1 = horizontal => 2 scroll wheel devices (y, x) -> (0, x)
                            _ => {
                                log::warn!("invalid scroll event: {axis}, {value}");
                                return Ok(());
                            }
                        };
                        let event = match CGEvent::new_scroll_event(
                            self.event_source.clone(),
                            ScrollEventUnit::PIXEL,
                            count,
                            wheel1,
                            wheel2,
                            wheel3,
                        ) {
                            Ok(e) => e,
                            Err(()) => {
                                log::warn!("scroll event creation failed!");
                                return Ok(());
                            }
                        };
                        event.post(CGEventTapLocation::HID);
                    }
                    PointerEvent::Scroll(scroll) => {
                        let event = scroll_event(
                            self.event_source.clone(),
                            scroll,
                            natural_scroll_enabled(&self.natural_scroll_key),
                            &mut self.scroll_rest,
                        );
                        match event {
                            Some(event) => event.post(CGEventTapLocation::HID),
                            None => log::warn!("scroll event creation failed!"),
                        }
                    }
                    PointerEvent::AxisDiscrete120 { axis, value } => {
                        let value = if natural_scroll_enabled(&self.natural_scroll_key) {
                            value
                        } else {
                            -value
                        };
                        let lines = self.scroll_accumulator.accumulate(axis, value);
                        let (count, wheel1, wheel2, wheel3) = match axis {
                            0 => (1, lines, 0, 0), // 0 = vertical => 1 scroll wheel device (y axis)
                            1 => (2, 0, lines, 0), // 1 = horizontal => 2 scroll wheel devices (y, x) -> (0, x)
                            _ => {
                                log::warn!("invalid scroll event: {axis}, {value}");
                                return Ok(());
                            }
                        };
                        // no whole line yet => don't post an empty event
                        if lines != 0 {
                            let event = match CGEvent::new_scroll_event(
                                self.event_source.clone(),
                                ScrollEventUnit::LINE,
                                count,
                                wheel1,
                                wheel2,
                                wheel3,
                            ) {
                                Ok(e) => e,
                                Err(()) => {
                                    log::warn!("scroll event creation failed!");
                                    return Ok(());
                                }
                            };
                            event.post(CGEventTapLocation::HID);
                        }
                    }
                }

                // reset button click state in case it's not a button event
                if !matches!(pointer_event, PointerEvent::Button { .. }) {
                    self.button_click_state = 0;
                }
            }
            Event::Keyboard(keyboard_event) => match keyboard_event {
                KeyboardEvent::Key {
                    time: _,
                    key,
                    state,
                } => {
                    // Fallback table for Linux evdev keys that have no macOS CGKeyCode in
                    // the keycode crate's Chromium-derived table. F13/F14/F15 are the
                    // conventional macOS stand-ins for Print Screen / Scroll Lock / Pause,
                    // which do not exist on Apple keyboards.
                    let code: CGKeyCode = match scancode::Linux::try_from(key) {
                        Ok(scancode::Linux::KeySysRq) => 0x69,      // F13
                        Ok(scancode::Linux::KeyScrollLock) => 0x6B, // F14
                        Ok(scancode::Linux::KeyPause) => 0x71,      // F15
                        _ => match KeyMap::from_key_mapping(KeyMapping::Evdev(key as u16)) {
                            Ok(k) => k.mac as CGKeyCode,
                            Err(_) => {
                                log::warn!("unable to map key event");
                                return Ok(());
                            }
                        },
                    };
                    let is_modifier =
                        update_modifiers(&self.modifier_state, &mut self.modifier_keys, key, state);
                    if is_modifier {
                        // Modifier keys are posted as FlagsChanged events carrying
                        // their real keycode (see modifier_key_event). They must NOT
                        // enter the key-repeat machinery: there is only one repeat
                        // slot, so pressing a second modifier would cancel the first
                        // modifier's repeat task and post a keyUp while it is still
                        // physically held, tearing chords apart (issue #450, #357).
                        modifier_key_event(
                            self.event_source.clone(),
                            code,
                            self.modifier_state.get(),
                            self.modifier_keys,
                        );
                    } else {
                        match state {
                            // pressed
                            1 => self.key_repeat.press(code),
                            _ => self.key_repeat.release(),
                        }
                    }
                }
                KeyboardEvent::Modifiers {
                    depressed,
                    latched,
                    locked,
                    group,
                } => {
                    // Only update internal modifier state here. The per-key handler
                    // above already posts a FlagsChanged event (with the real
                    // keycode) for each modifier Key event the client sends
                    // alongside this state update. Posting one here as well would
                    // duplicate it — and with the old bare CGEvent it injected a
                    // phantom keycode-0 ("A") key on every modifier change (#450).
                    set_modifiers(&self.modifier_state, depressed, latched, locked, group);
                }
            },
        }
        // FIXME
        Ok(())
    }

    async fn create(&mut self, _handle: EmulationHandle) {}

    async fn destroy(&mut self, _handle: EmulationHandle) {}

    async fn terminate(&mut self) {
        self.key_repeat.release();
    }

    fn supports_gestures(&self) -> bool {
        true
    }

    fn resync(&mut self) {
        self.cursor.resync();
    }
}

/// `held` are the device-dependent bits of the modifier keys which are down.
/// Returns whether `key` is one of them.
fn update_modifiers(modifiers: &Cell<XMods>, held: &mut u64, key: u32, state: u8) -> bool {
    if let Ok(key) = scancode::Linux::try_from(key) {
        // Caps Lock is a LOCKING modifier: a press toggles a persistent state
        // rather than being active only while physically held. Toggle on
        // key-down and ignore key-up, so the AlphaShift flag stays set on every
        // following keystroke until Caps Lock is pressed again. (A synthetic
        // CGEvent can't flip the hardware Caps Lock LED, but carrying the flag
        // produces the correct upper-case output — and, like real Caps Lock,
        // leaves the number-row symbols unshifted.)
        if matches!(key, scancode::Linux::KeyCapsLock) {
            if state == 1 {
                let mut mods = modifiers.get();
                mods.toggle(XMods::LockMask);
                modifiers.set(mods);
            }
            return true;
        }
        let (mask, keys, bit) = match key {
            scancode::Linux::KeyLeftShift => (XMods::ShiftMask, SHIFT_KEYS, NX_DEVICE_L_SHIFT),
            scancode::Linux::KeyRightShift => (XMods::ShiftMask, SHIFT_KEYS, NX_DEVICE_R_SHIFT),
            scancode::Linux::KeyLeftCtrl => (XMods::ControlMask, CTRL_KEYS, NX_DEVICE_L_CTRL),
            scancode::Linux::KeyRightCtrl => (XMods::ControlMask, CTRL_KEYS, NX_DEVICE_R_CTRL),
            scancode::Linux::KeyLeftAlt => (XMods::Mod1Mask, ALT_KEYS, NX_DEVICE_L_ALT),
            scancode::Linux::KeyRightAlt => (XMods::Mod1Mask, ALT_KEYS, NX_DEVICE_R_ALT),
            scancode::Linux::KeyLeftMeta => (XMods::Mod4Mask, CMD_KEYS, NX_DEVICE_L_CMD),
            scancode::Linux::KeyRightMeta => (XMods::Mod4Mask, CMD_KEYS, NX_DEVICE_R_CMD),
            _ => return false,
        };
        match state {
            1 => *held |= bit,
            _ => *held &= !bit,
        }
        let mut mods = modifiers.get();
        // the other key of the same kind may still be held
        mods.set(mask, *held & keys != 0);
        modifiers.set(mods);
        true
    } else {
        false
    }
}

fn set_modifiers(
    active_modifiers: &Cell<XMods>,
    depressed: u32,
    latched: u32,
    locked: u32,
    group: u32,
) {
    let depressed = XMods::from_bits(depressed).unwrap_or_default();
    let _latched = XMods::from_bits(latched).unwrap_or_default();
    let locked = XMods::from_bits_truncate(locked);
    let _group = XMods::from_bits(group).unwrap_or_default();

    active_modifiers.replace(depressed | (locked & XMods::LockMask));
}

fn to_cgevent_flags(depressed: XMods) -> CGEventFlags {
    let mut flags = CGEventFlags::empty();
    if depressed.contains(XMods::ShiftMask) {
        flags |= CGEventFlags::CGEventFlagShift;
    }
    if depressed.contains(XMods::LockMask) {
        flags |= CGEventFlags::CGEventFlagAlphaShift;
    }
    if depressed.contains(XMods::ControlMask) {
        flags |= CGEventFlags::CGEventFlagControl;
    }
    // Mod1 is Alt. Mod5 is ISO_Level3_Shift (AltGr), which is how the Alt key is
    // reported on many xkb keymaps (including COSMIC's default) in the wholesale
    // Modifiers state events. Map both to Option so Alt/Option chords are not
    // silently dropped (issue #450).
    if depressed.contains(XMods::Mod1Mask) || depressed.contains(XMods::Mod5Mask) {
        flags |= CGEventFlags::CGEventFlagAlternate;
    }
    if depressed.contains(XMods::Mod4Mask) {
        flags |= CGEventFlags::CGEventFlagCommand;
    }
    flags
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

    /// the fields of an event which is created, but not posted
    fn scroll_fields(scroll: Scroll, natural: bool, rest: &mut (f32, f32)) -> [f64; 8] {
        let source = CGEventSource::new(CGEventSourceStateID::Private).expect("event source");
        let event = scroll_event(source, scroll, natural, rest).expect("scroll event");
        [88, 96, 97, 93, 94, 99, 123, 137].map(|field| event.get_double_value_field(field))
    }

    #[test]
    fn scroll_events_have_fractions_and_phases() {
        let rest = &mut (0., 0.);
        for (phase, cg_phase, cg_momentum) in [
            (ScrollPhase::None, 0., 0.),
            (ScrollPhase::MayBegin, 128., 0.),
            (ScrollPhase::Began, 1., 0.),
            (ScrollPhase::Changed, 2., 0.),
            (ScrollPhase::Ended, 4., 0.),
            (ScrollPhase::Cancelled, 8., 0.),
            (ScrollPhase::MomentumBegan, 0., 1.),
            (ScrollPhase::MomentumChanged, 0., 2.),
            (ScrollPhase::MomentumEnded, 0., 3.),
        ] {
            let scroll = Scroll {
                phase,
                dx: 3.,
                dy: -7.,
                lines_x: 0.25,
                lines_y: -1. / 65536.,
            };
            for (natural, sign, inverted) in [(false, 1., 0.), (true, -1., 1.)] {
                assert_eq!(
                    scroll_fields(scroll, natural, rest),
                    [
                        1.,
                        -7. * sign,
                        3. * sign,
                        -sign / 65536.,
                        0.25 * sign,
                        cg_phase,
                        cg_momentum,
                        inverted
                    ]
                );
            }
        }
    }

    #[test]
    fn huge_distances_keep_their_direction() {
        for (dy, natural, points) in [
            (f32::MIN, true, i32::MAX),
            (f32::MIN, false, i32::MIN),
            (f32::MAX, true, -i32::MAX),
            (f32::MAX, false, i32::MAX),
        ] {
            let scroll = Scroll {
                dy,
                ..Default::default()
            };
            let fields = scroll_fields(scroll, natural, &mut (0., 0.));
            assert_eq!(fields[1], f64::from(points), "{dy} {natural}");
        }
    }

    /// Otherwise it would get events without phases and fractions.
    #[test]
    fn gestures_are_supported() {
        let emulation = MacOSEmulation::without_permissions().expect("event source");
        assert!(emulation.supports_gestures());
    }

    #[test]
    fn fractions_of_points_add_up_within_a_gesture() {
        let rest = &mut (0., 0.);
        let mut points = |phase, dy| {
            let scroll = Scroll {
                phase,
                dy,
                ..Default::default()
            };
            scroll_fields(scroll, false, rest)[1]
        };
        assert_eq!(points(ScrollPhase::Began, 0.75), 0.);
        assert_eq!(points(ScrollPhase::Changed, 0.75), 1.);
        assert_eq!(points(ScrollPhase::Changed, 0.5), 1.);
        assert_eq!(points(ScrollPhase::Changed, -0.75), 0.);
        assert_eq!(points(ScrollPhase::Began, -0.25), 0.);
        assert_eq!(points(ScrollPhase::Changed, -0.75), -1.);
    }

    #[test]
    fn function_keys_are_recognized() {
        // F1, F12, F13 (Print Screen fallback), F15 (Pause fallback), F20
        for key in [0x7A, 0x6F, 0x69, 0x71, 0x5A] {
            assert!(is_function_key(key), "{key:#x}");
        }
        // 'a', Return, Escape and the arrow keys are not function keys
        for key in [0x00, 0x24, 0x35, 0x7B, 0x7E] {
            assert!(!is_function_key(key), "{key:#x}");
        }
        assert!(is_arrow_key(0x7B) && !is_arrow_key(0x69));
    }

    #[test]
    fn left_and_right_modifiers_are_distinct() {
        const LEFT: u32 = scancode::Linux::KeyLeftShift as u32;
        const RIGHT: u32 = scancode::Linux::KeyRightShift as u32;
        let modifiers = Cell::new(XMods::empty());
        let mut held = 0;
        // key, state, keys which are held afterwards
        for (key, state, keys) in [
            (LEFT, 1, NX_DEVICE_L_SHIFT),
            (RIGHT, 1, SHIFT_KEYS),
            (LEFT, 0, NX_DEVICE_R_SHIFT),
            (RIGHT, 0, 0),
        ] {
            assert!(update_modifiers(&modifiers, &mut held, key, state));
            assert_eq!(held, keys);
            assert_eq!(modifiers.get().contains(XMods::ShiftMask), keys != 0);
            let flags = modifier_flags_changed_flags(modifiers.get(), held);
            assert_eq!(flags.bits() & SHIFT_KEYS, keys);
        }
    }

    #[test]
    fn modifiers_without_a_key_are_the_left_ones() {
        let bits = |mods| modifier_flags_changed_flags(mods, 0).bits() & 0x20ff;
        assert_eq!(bits(XMods::ShiftMask), NX_DEVICE_L_SHIFT);
        assert_eq!(bits(XMods::Mod5Mask), NX_DEVICE_R_ALT);
    }
}
