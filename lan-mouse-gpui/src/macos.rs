//! What only exists on macOS.

pub mod key_monitor;
pub mod login_item;
pub mod status_item;

use objc2::{msg_send, rc::Retained};
use objc2_foundation::{NSAppleEventDescriptor, NSAppleEventManager, NSBundle};

/// Whether the program was started because the user logged in. Only known while
/// the launch is handled.
pub fn launched_at_login() -> bool {
    const PROPERTY_DATA: u32 = u32::from_be_bytes(*b"prdt");
    const LAUNCHED_AS_LOGIN_ITEM: u32 = u32::from_be_bytes(*b"lgit");
    NSAppleEventManager::sharedAppleEventManager()
        .currentAppleEvent()
        .and_then(|event| -> Option<Retained<NSAppleEventDescriptor>> {
            // SAFETY: the binding would need all of Core Services
            unsafe { msg_send![&*event, paramDescriptorForKeyword: PROPERTY_DATA] }
        })
        .is_some_and(|data| data.enumCodeValue() == LAUNCHED_AS_LOGIN_ITEM)
}

/// Permissions and login items belong to an application bundle.
pub fn is_bundled() -> bool {
    NSBundle::mainBundle().bundleIdentifier().is_some()
}
