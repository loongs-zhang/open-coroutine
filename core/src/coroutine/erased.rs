//! Type-erased view of the coroutine running on this thread.
//!
//! `Coroutine<'c, Param, Yield, Return>` is generic, but hooked syscalls,
//! the preempt/cancel signal handlers, the monitor and the event loop all
//! need to probe "which coroutine is running right now" without knowing
//! its types. [`CurrentCo`] is the published handle for that probe: it is
//! stored in a `Cell` TLS for the duration of one `raw_resume` span and
//! carries the coroutine id plus a set of function pointers generated in
//! the coroutine's own monomorphization, so casting the erased `co`
//! pointer back to `Coroutine<Param, Yield, Return>` only ever happens
//! where the types are known.
//!
//! Two fixed-offset atomic mirrors inside `Coroutine` (declared right
//! after the non-generic `id`/`name` fields of the `#[repr(C)]` struct)
//! carry the parts of `CoroutineState` that have no `Yield`/`Return`
//! payload, so phase queries — including from signal handlers — are plain
//! atomic loads that never touch generic layout:
//!
//! - `erased[HEAD]`: phase discriminant | flag bits
//! - `erased[MID]`: `SyscallName` discriminant | `SyscallState` discriminant
//! - `erased[AUX]`: timestamp (`Suspend` resume time or `SyscallState::Suspend`)
//!
//! Writers are always the coroutine's own thread (`change_state`, defer
//! updates); readers may additionally be that thread's signal handler,
//! which runs serialized with normal execution. The AUX word is written
//! before MID/HEAD so a reader that observes a fresh HEAD also observes
//! the matching AUX (Release/Acquire pairing).

use crate::common::constants::{CoroutineState, SyscallName, SyscallState};
use crate::coroutine::StackInfo;
use crate::coroutine::local::CoroutineLocal;
use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};

/// Byte offset of `Coroutine::erased` inside the `#[repr(C)]` struct.
/// Every field before it (`id`, `name`) is non-generic, so the offset is
/// the same for all `Param`/`Yield`/`Return` instantiations.
pub(crate) const ERASED_OFFSET: usize =
    std::mem::offset_of!(crate::coroutine::Coroutine<'static, (), (), ()>, erased);

/// Indices into `Coroutine::erased`.
pub(crate) const ERASED_HEAD: usize = 0;
pub(crate) const ERASED_MID: usize = 1;
pub(crate) const ERASED_AUX: usize = 2;

/// Phase bits of [`ERASED_HEAD`].
const PHASE_READY: u64 = 0;
const PHASE_RUNNING: u64 = 1;
const PHASE_SUSPEND: u64 = 2;
const PHASE_SYSCALL: u64 = 3;
const PHASE_CANCELED: u64 = 4;
const PHASE_COMPLETE: u64 = 5;
const PHASE_ERROR: u64 = 6;

/// Flag bits of [`ERASED_HEAD`], starting at bit 8.
pub(crate) const FLAG_HAS_DEFER: u64 = 1 << 8;

const FLAG_MASK: u64 = 0xFF00;
const PHASE_MASK: u64 = 0xFF;

/// `SyscallName` has fewer than 256 variants on every target; the mirror
/// stores its discriminant in the low 32 bits of [`ERASED_MID`].
const MID_NAME_MASK: u64 = 0xFFFF_FFFF;
/// `SyscallState` discriminant occupies bits 32..40 of [`ERASED_MID`].
const MID_STATE_SHIFT: u64 = 32;
const STATE_NONE: u64 = 0xFF;
const STATE_EXECUTING: u64 = 0;
const STATE_SUSPEND: u64 = 1;
const STATE_TIMEOUT: u64 = 2;
const STATE_CALLBACK: u64 = 3;

const _: () = assert!(
    size_of::<SyscallName>() == 4,
    "SyscallName must stay 4 bytes for the erased mirror transmute"
);

/// The payload-free view of [`CoroutineState`].
///
/// `Suspend` keeps the resume timestamp and `Syscall` keeps the name and
/// full [`SyscallState`] (including its own suspend timestamp); the
/// `Yield`/`Return` payloads are dropped because they cannot cross the
/// erased boundary.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub(crate) enum CoPhase {
    /// The coroutine is ready to run.
    Ready,
    /// The coroutine is running.
    Running,
    /// Suspended; the `u64` is the resume timestamp.
    Suspend(u64),
    /// Inside a hooked syscall.
    Syscall(SyscallName, SyscallState),
    /// The coroutine was cancelled.
    Canceled,
    /// The coroutine completed.
    Complete,
    /// The coroutine failed.
    Error,
}

