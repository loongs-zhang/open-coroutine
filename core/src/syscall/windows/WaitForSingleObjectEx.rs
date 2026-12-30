use super::wait::{timeout_deadline, wait_slice};
use windows_sys::Win32::Foundation::{HANDLE, WAIT_EVENT, WAIT_TIMEOUT};
use windows_sys::core::BOOL;

impl_unpreemptive_syscall!(
    WaitForSingleObjectExSyscall,
    WaitForSingleObjectExSyscallFacade,
    NioWaitForSingleObjectExSyscall,
    RawWaitForSingleObjectExSyscall,
    WaitForSingleObjectEx(
        hhandle: HANDLE,
        dwmilliseconds: u32,
        balertable: BOOL
    ) -> WAIT_EVENT
);

#[repr(C)]
#[derive(Debug, Default)]
struct NioWaitForSingleObjectExSyscall<I: WaitForSingleObjectExSyscall> {
    inner: I,
}

impl<I: WaitForSingleObjectExSyscall> WaitForSingleObjectExSyscall
    for NioWaitForSingleObjectExSyscall<I>
{
    fn WaitForSingleObjectEx(
        &self,
        hhandle: HANDLE,
        dwmilliseconds: u32,
        balertable: BOOL,
    ) -> WAIT_EVENT {
        if crate::syscall::is_bypass() {
            return self
                .inner
                .WaitForSingleObjectEx(hhandle, dwmilliseconds, balertable);
        }
        let deadline = timeout_deadline(dwmilliseconds);
        loop {
            let r = self.inner.WaitForSingleObjectEx(hhandle, 0, balertable);
            if r != WAIT_TIMEOUT || !wait_slice(deadline) {
                return r;
            }
        }
    }
}
