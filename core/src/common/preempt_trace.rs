//! Temporary lock-free event trace for debugging preemptive scheduling.
//! Records events into a fixed ring buffer with plain atomic stores (no
//! syscalls, safe-ish inside signal handlers) and dumps them at monitor
//! shutdown.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

const CAP: usize = 16384;
const SLOT: usize = 4;

static SEQ: AtomicUsize = AtomicUsize::new(0);
static DATA: [AtomicU64; CAP * SLOT] = [const { AtomicU64::new(0) }; CAP * SLOT];

pub(crate) const E_ON_PREEMPT: u64 = 1;
pub(crate) const E_SUSPEND_ERASED: u64 = 2;
pub(crate) const E_SUSP_WITH_ENTER: u64 = 3;
pub(crate) const E_SUSP_WITH_EXIT: u64 = 4;
pub(crate) const E_RAW_RESUME: u64 = 5;
pub(crate) const E_RESUME_DONE: u64 = 6;
#[allow(dead_code)]
pub(crate) const E_STATE: u64 = 7;
pub(crate) const E_TRAP: u64 = 8;
pub(crate) const E_SUSP_INIT: u64 = 9;
pub(crate) const E_SUSP_CLEAN: u64 = 10;
pub(crate) const E_NO_SUSPENDER: u64 = 11;
pub(crate) const E_UC_CHECK: u64 = 12;
pub(crate) const E_INNER_SCAN: u64 = 13;

// In-flight preempt records `(co_id, ucontext_t*, rip, rsp)` observed at
// handler entry. Entries outlive the suspend: a coroutine's handler frame
// only unwinds when *it* is resumed, so other coroutines' records can sit on
// top — lookups must match by `co_id`, not pop order.
#[cfg(all(target_vendor = "apple", target_arch = "x86_64"))]
thread_local! {
    #[allow(clippy::missing_const_for_thread_local)]
    pub(crate) static UC_PENDING: std::cell::RefCell<Vec<(u64, usize, u64, u64)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Convert a runtime code address to the preferred vmaddr (for offline
/// symbolization). Only meaningful for the main executable's images.
#[cfg(all(target_vendor = "apple", target_arch = "x86_64"))]
pub(crate) fn vmaddr(addr: u64) -> u64 {
    unsafe extern "C" {
        fn _dyld_get_image_header(index: u32) -> *const std::ffi::c_void;
    }
    // SAFETY: index 0 is always the main executable.
    let header = unsafe { _dyld_get_image_header(0) } as u64;
    addr.wrapping_sub(header).wrapping_add(0x1_0000_0000)
}

#[cfg(not(all(target_vendor = "apple", target_arch = "x86_64")))]
pub(crate) fn vmaddr(addr: u64) -> u64 {
    addr
}

#[inline]
pub(crate) fn record(tag: u64, a: u64, b: u64, c: u64) {
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let i = (seq % CAP) * SLOT;
    DATA[i + 1].store(a, Ordering::Relaxed);
    DATA[i + 2].store(b, Ordering::Relaxed);
    DATA[i + 3].store(c, Ordering::Relaxed);
    DATA[i].store(((seq as u64) << 8) | tag, Ordering::Release);
}

pub(crate) fn dump() {
    let total = SEQ.load(Ordering::Acquire);
    let start = total.saturating_sub(CAP);
    let mut out = String::new();
    for seq in start..total {
        let i = (seq % CAP) * SLOT;
        let head = DATA[i].load(Ordering::Acquire);
        if (head >> 8) as usize != seq {
            continue;
        }
        let tag = head & 0xff;
        let a = DATA[i + 1].load(Ordering::Relaxed);
        let b = DATA[i + 2].load(Ordering::Relaxed);
        let c = DATA[i + 3].load(Ordering::Relaxed);
        out.push_str(&format!("[trace #{seq}] tag={tag} a={a:#x} b={b:#x} c={c:#x}\n"));
    }
    let _ = std::fs::write("/tmp/oc_trace.txt", out);
    corosensei::ocdbg::dump();
}
