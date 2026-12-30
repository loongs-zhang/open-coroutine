use crate::signal::{Signal, unblock_signal};

pub(super) extern "C" fn on_preempt(
    _signum: libc::c_int,
    _siginfo: *mut libc::siginfo_t,
    _context: *mut std::ffi::c_void,
) {
    // Panic bookkeeping is thread-global, while coroutines share a thread.
    // Suspending a coroutine from inside its panic hook or unwind switches
    // back to the scheduler, which then runs other coroutines while this
    // thread is still marked panicking — a second panic there aborts the
    // process ("panicked while processing panic").
    if std::thread::panicking() {
        return;
    }
    //只抢占处于Running状态的协程。
    // The monitor only signals a coroutine that is `Running` and has been so
    // for longer than the span's threshold; this check closes the remaining
    // race: the monitor may have sent the signal just before the coroutine
    // entered a syscall. The handle is type-agnostic, so it works for every
    // coroutine type.
    #[cfg(all(target_vendor = "apple", target_arch = "x86_64"))]
    let (uc_raw_rip, uc_raw_sp) = unsafe {
        let ctx = &*(_context as *const libc::ucontext_t);
        (
            (*ctx.uc_mcontext).__ss.__rip,
            (*ctx.uc_mcontext).__ss.__rsp,
        )
    };
    #[cfg(not(all(target_vendor = "apple", target_arch = "x86_64")))]
    let (uc_raw_rip, uc_raw_sp) = (0u64, 0u64);
    crate::common::preempt_trace::record(
        crate::common::preempt_trace::E_ON_PREEMPT,
        crate::coroutine::erasure::current_co().id,
        crate::common::preempt_trace::vmaddr(uc_raw_rip),
        uc_raw_sp,
    );
    if !crate::monitor::should_preempt_now() {
        return;
    }
    //删除对SIGURG信号的屏蔽，使信号处理函数即使在处理中，也可以再次进入信号处理函数
    unblock_signal(Signal::Preempt).expect("Failed to remove SIGURG signal mask!");
    #[cfg(all(target_vendor = "apple", target_arch = "x86_64"))]
    let co_id = crate::coroutine::erasure::current_co().id;
    #[cfg(all(target_vendor = "apple", target_arch = "x86_64"))]
    crate::common::preempt_trace::UC_PENDING.with(|v| {
        v.borrow_mut()
            .push((co_id, _context as usize, uc_raw_rip, uc_raw_sp));
    });
    crate::coroutine::erasure::suspend_current_for_preempt();
    #[cfg(all(target_vendor = "apple", target_arch = "x86_64"))]
    crate::common::preempt_trace::UC_PENDING.with(|v| {
        let mut v = v.borrow_mut();
        if let Some(pos) = v
            .iter()
            .rposition(|(id, _, _, _)| *id == crate::coroutine::erasure::current_co().id)
        {
            let (_, ctx, er, es) = v.remove(pos);
            unsafe {
                let uctx = &*(ctx as *const libc::ucontext_t);
                let mctx = &*uctx.uc_mcontext;
                let rsp = mctx.__ss.__rsp;
                let rip = mctx.__ss.__rip;
                crate::common::preempt_trace::record(
                    crate::common::preempt_trace::E_UC_CHECK,
                    u64::from(rsp == es && rip == er),
                    rsp,
                    rip,
                );
            }
        }
    });
}
