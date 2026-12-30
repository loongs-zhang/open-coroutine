use crate::common::constants::SLICE;
use crate::io::EventLoops;
use windows_sys::Win32::System::Threading::SRWLOCK;

impl_unpreemptive_syscall!(
    AcquireSRWLockExclusiveSyscall,
    AcquireSRWLockExclusiveSyscallFacade,
    NioAcquireSRWLockExclusiveSyscall,
    RawAcquireSRWLockExclusiveSyscall,
    AcquireSRWLockExclusive(srwlock: *mut SRWLOCK) -> ()
);

#[repr(C)]
#[derive(Debug, Default)]
struct NioAcquireSRWLockExclusiveSyscall<I: AcquireSRWLockExclusiveSyscall> {
    inner: I,
}

impl<I: AcquireSRWLockExclusiveSyscall> AcquireSRWLockExclusiveSyscall
    for NioAcquireSRWLockExclusiveSyscall<I>
{
    fn AcquireSRWLockExclusive(&self, srwlock: *mut SRWLOCK) {
        if crate::syscall::is_bypass() {
            return self.inner.AcquireSRWLockExclusive(srwlock);
        }
        loop {
            // `TryAcquireSRWLockExclusive` is not detoured, but still goes
            // through the registered real entry so a future hook cannot make
            // this loop re-enter dispatch.
            if unsafe { (*crate::common::constants::windows::TryAcquireSRWLockExclusive)(srwlock) }
                != 0
            {
                return;
            }
            if EventLoops::wait_event(Some(SLICE)).is_err() {
                // Preserve blocking semantics when the coroutine wait is
                // unavailable.
                return self.inner.AcquireSRWLockExclusive(srwlock);
            }
        }
    }
}
