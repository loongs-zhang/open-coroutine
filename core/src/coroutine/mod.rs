use crate::common::constants::CoroutineState;
use crate::common::ordered_work_steal::Ordered;
use crate::coroutine::listener::Listener;
use crate::coroutine::local::CoroutineLocal;
use crate::{impl_display_by_debug, impl_for_named};
use std::any::type_name;
use std::collections::VecDeque;
use std::ffi::c_longlong;
use std::fmt::{Debug, Formatter};
use std::ops::Deref;

/// Coroutine suspender abstraction and impl.
pub mod suspender;

/// Coroutine local abstraction.
pub mod local;

/// Coroutine listener abstraction and impl.
pub mod listener;

#[cfg(feature = "korosensei")]
pub use korosensei::Coroutine;
#[cfg(feature = "korosensei")]
mod korosensei;

/// Type-erased probe of the running coroutine.
#[cfg(feature = "korosensei")]
pub(crate) mod erased;

/// Create a new coroutine.
#[macro_export]
macro_rules! co {
    ($name:expr, $f:expr, $size:expr, $priority:expr $(,)?) => {
        $crate::coroutine::Coroutine::new($name, $f, $size, $priority)
    };
    ($f:expr, $size:literal, $priority:literal $(,)?) => {
        $crate::coroutine::Coroutine::new(None, $f, $size, Some($priority))
    };
    ($name:expr, $f:expr, $size:expr $(,)?) => {
        $crate::coroutine::Coroutine::new($name, $f, $size, None)
    };
    ($f:expr, $size:literal $(,)?) => {
        $crate::coroutine::Coroutine::new(None, $f, $size, None)
    };
    ($name:expr, $f:expr $(,)?) => {
        $crate::coroutine::Coroutine::new($name, $f, None, None)
    };
    ($f:expr $(,)?) => {
        $crate::coroutine::Coroutine::new(None, $f, None, None)
    };
}

/// The coroutine stack information.
#[repr(C)]
#[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct StackInfo {
    /// The base address of the stack. This is the highest address
    /// since stacks grow downwards on most modern architectures.
    pub stack_top: usize,
    /// The maximum limit address of the stack. This is the lowest address
    /// since stacks grow downwards on most modern architectures.
    pub stack_bottom: usize,
}

/// Remaining stack bytes at `sp` within `infos` — the payload-free core
/// of [`Coroutine::remaining_stack`], also used by the erased
/// `maybe_grow` path.
pub(crate) fn remaining_stack_in(infos: &VecDeque<StackInfo>, sp: usize) -> usize {
    infos
        .iter()
        .find(|info| info.stack_bottom <= sp && sp < info.stack_top)
        .map_or(0, |info| sp.saturating_sub(info.stack_bottom))
}

/// Coroutine state abstraction and impl.
mod state;

impl<'c, Param, Yield, Return> Coroutine<'c, Param, Yield, Return> {
    /// Get the name of this coroutine.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Get the id of this coroutine.
    #[allow(clippy::cast_possible_truncation)]
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Returns the current state of this `StateCoroutine`.
    pub fn state(&self) -> CoroutineState<Yield, Return>
    where
        Yield: Copy,
        Return: Copy,
    {
        self.state.get()
    }

    /// Add a listener to this coroutine.
    pub fn add_listener(&mut self, listener: impl Listener<Yield, Return> + 'c) {
        self.add_raw_listener(Box::leak(Box::new(listener)));
    }

    /// Queries the amount of remaining stack as interpreted by this coroutine.
    ///
    /// This function will return the amount of stack space left which will be used
    /// to determine whether a stack switch should be made or not.
    ///
    /// # Safety
    ///
    /// This can only be done safely in coroutine.
    pub unsafe fn remaining_stack(&self) -> usize {
        let current_sp = psm::stack_pointer() as usize;
        self.stack_infos_ref()
            .iter()
            .find(|info| info.stack_bottom <= current_sp && current_sp < info.stack_top)
            .map_or(0, |info| current_sp.saturating_sub(info.stack_bottom))
    }