/// Encode a [`CoroutineState`] into the three-word mirror.
///
/// `flags` is preserved from the current HEAD word so phase transitions
/// never disturb the defer flag.
pub(crate) fn encode_state<Y, R>(
    state: &CoroutineState<Y, R>,
    head: &AtomicU64,
    mid: &AtomicU64,
    aux: &AtomicU64,
) {
    let (phase, mid_val, aux_val) = match state {
        CoroutineState::Ready => (PHASE_READY, u64::MAX, 0),
        CoroutineState::Running => (PHASE_RUNNING, u64::MAX, 0),
        CoroutineState::Suspend(_, timestamp) => (PHASE_SUSPEND, u64::MAX, *timestamp),
        CoroutineState::Syscall(_, name, syscall_state) => {
            let name_disc = u64::from(*name as u32);
            let (state_disc, ts) = match syscall_state {
                SyscallState::Executing => (STATE_EXECUTING, 0),
                SyscallState::Suspend(ts) => (STATE_SUSPEND, *ts),
                SyscallState::Timeout => (STATE_TIMEOUT, 0),
                SyscallState::Callback => (STATE_CALLBACK, 0),
            };
            (
                PHASE_SYSCALL,
                name_disc | (state_disc << MID_STATE_SHIFT),
                ts,
            )
        }
        CoroutineState::Canceled => (PHASE_CANCELED, u64::MAX, 0),
        CoroutineState::Complete(_) => (PHASE_COMPLETE, u64::MAX, 0),
        CoroutineState::Error(_) => (PHASE_ERROR, u64::MAX, 0),
    };
    aux.store(aux_val, Ordering::Relaxed);
    mid.store(mid_val, Ordering::Relaxed);
    // Preserve the flag bits while replacing the phase.
    let flags = head.load(Ordering::Relaxed) & FLAG_MASK;
    head.store(phase | flags, Ordering::Release);
}

/// Decode the mirror words into a [`CoPhase`].
///
/// Only [`ERASED_HEAD`] is authoritative for the phase; MID/AUX are read
/// after it so a fresh HEAD implies fresh payloads on the same thread.
fn decode_phase(head: u64, mid: u64, aux: u64) -> CoPhase {
    match head & PHASE_MASK {
        PHASE_READY => CoPhase::Ready,
        PHASE_RUNNING => CoPhase::Running,
        PHASE_SUSPEND => CoPhase::Suspend(aux),
        PHASE_SYSCALL => {
            let name = unsafe {
                // SAFETY: `name` was written by `encode_state` from a real
                // `SyscallName` discriminant; the mirror is only written by
                // the owning thread, so the value is always valid.
                std::mem::transmute::<u32, SyscallName>((mid & MID_NAME_MASK) as u32)
            };
            let state_disc = (mid >> MID_STATE_SHIFT) & 0xFF;
            let syscall_state = match state_disc {
                STATE_EXECUTING => SyscallState::Executing,
                STATE_SUSPEND => SyscallState::Suspend(aux),
                STATE_TIMEOUT => SyscallState::Timeout,
                STATE_CALLBACK => SyscallState::Callback,
                _ => SyscallState::Executing,
            };
            CoPhase::Syscall(name, syscall_state)
        }
        PHASE_CANCELED => CoPhase::Canceled,
        PHASE_COMPLETE => CoPhase::Complete,
        PHASE_ERROR => CoPhase::Error,
        _ => CoPhase::Ready,
    }
}

fn no_name(_co: *const c_void) -> &'static str {
    ""
}

fn no_bool(_co: *const c_void) -> bool {
    false
}

fn no_syscall(_co: *const c_void, _name: SyscallName, _state: SyscallState) -> bool {
    false
}

fn no_local(_co: *const c_void) -> *const CoroutineLocal<'static> {
    std::ptr::null()
}

fn no_stack_infos(_co: *const c_void) -> *mut VecDeque<StackInfo> {
    std::ptr::null_mut()
}

fn no_trap(_co: *const c_void, _sp: u64) -> corosensei::trap::TrapHandlerRegs {
    unreachable!("trap on a null coroutine handle")
}

fn no_suspend(_co: *const c_void) -> bool {
    false
}

