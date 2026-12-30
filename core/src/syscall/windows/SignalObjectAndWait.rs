use super::wait::{timeout_deadline, wait_slice};
use windows_sys::Win32::Foundation::{HANDLE, WAIT_EVENT, WAIT_TIMEOUT};
use windows_sys::core::BOOL;

impl_unpreemptive_syscall!(
    SignalObjectAndWaitSyscall,
    SignalObjectAndWaitSyscallFacade,
    NioSignalObjectAndWaitSyscall,
    RawSignalObjectAndWaitSyscall,
    SignalObjectAndWait(
        hobjecttosignal: HANDLE,
        hobjecttowaiton: HANDLE,
        dwmilliseconds: u32,
        balertable: BOOL
    ) -> WAIT_EVENT
);

#[repr(C)]
#[derive(Debug, Default)]
struct NioSignalObjectAndWaitSyscall<I: SignalObjectAndWaitSyscall> {
    inner: I,
}

impl<I: SignalObjectAndWaitSyscall> SignalObjectAndWaitSyscall
    for NioSignalObjectAndWaitSyscall<I>
{
    fn SignalObjectAndWait(
        &self,
        hobjecttosignal: HANDLE,
        hobjecttowaiton: HANDLE,
        dwmilliseconds: u32,
        balertable: BOOL,
    ) -> WAIT_EVENT {
        if crate::syscall::is_bypass() {
            return self.inner.SignalObjectAndWait(
                hobjecttosignal,
                hobjecttowaiton,
                dwmilliseconds,
                balertable,
            );
        }
        // Signal once and probe the wait atomically, then poll the second
        // object only: re-issuing SignalObjectAndWait would signal again.
        let r = self.inner.SignalObjectAndWait(
            hobjecttosignal,
            hobjecttowaiton,
            0,
            balertable,
        );
        if r != WAIT_TIMEOUT {
            return r;
        }
        let deadline = timeout_deadline(dwmilliseconds);
        loop {
            let r = unsafe {
                (*crate::common::constants::windows::WaitForSingleObjectEx)(
                    hobjecttowaiton,
                    0,
                    balertable,
                )
            };
            if r != WAIT_TIMEOUT || !wait_slice(deadline) {
                return r;
            }
        }
    }
}
