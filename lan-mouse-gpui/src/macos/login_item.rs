//! Starts the application when the user logs in, through `SMAppService`.

use std::ptr;

use objc2::{
    msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject},
};
use objc2_foundation::NSError;

use crate::controller::LoginItem;

#[link(name = "ServiceManagement", kind = "framework")]
extern "C" {}

/// `None` before macOS 13 and without a bundle.
fn service() -> Option<Retained<AnyObject>> {
    if !super::is_bundled() {
        return None;
    }
    let class = AnyClass::get(c"SMAppService")?;
    // SAFETY: a class property without arguments
    unsafe { msg_send![class, mainAppService] }
}

pub fn state() -> Option<LoginItem> {
    let service = service()?;
    // SAFETY: an integer property
    let status: isize = unsafe { msg_send![&*service, status] };
    Some(match status {
        1 => LoginItem::On,
        2 => LoginItem::NeedsApproval,
        // not registered, or not found because it never was
        _ => LoginItem::Off,
    })
}

pub fn set(on: bool) -> Result<(), String> {
    let service = service().ok_or("not available")?;
    let mut error: *mut NSError = ptr::null_mut();
    // SAFETY: both take a pointer to an error, which is autoreleased
    let done: bool = unsafe {
        if on {
            msg_send![&*service, registerAndReturnError: &mut error]
        } else {
            msg_send![&*service, unregisterAndReturnError: &mut error]
        }
    };
    if done {
        return Ok(());
    }
    // SAFETY: null or a valid error
    Err(match unsafe { error.as_ref() } {
        Some(error) => error.localizedDescription().to_string(),
        None => "unknown error".into(),
    })
}