fn no_suspend_until(_co: *const c_void, _timestamp: u64) -> bool {
    false
}

fn no_cancel(_co: *const c_void) {}

/// The type-erased handle of the coroutine running on this thread.
///
/// Published by [`crate::coroutine::Coroutine::resume_with`] for the
/// duration of `raw_resume`; `id == 0` means no coroutine is running.
/// `Copy` + drop-free so it can live in a `const`-initialized `Cell` TLS
/// that is safe to probe from signal handlers and hooked-syscall paths.
#[derive(Debug, Copy, Clone)]
pub(crate) struct CurrentCo {
    /// `Coroutine::id`; 0 = no coroutine published on this thread.
    pub(crate) id: u64,
    /// The `Coroutine<Param, Yield, Return>` object; only the vtable
    /// functions below may cast it back to a concrete type.
    pub(crate) co: *const c_void,
    /// `type_name` of `(Param, Yield, Return)`; used by the typed
    /// `Coroutine::current()` to reject mismatched casts. `type_name`
    /// needs no `'static` bound and its result is a compile-time
    /// constant per monomorphization.
    pub(crate) type_tag: &'static str,
    pub(crate) name: unsafe fn(*const c_void) -> &'static str,
    pub(crate) syscall: unsafe fn(*const c_void, SyscallName, SyscallState) -> bool,
    pub(crate) running: unsafe fn(*const c_void) -> bool,
    pub(crate) local: unsafe fn(*const c_void) -> *const CoroutineLocal<'static>,
    pub(crate) stack_infos: unsafe fn(*const c_void) -> *mut VecDeque<StackInfo>,
    pub(crate) trap: unsafe fn(*const c_void, u64) -> corosensei::trap::TrapHandlerRegs,
    pub(crate) suspend: unsafe fn(*const c_void) -> bool,
    pub(crate) suspend_until: unsafe fn(*const c_void, u64) -> bool,
    pub(crate) cancel: unsafe fn(*const c_void),
}

impl CurrentCo {
    const EMPTY: Self = Self {
        id: 0,
        co: std::ptr::null(),
        type_tag: "",
        name: no_name,
        syscall: no_syscall,
        running: no_bool,
        local: no_local,
        stack_infos: no_stack_infos,
        trap: no_trap,
        suspend: no_suspend,
        suspend_until: no_suspend_until,
        cancel: no_cancel,
    };

