use crate::common::constants::SLICE;
use crate::io::EventLoops;
use windows_sys::Win32::System::Threading::SRWLOCK;

impl_unpreemptive_syscall!(
    AcquireSRWLockSharedSyscall,
    AcquireSRWLockSharedSyscallFacade,
    NioAcquireSRWLockSharedSyscall,
    RawAcquireSRWLockSharedSyscall,
    AcquireSRWLockShared(srwlock: *mut SRWLOCK) -> ()
);

#[repr(C)]
#[derive(Debug, Default)]
struct NioAcquireSRWLockSharedSyscall<I: AcquireSRWLockSharedSyscall> {
    inner: I,
}

impl<I: AcquireSRWLockSharedSyscall> AcquireSRWLockSharedSyscall
    for NioAcquireSRWLockSharedSyscall<I>
{
    fn AcquireSRWLockShared(&self, srwlock: *mut SRWLOCK) {
        if crate::syscall::is_bypass() {
            eprintln!("[dbg] acqshared bypass enter");
            self.inner.AcquireSRWLockShared(srwlock);
            eprintln!("[dbg] acqshared bypass exit");
            return;
        }
        eprintln!("[dbg] acqshared dispatch enter");
        loop {
            if unsafe { (*crate::common::constants::windows::TryAcquireSRWLockShared)(srwlock) } != 0
            {
                return;
            }
            if EventLoops::wait_event(Some(SLICE)).is_err() {
                return self.inner.AcquireSRWLockShared(srwlock);
            }
        }
    }
}
