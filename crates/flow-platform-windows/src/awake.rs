//! Holds off what Windows does when nobody touches the computer: sleeping and switching the
//! screens off. Video players do the same.
//!
//! It holds off the screen saver too, and with it the lock that can follow. Microsoft's
//! documentation does not promise that, but Windows 11 does it.

use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::{
            Power::{
                PowerCreateRequest, PowerRequestDisplayRequired, PowerRequestSystemRequired,
                PowerSetRequest,
            },
            SystemServices::POWER_REQUEST_CONTEXT_VERSION,
            Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0},
        },
    },
    core::{PWSTR, Result},
};

/// Works until it is dropped or the program ends.
pub struct Awake(HANDLE);

impl Awake {
    pub fn start() -> Result<Self> {
        // `powercfg /requests` shows it.
        let mut why: Vec<u16> = "A Remote Flow client is connected\0"
            .encode_utf16()
            .collect();
        let context = REASON_CONTEXT {
            Version: POWER_REQUEST_CONTEXT_VERSION,
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: PWSTR(why.as_mut_ptr()),
            },
        };
        // SAFETY: the text ends with a zero and outlives the call, which only reads it.
        let awake = Self(unsafe { PowerCreateRequest(&context) }?);
        for what in [PowerRequestSystemRequired, PowerRequestDisplayRequired] {
            // SAFETY: the handle is ours and open.
            unsafe { PowerSetRequest(awake.0, what) }?;
        }
        Ok(awake)
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        // SAFETY: the handle is ours and not used after this. Windows ends the request.
        let _ = unsafe { CloseHandle(self.0) };
    }
}
