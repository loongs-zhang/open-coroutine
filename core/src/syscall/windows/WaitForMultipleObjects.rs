use super::wait::{timeout_deadline, wait_slice};
use windows_sys::Win32::Foundation::{HANDLE, WAIT_EVENT, WAIT_TIMEOUT};
use windows_sys::core::BOOL;

impl_unpreemptive_syscall!(
    WaitForMultipleObjectsSyscall,
    WaitForMultipleObjectsSyscallFacade,
    NioWaitForMultipleObjectsSyscall,
    RawWaitForMultipleObjectsSyscall,
    WaitForMultipleObjects(
        ncount: u32,
        lphandles: *const HANDLE,
        bwaitall: BOOL,
        dwmilliseconds: u32
    ) -> WAIT_EVENT
);

#[repr(C)]
#[derive(Debug, Default)]
struct NioWaitForMultipleObjectsSyscall<I: WaitForMultipleObjectsSyscall> {
    inner: I,
}

impl<I: WaitForMultipleObjectsSyscall> WaitForMultipleObjectsSyscall
    for NioWaitForMultipleObjectsSyscall<I>
{
    fn WaitForMultipleObjects(
        &self,
        ncount: u32,
        lphandles: *const HANDLE,
        bwaitall: BOOL,
        dwmilliseconds: u32,
    ) -> WAIT_EVENT {
        if crate::syscall::is_bypass() {
            return self
                .inner
                .WaitForMultipleObjects(ncount, lphandles, bwaitall, dwmilliseconds);
        }
        let deadline = timeout_deadline(dwmilliseconds);
        loop {
            let r = self
                .inner
                .WaitForMultipleObjects(ncount, lphandles, bwaitall, 0);
            if r != WAIT_TIMEOUT || !wait_slice(deadline) {
                return r;
            }
        }
    }
}
