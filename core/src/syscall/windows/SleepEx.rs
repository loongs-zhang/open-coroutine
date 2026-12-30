use super::wait::{timeout_deadline, wait_slice};
use windows_sys::core::BOOL;

impl_unpreemptive_syscall!(
    SleepExSyscall,
    SleepExSyscallFacade,
    NioSleepExSyscall,
    RawSleepExSyscall,
    SleepEx(dwmilliseconds: u32, balertable: BOOL) -> u32
);

#[repr(C)]
#[derive(Debug, Default)]
struct NioSleepExSyscall<I: SleepExSyscall> {
    inner: I,
}

impl<I: SleepExSyscall> SleepExSyscall for NioSleepExSyscall<I> {
    fn SleepEx(&self, dwmilliseconds: u32, balertable: BOOL) -> u32 {
        if crate::syscall::is_bypass() || dwmilliseconds == 0 {
            return self.inner.SleepEx(dwmilliseconds, balertable);
        }
        let deadline = timeout_deadline(dwmilliseconds);
        loop {
            // A zero-time alertable probe still runs any pending APC on this
            // thread without blocking the event loop.
            if balertable != 0 {
                let r = self.inner.SleepEx(0, balertable);
                if r != 0 {
                    return r;
                }
            }
            if !wait_slice(deadline) {
                return 0;
            }
        }
    }
}
