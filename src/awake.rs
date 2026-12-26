//! Temporary Windows idle sleep and display requests for overnight work.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Power::{
    POWER_REQUEST_TYPE, PowerClearRequest, PowerCreateRequest, PowerRequestDisplayRequired,
    PowerRequestSystemRequired, PowerSetRequest,
};
use windows::Win32::System::Threading::{
    POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
};
use windows::core::{PWSTR, Result};

const REQUESTS: [POWER_REQUEST_TYPE; 2] = [PowerRequestSystemRequired, PowerRequestDisplayRequired];

#[must_use = "dropping the guard releases the power requests"]
pub struct Awake {
    handle: OwnedHandle,
    active: usize,
}

impl Awake {
    pub fn acquire() -> Result<Self> {
        let mut reason: Vec<u16> = "Kelvin overnight work keeps the system and display awake.\0"
            .encode_utf16()
            .collect();
        let context = REASON_CONTEXT {
            Version: 0, // POWER_REQUEST_CONTEXT_VERSION
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: PWSTR(reason.as_mut_ptr()),
            },
        };
        // Windows copies the reason during creation and returns a new CloseHandle-owned handle.
        let raw = unsafe { PowerCreateRequest(&context)? };
        let mut guard = Self {
            handle: unsafe { OwnedHandle::from_raw_handle(raw.0) },
            active: 0,
        };
        for request in REQUESTS {
            // On a partial failure Drop clears only the preceding successful requests.
            unsafe { PowerSetRequest(raw, request)? };
            guard.active += 1;
        }
        Ok(guard)
    }

    fn clear(&mut self) -> Result<()> {
        let handle = HANDLE(self.handle.as_raw_handle());
        let mut result = Ok(());
        while self.active > 0 {
            self.active -= 1;
            // Attempt both clears even if one fails, then OwnedHandle closes the request.
            result = result.and(unsafe { PowerClearRequest(handle, REQUESTS[self.active]) });
        }
        result
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        let _ = self.clear();
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn acquire_and_release_both_requests() -> Result<()> {
        let mut guard = Awake::acquire()?;
        assert_eq!(guard.active, 2);
        guard.clear()?;
        assert_eq!(guard.active, 0);
        drop(guard);
        // Reacquisition uses a fresh handle and exercises automatic release as well.
        drop(Awake::acquire()?);
        Ok(())
    }
}
