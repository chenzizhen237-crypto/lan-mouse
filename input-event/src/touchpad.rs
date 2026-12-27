use windows::{
    Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW},
    core::w,
};

/// Whether the content follows the fingers on a precision touchpad, which is the
/// default. The user can change it: Settings > Bluetooth & devices > Touchpad >
/// Scroll & zoom.
///
/// <https://learn.microsoft.com/en-us/windows-hardware/design/component-guidelines/touchpad-tuning-guidelines#scroll-direction>
pub fn natural_touchpad_scrolling() -> bool {
    let mut reversed = 0u32;
    let mut size = size_of::<u32>() as u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\PrecisionTouchPad"),
            w!("ScrollDirection"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut reversed).cast()),
            Some(&mut size),
        )
    };
    // it does not exist if it was never changed
    result.is_err() || reversed == 0
}

#[cfg(test)]
mod tests {
    /// only reads a setting, the result depends on the user
    #[test]
    fn setting_can_be_read() {
        super::natural_touchpad_scrolling();
    }
}