    /// Queries the current stack info of this coroutine.
    ///
    /// The first used stack index is 0 and increases with usage.
    pub fn stack_infos(&self) -> VecDeque<StackInfo> {
        self.stack_infos_ref().clone()
    }

    /// Checks whether the stack pointer at the point where a trap occurred is
    /// within the coroutine that this `CoroutineTrapHandler` was produced from.
    /// This check includes any guard pages on the stack and will therefore
    /// still return true in the case of a stack overflow.
    ///
    /// The result of this function is only meaningful if the coroutine has not
    /// been dropped yet.
    pub fn stack_ptr_in_bounds(&self, stack_ptr: u64) -> bool {
        for info in self.stack_infos_ref() {
            if info.stack_bottom as u64 <= stack_ptr && stack_ptr < info.stack_top as u64 {
                return true;
            }
        }
        false
    }

    /// Grows the call stack if necessary.
    ///
    /// This function is intended to be called at manually instrumented points in a program where
    /// recursion is known to happen quite a bit. This function will check to see if we're within
    /// `20 * 1024` bytes of the end of the stack, and if so it will allocate a new stack of at least
    /// `128 * 1024` bytes.
    ///
    /// The closure `f` is guaranteed to run on a stack with at least `32 * 1024` bytes, and it will be
    /// run on the current stack if there's space available.
    #[inline(always)]
    #[allow(clippy::inline_always)]
    #[doc = include_str!("../../docs/en/scalable-stack.md")]
    pub fn maybe_grow<R, F: FnOnce() -> R>(callback: F) -> std::io::Result<R> {
        Self::maybe_grow_with(
            crate::common::default_red_zone(),
            crate::common::constants::DEFAULT_STACK_SIZE,
            callback,
        )
    }
}

impl<Yield, Return> Coroutine<'_, (), Yield, Return>
where
    Yield: Debug + Copy + Eq,
    Return: Debug + Copy + Eq,
{
    /// A simpler version of [`Coroutine::resume_with`].
    pub fn resume(&mut self) -> std::io::Result<CoroutineState<Yield, Return>> {
        self.resume_with(())
    }
}

