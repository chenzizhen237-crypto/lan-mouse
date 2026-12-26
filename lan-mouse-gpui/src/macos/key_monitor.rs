//! Sees every key while a shortcut is recorded. The events of the window do not
//! tell the left from the right modifiers.

use std::ptr::{self, NonNull};

use block2::RcBlock;
use gpui_kit::{App, Entity, FocusHandle, Window};
use keycode::{KeyMap, KeyMapping};
use objc2::{rc::Retained, runtime::AnyObject};
use objc2_app_kit::{NSEvent, NSEventMask, NSEventType};

use crate::{
    controller::Controller,
    model::Dialog,
    release_bind::{Recorded, Recorder},
};

pub struct KeyMonitor(Retained<AnyObject>);

impl KeyMonitor {
    /// Records keys as long as `focus` is focused.
    pub fn new(
        focus: FocusHandle,
        controller: Entity<Controller>,
        window: &Window,
        cx: &App,
    ) -> Option<Self> {
        let cx = window.to_async(cx);
        let handler = RcBlock::new(move |event: NonNull<NSEvent>| {
            // SAFETY: valid during the call
            let key = key_event(unsafe { event.as_ref() });
            let taken = key.is_some_and(|key| {
                let record = |window: &mut Window, cx: &mut App| {
                    focus.is_focused(window)
                        && controller.update(cx, |this, cx| {
                            let Some(Dialog::ReleaseBind(recorder)) = &mut this.model.dialog else {
                                return false;
                            };
                            cx.notify();
                            key.record(recorder) == Recorded::Taken
                        })
                };
                cx.clone().update(record).unwrap_or(false)
            });
            if taken {
                ptr::null_mut()
            } else {
                event.as_ptr()
            }
        });
        let mask = NSEventMask::KeyDown | NSEventMask::KeyUp | NSEventMask::FlagsChanged;
        // SAFETY: the handler returns null or the event it was given
        unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &handler) }.map(Self)
    }
}

impl Drop for KeyMonitor {
    fn drop(&mut self) {
        // SAFETY: returned by `addLocalMonitor…`
        unsafe { NSEvent::removeMonitor(&self.0) };
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Key {
    /// evdev code
    code: u32,
    pressed: bool,
}

impl Key {
    fn record(self, recorder: &mut Recorder) -> Recorded {
        if self.pressed {
            recorder.press(self.code)
        } else {
            recorder.release(self.code)
        }
    }
}

fn key_event(event: &NSEvent) -> Option<Key> {
    let native = event.keyCode();
    let pressed = match event.r#type() {
        NSEventType::KeyDown => true,
        NSEventType::KeyUp => false,
        NSEventType::FlagsChanged => modifier_pressed(native, event.modifierFlags().0)?,
        _ => return None,
    };
    let code = KeyMap::from_key_mapping(KeyMapping::Mac(native))
        .ok()?
        .evdev;
    Some(Key {
        code: code.into(),
        pressed,
    })
}

/// Whether the modifier that changed is held. `flags` has one bit per key
/// besides the documented ones, which are shared by both sides (`IOLLEvent.h`).
fn modifier_pressed(native: u16, flags: usize) -> Option<bool> {
    let bit = match native {
        0x3b => 0x0001, // left control
        0x38 => 0x0002, // left shift
        0x3c => 0x0004, // right shift
        0x37 => 0x0008, // left command
        0x36 => 0x0010, // right command
        0x3a => 0x0020, // left option
        0x3d => 0x0040, // right option
        0x3e => 0x2000, // right control
        _ => return None,
    };
    Some(flags & bit != 0)
}

#[cfg(test)]
mod tests {
    use input_event::scancode::Linux;

    use super::*;

    #[test]
    fn both_sides_are_distinguished() {
        let modifiers = [
            (0x3b, Linux::KeyLeftCtrl),
            (0x38, Linux::KeyLeftShift),
            (0x3c, Linux::KeyRightShift),
            (0x37, Linux::KeyLeftMeta),
            (0x36, Linux::KeyRightMeta),
            (0x3a, Linux::KeyLeftAlt),
            (0x3d, Linux::KeyRightAlt),
            (0x3e, Linux::KeyRightCtrl),
        ];
        for (native, code) in modifiers {
            let map = KeyMap::from_key_mapping(KeyMapping::Mac(native)).unwrap();
            assert_eq!(u32::from(map.evdev), code as u32);
            assert_eq!(modifier_pressed(native, 0), Some(false));
            assert_eq!(modifier_pressed(native, usize::MAX), Some(true));
        }
        // left control is held while right control is released
        assert_eq!(modifier_pressed(0x3e, 0x40001), Some(false));
        assert_eq!(modifier_pressed(0x39, usize::MAX), None, "caps lock");
    }
}
