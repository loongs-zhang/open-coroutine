use super::wait::{timeout_deadline, wait_slice};
use windows_sys::Win32::Foundation::{HANDLE, WAIT_EVENT, WAIT_TIMEOUT};

impl_unpreemptive_syscall!(
    WaitForSingleObjectSyscall,
    WaitForSingleObjectSyscallFacade,
    NioWaitForSingleObjectSyscall,
    RawWaitForSingleObjectSyscall,
    WaitForSingleObject(hhandle: HANDLE, dwmilliseconds: u32) -> WAIT_EVENT
);

#[repr(C)]
#[derive(Debug, Default)]
struct NioWaitForSingleObjectSyscall<I: WaitForSingleObjectSyscall> {
    inner: I,
}

impl<I: WaitForSingleObjectSyscall> WaitForSingleObjectSyscall
    for NioWaitForSingleObjectSyscall<I>
{
    fn WaitForSingleObject(&self, hhandle: HANDLE, dwmilliseconds: u32) -> WAIT_EVENT {
        if crate::syscall::is_bypass() {
            return self.inner.WaitForSingleObject(hhandle, dwmilliseconds);
        }
        let deadline = timeout_deadline(dwmilliseconds);
        loop {
            let r = self.inner.WaitForSingleObject(hhandle, 0);
            if r != WAIT_TIMEOUT || !wait_slice(deadline) {
                return r;
            }
        }
    }
}
