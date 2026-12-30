use super::wait::{timeout_deadline, wait_slice};
use windows_sys::Win32::Foundation::{HANDLE, WAIT_EVENT, WAIT_TIMEOUT};
use windows_sys::core::BOOL;

impl_unpreemptive_syscall!(
    WaitForMultipleObjectsExSyscall,
    WaitForMultipleObjectsExSyscallFacade,
    NioWaitForMultipleObjectsExSyscall,
    RawWaitForMultipleObjectsExSyscall,
    WaitForMultipleObjectsEx(
        ncount: u32,
        lphandles: *const HANDLE,
        bwaitall: BOOL,
        dwmilliseconds: u32,
        balertable: BOOL
    ) -> WAIT_EVENT
);

#[repr(C)]
#[derive(Debug, Default)]
struct NioWaitForMultipleObjectsExSyscall<I: WaitForMultipleObjectsExSyscall> {
    inner: I,
}

impl<I: WaitForMultipleObjectsExSyscall> WaitForMultipleObjectsExSyscall
    for NioWaitForMultipleObjectsExSyscall<I>
{
    fn WaitForMultipleObjectsEx(
        &self,
        ncount: u32,
        lphandles: *const HANDLE,
        bwaitall: BOOL,
        dwmilliseconds: u32,
        balertable: BOOL,
    ) -> WAIT_EVENT {
        if crate::syscall::is_bypass() {
            return self.inner.WaitForMultipleObjectsEx(
                ncount,
                lphandles,
                bwaitall,
                dwmilliseconds,
                balertable,
            );
        }
        let deadline = timeout_deadline(dwmilliseconds);
        loop {
            let r = self
                .inner
                .WaitForMultipleObjectsEx(ncount, lphandles, bwaitall, 0, balertable);
            if r != WAIT_TIMEOUT || !wait_slice(deadline) {
                return r;
            }
        }
    }
}