    /// The `(Param, Yield, Return)` type tag of the published coroutine.
    pub(crate) fn type_tag(&self) -> &'static str {
        self.type_tag
    }

    /// Reads the fixed-offset mirror words of the published coroutine.
    ///
    /// # Safety
    /// `self.co` must be a live `Coroutine`; only meaningful while the
    /// handle is published (inside the resume span).
    unsafe fn mirror(&self) -> (*const AtomicU64, *const AtomicU64, *const AtomicU64) {
        debug_assert!(!self.co.is_null());
        // `erased` sits right after the non-generic `id`/`name` fields of
        // the `#[repr(C)]` struct, so its byte offset is identical for all
        // `Param`/`Yield`/`Return` instantiations.
        let base = unsafe { self.co.cast::<u8>().add(ERASED_OFFSET) };
        (
            base.cast::<AtomicU64>(),
            unsafe { base.add(8).cast::<AtomicU64>() },
            unsafe { base.add(16).cast::<AtomicU64>() },
        )
    }

    /// The payload-free phase of the running coroutine.
    pub(crate) fn phase(&self) -> CoPhase {
        if self.id == 0 {
            return CoPhase::Ready;
        }
        // SAFETY: handle published => coroutine alive on this thread.
        let (head, mid, aux) = unsafe { self.mirror() };
        let head = unsafe { (*head).load(Ordering::Acquire) };
        let mid = unsafe { (*mid).load(Ordering::Relaxed) };
        let aux = unsafe { (*aux).load(Ordering::Relaxed) };
        decode_phase(head, mid, aux)
    }

    /// Whether the coroutine has a yield value available for
    /// runtime-injected yields (preempt / cancel / syscall wait).
    pub(crate) fn has_defer(&self) -> bool {
        if self.id == 0 {
            return false;
        }
        // SAFETY: see `phase`.
        let (head, _, _) = unsafe { self.mirror() };
        (unsafe { (*head).load(Ordering::Acquire) }) & FLAG_HAS_DEFER != 0
    }

    /// The coroutine's name; valid only while the handle is published.
    pub(crate) fn name(&self) -> &'static str {
        if self.id == 0 {
            return "";
        }
        // SAFETY: see `phase`; the vtable fn was generated for this type.
        unsafe { (self.name)(self.co) }
    }

    /// The coroutine-local storage of the running coroutine.
    ///
    /// The returned reference borrows from the coroutine and must not
    /// outlive the resume span the handle was published for.
    pub(crate) fn local(&self) -> Option<&CoroutineLocal<'static>> {
        if self.id == 0 {
            return None;
        }
        let ptr = unsafe { (self.local)(self.co) };
        if ptr.is_null() {
            None
        } else {
            // SAFETY: see `phase`. The `'static` key lifetime is sound for
            // all OC-internal keys (they are `&'static str` literals); the
            // reference itself is bounded by the resume span.
            Some(unsafe { &*ptr })
        }
    }

    /// Transition the running coroutine into `Syscall(name, state)`.
    ///
    /// Returns `false` when the coroutine has no defer yield value — the
    /// caller must then take the synchronous fallback path.
    pub(crate) fn syscall(&self, name: SyscallName, state: SyscallState) -> bool {
        if self.id == 0 {
            return false;
        }
        // SAFETY: see `phase`.
        unsafe { (self.syscall)(self.co, name, state) }
    }

    /// Transition the running coroutine back to `Running`.
    pub(crate) fn running(&self) -> bool {
        if self.id == 0 {
            return false;
        }
        // SAFETY: see `phase`.
        unsafe { (self.running)(self.co) }
    }

    /// The coroutine's stack info deque (through its `UnsafeCell`).
    ///
    /// Callers must uphold the same aliasing contract as
    /// `Coroutine::stack_infos_mut`: at most one `&mut` at a time.
    pub(crate) fn stack_infos_ptr(&self) -> *mut VecDeque<StackInfo> {
        if self.id == 0 {
            return std::ptr::null_mut();
        }
        // SAFETY: see `phase`.
        unsafe { (self.stack_infos)(self.co) }
    }

    /// Stack-overflow trap regs for the running coroutine.
    ///
    /// # Safety
    /// `sp` must be the faulting stack pointer captured by the trap
    /// handler; only call while a coroutine handle is published.
    pub(crate) unsafe fn trap_regs(&self, sp: u64) -> corosensei::trap::TrapHandlerRegs {
        debug_assert!(self.id != 0);
        // SAFETY: forwarded to the caller; see `phase`.
        unsafe { (self.trap)(self.co, sp) }
    }

    /// Yield the running coroutine with its defer value, if it has one.
    ///
    /// Suspends until the coroutine is resumed; the resume argument is
    /// discarded (injected yields have no typed `Param` channel).
    /// Returns `false` when the coroutine has no defer value — callers
    /// must then take the synchronous fallback path (release) or hit the
    /// debug assertion inside the vtable function.
    pub(crate) fn suspend(&self) -> bool {
        if self.id == 0 {
            return false;
        }
        // SAFETY: see `phase`; `has_defer` was checked by the caller.
        unsafe { (self.suspend)(self.co) }
    }

    /// Like [`CurrentCo::suspend`] but arms the resume timestamp first.
    pub(crate) fn suspend_until(&self, timestamp: u64) -> bool {
        if self.id == 0 {
            return false;
        }
        // SAFETY: see `phase`; `has_defer` was checked by the caller.
        unsafe { (self.suspend_until)(self.co, timestamp) }
    }

    /// Request cancellation of the running coroutine.
    ///
    /// Always records the request; suspends immediately only when a defer
    /// value is available, otherwise the coroutine is cancelled at its
    /// next yield point.
    pub(crate) fn cancel(&self) {
        if self.id == 0 {
            return;
        }
        // SAFETY: see `phase`.
        unsafe { (self.cancel)(self.co) }
    }
}

thread_local! {
    // `Cell<CurrentCo>` has no drop glue, so first access on a thread
    // never registers a TLS destructor — the handle is probed from the
    // preempt signal handler and hooked-syscall paths.
    static CURRENT_CO: Cell<CurrentCo> = const { Cell::new(CurrentCo::EMPTY) };
}

/// The handle of the coroutine running on this thread; `id == 0` = none.
pub(crate) fn current_co() -> CurrentCo {
    CURRENT_CO.with(Cell::get)
}