impl<Param, Yield, Return> Coroutine<'_, Param, Yield, Return>
where
    Yield: Debug + Copy + Eq,
    Return: Debug + Copy + Eq,
{
    /// Resumes the execution of this coroutine.
    ///
    /// The argument will be passed into the coroutine as a resume argument.
    ///
    /// # Errors
    /// if current coroutine state is unexpected.
    pub fn resume_with(&mut self, arg: Param) -> std::io::Result<CoroutineState<Yield, Return>> {
        let current = self.state();
        if let CoroutineState::Complete(r) = current {
            return Ok(CoroutineState::Complete(r));
        }
        if let CoroutineState::Error(e) = current {
            return Ok(CoroutineState::Error(e));
        }
        // `Yield = ()` coroutines get a defer value for free: `()` is the
        // only value of its type, so the gate below is the whole check.
        // Stable Rust cannot specialize on `Yield = ()` inside generic
        // code (inherent impls overlap, autoref probes collapse to the
        // fallback), so `type_name` — a compile-time constant per
        // monomorphization that needs no `'static` bound — is the
        // discriminator. Other types rely on `set_defer_yield` or the
        // first real yield; while the slot is empty the coroutine is
        // invisible to runtime injection.
        if self.defer_yield.get().is_none() && type_name::<Yield>() == "()" {
            // SAFETY: gated on `Yield` literally being `()`, which has no
            // invalid bit patterns — `zeroed` produces its only value.
            self.defer_yield.set(Some(unsafe { std::mem::zeroed() }));
            self.sync_defer_flag();
        }
        // Publish the type-erased handle for the whole `raw_resume` span:
        // signal handlers, hooked syscalls, the monitor and the event loop
        // probe it instead of casting the coroutine pointer themselves.
        let previous = erased::enter_co(erased::CurrentCo {
            id: self.id(),
            co: std::ptr::from_ref(self).cast(),
            type_tag: type_name::<(Param, Yield, Return)>(),
            name: korosensei::name_erased::<Param, Yield, Return>,
            syscall: korosensei::syscall_erased::<Param, Yield, Return>,
            running: korosensei::running_erased::<Param, Yield, Return>,
            local: korosensei::local_erased::<Param, Yield, Return>,
            stack_infos: korosensei::stack_infos_erased::<Param, Yield, Return>,
            trap: korosensei::trap_erased::<Param, Yield, Return>,
            suspend: korosensei::suspend_erased::<Param, Yield, Return>,
            suspend_until: korosensei::suspend_until_erased::<Param, Yield, Return>,
            cancel: korosensei::cancel_erased::<Param, Yield, Return>,
        });
        let result = self.resume_running(arg);
        erased::exit_co(previous);
        result
    }

    /// The resume span proper: state transition, signal handler
    /// registration, preemption arming, then `raw_resume`.
    fn resume_running(
        &mut self,
        arg: Param,
    ) -> std::io::Result<CoroutineState<Yield, Return>> {
        self.running()?;
        #[cfg(unix)]
        crate::signal::register_handler(crate::signal::Signal::Cancel, suspender::on_cancel)
            .expect("install SIGVTALRM handler failed !");
        cfg_if::cfg_if! {
            if #[cfg(feature = "preemptive")] {
                // Only coroutines holding a defer yield value can be
                // preempted; `Yield = ()` coroutines got theirs from the
                // probe above.
                let _preempt_once = if self.defer_yield.get().is_some() {
                    // Keep the guard alive across `raw_resume`; dropping it
                    // earlier would remove the notify node before the
                    // coroutine runs.
                    Some(crate::monitor::PreemptOnce::new()?)
                } else {
                    None
                };
            }
        }
        self.raw_resume(arg)
    }
}

impl<Param, Yield, Return> Debug for Coroutine<'_, Param, Yield, Return>
where
    Yield: Debug + Copy,
    Return: Debug + Copy,
{
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Coroutine")
            .field("name", &self.name())
            .field("state", &self.state())
            .field("stack_infos", &self.stack_infos())
            .field("local", &self.local)
            .field("priority", &self.priority)
            .finish()
    }
}

impl<'c, Param, Yield, Return> Deref for Coroutine<'c, Param, Yield, Return> {
    type Target = CoroutineLocal<'c>;

    fn deref(&self) -> &Self::Target {
        &self.local
    }
}

impl<Param, Yield, Return> Ordered for Coroutine<'_, Param, Yield, Return> {
    fn priority(&self) -> Option<c_longlong> {
        self.priority
    }
}

impl_display_by_debug!(
    Coroutine<'c, Param, Yield, Return>
    where
        Yield: Debug + Copy,
        Return: Debug + Copy
);

impl_for_named!(Coroutine<'c, Param, Yield, Return>);

impl<'c, Param, Yield, Return> Coroutine<'c, Param, Yield, Return> {
    /// Get the coroutine running on this thread, but only when its
    /// `(Param, Yield, Return)` types are exactly these — verified via
    /// the `type_name` tag, so a mismatched coroutine yields `None`
    /// instead of a mis-cast reference.
    #[must_use]
    pub fn current<'current>() -> Option<&'current Self> {
        let running = erased::current_co();
        if running.id == 0
            || running.type_tag() != type_name::<(Param, Yield, Return)>()
        {
            return None;
        }
        // SAFETY: the handle was published by a `resume_with` of this exact
        // coroutine type and is only valid inside that resume span; the
        // type tag check above rules out layout-mismatched casts.
        Some(unsafe { &*running.co.cast::<Self>() })
    }
}
