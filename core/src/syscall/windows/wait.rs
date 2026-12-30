//! Shared cooperative polling helpers for Windows wait-family syscalls.

use crate::common::constants::SLICE;
use crate::common::{get_timeout_time, now};
use crate::io::EventLoops;
use std::time::Duration;

/// Converts a Win32 millisecond timeout into an absolute deadline. `INFINITE`
/// maps to `None` (no deadline).
pub(crate) fn timeout_deadline(milliseconds: u32) -> Option<u64> {
    if milliseconds == windows_sys::Win32::System::Threading::INFINITE {
        None
    } else {
        Some(get_timeout_time(Duration::from_millis(u64::from(
            milliseconds,
        ))))
    }
}

/// Yields the current coroutine for one scheduling slice, capped by the time
/// left before `deadline`. Returns `false` once the deadline has passed or
/// the wait itself failed.
pub(crate) fn wait_slice(deadline: Option<u64>) -> bool {
    let wait = match deadline {
        Some(deadline) => {
            let left = deadline.saturating_sub(now());
            if left == 0 {
                return false;
            }
            Duration::from_nanos(left).min(SLICE)
        }
        None => SLICE,
    };
    EventLoops::wait_event(Some(wait)).is_ok()
}