/// Publish the handle of the coroutine about to run; returns the previous
/// one so [`exit_co`] can restore it (nested resume spans).
pub(crate) fn enter_co(running: CurrentCo) -> CurrentCo {
    CURRENT_CO.with(|c| c.replace(running))
}

/// Restore the handle published before the current resume span.
pub(crate) fn exit_co(previous: CurrentCo) {
    CURRENT_CO.with(|c| c.set(previous));
}

/// Suspend the running coroutine for preemption, if it has a defer value.
///
/// Used by the preempt signal handlers: setting no flag, this is a pure
/// opportunistic yield — a coroutine without a defer value simply keeps
/// running until its next real yield point.
#[cfg(feature = "preemptive")]
pub(crate) fn suspend_current_for_preempt() {
    let running = current_co();
    if running.id != 0 && running.has_defer() {
        _ = running.suspend();
    }
}

/// Cancel the running coroutine.
///
/// The cancellation is recorded on the coroutine itself; the coroutine is
/// suspended right away when it has a defer value and otherwise at its
/// next yield point.
pub(crate) fn cancel_current() {
    current_co().cancel();
}

/// Suspend the running coroutine with its defer value (hooked-syscall
/// wait path).
///
/// Returns `false` when there is no coroutine or no defer value: in
/// debug builds the missing value is a contract violation and panics;
/// in release the caller must fall back to synchronous execution.
pub(crate) fn suspend_current() -> bool {
    let running = current_co();
    if running.id == 0 {
        return false;
    }
    if !running.has_defer() {
        debug_assert!(
            false,
            "suspend_current on coroutine {} without a defer yield value",
            running.name()
        );
        return false;
    }
    running.suspend()
}

/// Like [`suspend_current`] but arms the resume timestamp first.
pub(crate) fn suspend_current_until(timestamp: u64) -> bool {
    let running = current_co();
    if running.id == 0 {
        return false;
    }
    if !running.has_defer() {
        debug_assert!(
            false,
            "suspend_current_until on coroutine {} without a defer yield value",
            running.name()
        );
        return false;
    }
    running.suspend_until(timestamp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coroutine::Coroutine;

    #[test]
    fn test_erased_offset() {
        // `erased` follows only non-generic fields, so its offset is
        // instantiation-independent and 8-aligned for `AtomicU64`.
        assert_eq!(ERASED_OFFSET % 8, 0);
        assert_eq!(
            ERASED_OFFSET,
            std::mem::offset_of!(Coroutine<'static, u8, u16, u32>, erased)
        );
    }

    #[test]
    fn test_encode_decode_roundtrip() {
        use std::sync::atomic::AtomicU64;
        let head = AtomicU64::new(0);
        let mid = AtomicU64::new(0);
        let aux = AtomicU64::new(0);

        encode_state(&CoroutineState::<(), ()>::Running, &head, &mid, &aux);
        assert_eq!(decode_phase(head.load(Ordering::Relaxed), mid.load(Ordering::Relaxed), aux.load(Ordering::Relaxed)), CoPhase::Running);

        encode_state(&CoroutineState::<(), ()>::Suspend((), 42), &head, &mid, &aux);
        assert_eq!(decode_phase(head.load(Ordering::Relaxed), mid.load(Ordering::Relaxed), aux.load(Ordering::Relaxed)), CoPhase::Suspend(42));

        encode_state(
            &CoroutineState::<(), ()>::Syscall((), SyscallName::nanosleep, SyscallState::Suspend(7)),
            &head, &mid, &aux,
        );
        assert_eq!(
            decode_phase(head.load(Ordering::Relaxed), mid.load(Ordering::Relaxed), aux.load(Ordering::Relaxed)),
            CoPhase::Syscall(SyscallName::nanosleep, SyscallState::Suspend(7))
        );

        encode_state(&CoroutineState::<(), ()>::Syscall((), SyscallName::sleep, SyscallState::Callback), &head, &mid, &aux);
        assert_eq!(
            decode_phase(head.load(Ordering::Relaxed), mid.load(Ordering::Relaxed), aux.load(Ordering::Relaxed)),
            CoPhase::Syscall(SyscallName::sleep, SyscallState::Callback)
        );

        // Flag bits survive phase transitions.
        head.fetch_or(FLAG_HAS_DEFER, Ordering::Relaxed);
        encode_state(&CoroutineState::<(), ()>::Ready, &head, &mid, &aux);
        assert_ne!(head.load(Ordering::Relaxed) & FLAG_HAS_DEFER, 0);
    }
}
