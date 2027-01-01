//! Synchronous, single-thread-per-scheduler event bus with `kind/co_id`
//! filters, subscription-time cycle detection and a runtime cycle breaker.
//!
//! The bus is owned by a [`crate::scheduler::Scheduler`] and is only touched
//! on that scheduler's thread. Events are published synchronously from
//! [`crate::coroutine::Coroutine`] state transitions through a thread-local
//! current-bus pointer installed for the duration of a schedule step, so a
//! subscriber sees exactly the state changes driven by that scheduler —
//! including work-steal handovers, which stay bound to the owning scheduler.
//!
//! The classic [`crate::coroutine::listener::Listener`] callbacks are
//! unaffected: both mechanisms run side by side, the bus only adds
//! filterable, RAII-managed subscriptions.

use crate::common::constants::{CURRENT_EVENT_BUS_KEY, SyscallState};
use crate::common::reentrant::ReentrantGuard;
use crate::coroutine::local::CoroutineLocal;
use crate::impl_current_for;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fmt::{Debug, Formatter};
use std::io::Error;
use std::marker::PhantomData;
use std::ops::{BitAnd, BitOr};
use std::sync::atomic::{AtomicU64, Ordering};

const OWNER_TOKEN_KEY: &str = "open_coroutine_owner_token";

const EVENT_PUBLISH_KEY: &str = "open_coroutine_event_publish_depth";

static NEXT_SUBSCRIPTION_GENERATION: AtomicU64 = AtomicU64::new(1);

/// Event kind bit flags. One bit per concrete event kind; masks combine bits.
#[repr(transparent)]
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Default)]
pub struct EventKind(u32);

impl EventKind {
    /// No event kind; the empty mask.
    pub const NONE: Self = Self(0);
    /// The coroutine became ready to run.
    pub const READY: Self = Self(1 << 0);
    /// The coroutine started running.
    pub const RUNNING: Self = Self(1 << 1);
    /// The coroutine suspended itself.
    pub const SUSPEND: Self = Self(1 << 2);
    /// The coroutine entered or progressed a syscall.
    pub const SYSCALL: Self = Self(1 << 3);
    /// The coroutine was cancelled.
    pub const CANCELED: Self = Self(1 << 4);
    /// The coroutine completed with a return value.
    pub const COMPLETE: Self = Self(1 << 5);
    /// The coroutine failed with an error message.
    pub const ERROR: Self = Self(1 << 6);
    /// The mask of all known kinds.
    pub const ALL: Self = Self((1 << 7) - 1);

    /// The raw bit flags of this mask.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Whether this mask contains no kind at all.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether this mask and `other` share at least one kind.
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    const fn is_subset_of(self, other: Self) -> bool {
        (self.0 & !other.0) == 0
    }

    const fn from_bit(bit: usize) -> Self {
        Self(1 << bit)
    }
}

impl BitAnd for EventKind {
    type Output = Self;

    fn bitand(self, rhs: Self) -> Self::Output {
        Self(self.0 & rhs.0)
    }
}

impl BitOr for EventKind {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

const KIND_BITS: usize = u32::BITS as usize;

fn bit_indices(mask: EventKind) -> impl Iterator<Item = usize> {
    (0..KIND_BITS).filter(move |bit| (mask.0 & (1 << bit)) != 0)
}

/// Compact state tag carried in events (avoids `CoroutineState<Y, R>` generics).
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum StateTag {
    /// The coroutine is ready to run.
    Ready,
    /// The coroutine is running.
    Running,
    /// The coroutine is suspended until a deadline.
    Suspend,
    /// The coroutine is inside a syscall in the given state.
    Syscall(SyscallState),
    /// The coroutine was cancelled.
    Canceled,
    /// The coroutine completed.
    Complete,
    /// The coroutine failed.
    Error,
}

/// Filter for a subscriber: kind mask first, then exact `co_id` match.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum CoIdFilter {
    /// Match any coroutine.
    Any,
    /// Match only the coroutine with this id.
    Exact(u64),
}

impl CoIdFilter {
    fn matches(self, co_id: u64) -> bool {
        match self {
            Self::Any => true,
            Self::Exact(expected) => co_id == expected,
        }
    }
}

/// Filter combining an [`EventKind`] mask with a [`CoIdFilter`].
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct Filter {
    /// Kinds this filter accepts.
    pub kind_mask: EventKind,
    /// Coroutines this filter accepts.
    pub co_id: CoIdFilter,
}

impl Filter {
    /// Creates a filter from a kind mask and a coroutine id filter.
    #[must_use]
    pub const fn new(kind_mask: EventKind, co_id: CoIdFilter) -> Self {
        Self { kind_mask, co_id }
    }

    fn matches(&self, event: &Event<'_, '_>) -> bool {
        if !self.kind_mask.intersects(event.kind) {
            return false;
        }
        self.co_id.matches(event.co_id)
    }
}

/// Event passed to subscribers.
#[derive(Debug)]
pub struct Event<'a, 'c> {
    /// The kind of this event.
    pub kind: EventKind,
    /// The id of the coroutine this event is about.
    pub co_id: u64,
    /// The state before the transition.
    pub old: StateTag,
    /// The state after the transition.
    pub new: StateTag,
    /// The coroutine local of the coroutine this event is about.
    pub local: &'a CoroutineLocal<'c>,
    /// The name of the scheduler that owns the coroutine, if bound.
    pub owner: Option<&'a str>,
}

/// A consumer of [`Event`]s published on an [`EventBus`].
pub trait Subscriber: Debug {
    /// Called synchronously on the scheduler thread for every matching event.
    fn on_event(&self, event: &Event<'_, '_>);

    /// Bitmask of event kinds this subscriber may publish synchronously from
    /// `on_event`. [`EventKind::NONE`] means it never publishes.
    fn produces(&self) -> EventKind {
        EventKind::NONE
    }
}

/// Errors returned by [`EventBus::subscribe`] and [`EventBus::publish`].
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum EventBusError {
    /// Subscribing these filters would introduce a produces/listens cycle.
    SubscriptionCycle {
        /// The kind the cycle starts from.
        from: EventKind,
        /// The kind the cycle ends at.
        to: EventKind,
    },
    /// A publish was attempted from inside another publish.
    ReentrantPublish {
        /// The kind being published.
        kind: EventKind,
        /// The coroutine the event is about.
        co_id: u64,
    },
    /// The given filters are invalid.
    InvalidFilter {
        /// Why the filters are invalid.
        reason: &'static str,
    },
}

impl std::fmt::Display for EventBusError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SubscriptionCycle { from, to } => write!(
                f,
                "event subscription cycle: {:?} -> {:?}",
                from.bits(),
                to.bits()
            ),
            Self::ReentrantPublish { kind, co_id } => write!(
                f,
                "reentrant event publish: kind={} co_id={co_id}",
                kind.bits()
            ),
            Self::InvalidFilter { reason } => write!(f, "invalid event filter: {reason}"),
        }
    }
}

impl std::error::Error for EventBusError {}

fn bus_error(error: EventBusError) -> Error {
    Error::other(error)
}

#[derive(Debug)]
struct Entry {
    subscriber: Box<dyn Subscriber>,
    filters: Vec<Filter>,
    produces: EventKind,
    generation: u64,
}

/// Owned subscription handle. Dropping it unregisters the subscriber; removal
/// during an active publish is deferred until the dispatch finishes.
#[derive(Debug)]
pub struct SubscriptionGuard {
    bus: *const EventBus,
    index: usize,
    generation: u64,
    _not_send: PhantomData<*const ()>,
}

impl Drop for SubscriptionGuard {
    fn drop(&mut self) {
        // SAFETY: the bus owns the subscription table and must outlive this
        // guard; the bus is single-threaded (checked by `!Send`).
        unsafe {
            (*self.bus).request_unsubscribe(self.index, self.generation);
        }
    }
}

struct PublishFinishGuard<'a> {
    bus: &'a EventBus,
}

impl Drop for PublishFinishGuard<'_> {
    fn drop(&mut self) {
        self.bus.dispatching.set(false);
        self.bus.flush_pending_removals();
    }
}

/// Per-scheduler synchronous event bus.
pub struct EventBus {
    name: String,
    entries: RefCell<Vec<Option<Box<Entry>>>>,
    dispatching: Cell<bool>,
    pending_removals: RefCell<VecDeque<(usize, u64)>>,
}

impl Debug for EventBus {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventBus")
            .field("name", &self.name)
            .field("entries", &self.entries.borrow().len())
            .field("dispatching", &self.dispatching.get())
            .field("pending_removals", &self.pending_removals.borrow().len())
            .finish()
    }
}

impl EventBus {
    /// Creates a bus named after its owner (used in log messages).
    #[must_use]
    pub fn new(name: String) -> Self {
        Self {
            name,
            entries: RefCell::new(Vec::new()),
            dispatching: Cell::new(false),
            pending_removals: RefCell::new(VecDeque::new()),
        }
    }

    /// Registers a subscriber. Fails when filters are invalid or the declared
    /// produces/listens edges would introduce a cycle.
    ///
    /// # Errors
    /// if the filters are invalid or a subscription cycle would be created.
    pub fn subscribe(
        &mut self,
        subscriber: Box<dyn Subscriber>,
        filters: &[Filter],
    ) -> Result<SubscriptionGuard, Error> {
        if filters.is_empty() {
            return Err(bus_error(EventBusError::InvalidFilter {
                reason: "empty filter list",
            }));
        }
        for filter in filters {
            if filter.kind_mask.is_empty() {
                return Err(bus_error(EventBusError::InvalidFilter {
                    reason: "kind mask is zero",
                }));
            }
            if !filter.kind_mask.is_subset_of(EventKind::ALL) {
                return Err(bus_error(EventBusError::InvalidFilter {
                    reason: "kind mask contains unknown bits",
                }));
            }
        }
        let produces = subscriber.produces();
        if !produces.is_subset_of(EventKind::ALL) {
            return Err(bus_error(EventBusError::InvalidFilter {
                reason: "produces mask contains unknown bits",
            }));
        }
        if let Some((from, to)) = self.find_cycle_with(filters, produces) {
            return Err(bus_error(EventBusError::SubscriptionCycle { from, to }));
        }

        let generation = NEXT_SUBSCRIPTION_GENERATION.fetch_add(1, Ordering::Relaxed);
        let entry = Entry {
            subscriber,
            filters: filters.to_vec(),
            produces,
            generation,
        };
        let mut entries = self.entries.borrow_mut();
        let index = entries
            .iter()
            .position(Option::is_none)
            .unwrap_or(entries.len());
        if index == entries.len() {
            entries.push(Some(Box::new(entry)));
        } else if let Some(slot) = entries.get_mut(index) {
            *slot = Some(Box::new(entry));
        }
        drop(entries);
        Ok(SubscriptionGuard {
            bus: std::ptr::from_ref(self),
            index,
            generation,
            _not_send: PhantomData,
        })
    }

    fn find_cycle_with(
        &self,
        filters: &[Filter],
        produces: EventKind,
    ) -> Option<(EventKind, EventKind)> {
        let mut adjacency: Vec<Vec<usize>> = vec![Vec::new(); KIND_BITS];
        let entries = self.entries.borrow();
        for entry in entries.iter().flatten() {
            Self::add_edges(&mut adjacency, &entry.filters, entry.produces);
        }
        Self::add_edges(&mut adjacency, filters, produces);
        Self::find_cycle(&adjacency)
            .map(|(from, to)| (EventKind::from_bit(from), EventKind::from_bit(to)))
    }

    fn add_edges(adjacency: &mut [Vec<usize>], filters: &[Filter], produces: EventKind) {
        let produces_bits: Vec<usize> = bit_indices(produces).collect();
        for filter in filters {
            for from in bit_indices(filter.kind_mask) {
                for &to in &produces_bits {
                    if let Some(node) = adjacency.get_mut(from) {
                        node.push(to);
                    }
                }
            }
        }
    }

    fn find_cycle(adjacency: &[Vec<usize>]) -> Option<(usize, usize)> {
        fn visit(
            node: usize,
            adjacency: &[Vec<usize>],
            state: &mut [u8],
        ) -> Option<(usize, usize)> {
            if state.get(node).copied().unwrap_or(0) == 1 {
                return Some((node, node));
            }
            if let Some(slot) = state.get_mut(node) {
                *slot = 1;
            }
            for &next in adjacency.get(node).into_iter().flatten() {
                if state.get(next).copied() == Some(1) {
                    return Some((node, next));
                }
                if state.get(next).copied() == Some(0)
                    && let Some(cycle) = visit(next, adjacency, state)
                {
                    return Some(cycle);
                }
            }
            if let Some(slot) = state.get_mut(node) {
                *slot = 2;
            }
            None
        }

        let mut state = vec![0u8; adjacency.len()];
        for node in 0..adjacency.len() {
            if state.get(node).copied() == Some(0)
                && let Some(cycle) = visit(node, adjacency, &mut state)
            {
                return Some(cycle);
            }
        }
        None
    }

    fn request_unsubscribe(&self, index: usize, generation: u64) {
        if self.dispatching.get() {
            self.pending_removals
                .borrow_mut()
                .push_back((index, generation));
            return;
        }
        self.remove_entry(index, generation);
    }

    fn remove_entry(&self, index: usize, generation: u64) {
        let mut entries = self.entries.borrow_mut();
        if let Some(slot) = entries.get_mut(index)
            && slot
                .as_ref()
                .is_some_and(|entry| entry.generation == generation)
        {
            *slot = None;
        }
    }

    fn flush_pending_removals(&self) {
        let removals: VecDeque<(usize, u64)> =
            std::mem::take(&mut *self.pending_removals.borrow_mut());
        for (index, generation) in removals {
            self.remove_entry(index, generation);
        }
    }

    /// Dispatches `event` to every subscriber whose filters match.
    ///
    /// # Errors
    /// if called from inside another publish (reentrancy guard).
    pub fn publish(&self, event: &Event<'_, '_>) -> Result<(), Error> {
        let Some(_guard) = ReentrantGuard::try_new(EVENT_PUBLISH_KEY) else {
            return Err(bus_error(EventBusError::ReentrantPublish {
                kind: event.kind,
                co_id: event.co_id,
            }));
        };
        self.dispatching.set(true);
        let _finish = PublishFinishGuard { bus: self };

        let len = self.entries.borrow().len();
        for index in 0..len {
            let entry_ptr = {
                let entries = self.entries.borrow();
                entries
                    .get(index)
                    .and_then(|slot| slot.as_deref())
                    .map(std::ptr::from_ref)
            };
            let Some(entry_ptr) = entry_ptr else {
                continue;
            };
            // SAFETY: entries are only mutated when `dispatching` is false;
            // removals during dispatch are deferred, so the boxed entry stays
            // alive and stable while borrowed here.
            let entry = unsafe { &*entry_ptr };
            if !entry.filters.iter().any(|filter| filter.matches(event)) {
                continue;
            }
            _ = crate::catch!(
                || entry.subscriber.on_event(event),
                format!("Event subscriber on {} failed without message", self.name),
                format!("EventBus {}", self.name)
            );
        }
        Ok(())
    }
}

impl_current_for!(EVENT_BUS, EventBus, CURRENT_EVENT_BUS_KEY);

/// Publishes an event to the active bus: the running coroutine's injected bus,
/// or the thread's entered bus outside coroutine execution. Coroutines running
/// without a scheduler bus (standalone/test coroutines) have no subscribers.
///
/// # Errors
/// if the active bus rejects the publish (e.g. reentrant publish).
pub fn publish(event: &Event<'_, '_>) -> Result<(), Error> {
    EventBus::current().map_or(Ok(()), |bus| bus.publish(event))
}

/// Binds the owning scheduler's name to the coroutine local, once.
pub fn bind_owner(local: &CoroutineLocal<'_>, owner: &str) {
    if local.get_ref::<String>(OWNER_TOKEN_KEY).is_none() {
        _ = local.put(OWNER_TOKEN_KEY, owner.to_owned());
    }
}

/// The owning scheduler's name bound by [`bind_owner`], if any.
#[must_use]
pub fn owner_name<'a>(local: &'a CoroutineLocal<'_>) -> Option<&'a str> {
    local.get_ref::<String>(OWNER_TOKEN_KEY).map(String::as_str)
}

#[cfg(test)]
mod tests {
    use super::{CoIdFilter, Event, EventBus, EventKind, Filter, StateTag, Subscriber};
    use crate::coroutine::local::CoroutineLocal;
    use std::sync::{Arc, Mutex};

    #[derive(Debug, Default, Clone)]
    struct Recorder {
        events: Arc<Mutex<Vec<(u64, StateTag, StateTag)>>>,
    }

    impl Subscriber for Recorder {
        fn on_event(&self, event: &Event<'_, '_>) {
            self.events.lock().expect("recorder poisoned").push((
                event.co_id,
                event.old,
                event.new,
            ));
        }
    }

    fn event(co_id: u64, new: StateTag) -> Event<'static, 'static> {
        Event {
            kind: EventKind::SUSPEND,
            co_id,
            old: StateTag::Running,
            new,
            local: static_local(),
            owner: None,
        }
    }

    /// Builds an empty coroutine local for tests. Test events never dereference
    /// it through the recorder; the bus only forwards the reference.
    fn static_local() -> &'static CoroutineLocal<'static> {
        Box::leak(Box::new(CoroutineLocal::default()))
    }

    #[test]
    fn filters_and_raii_unsubscribe() {
        let recorder = Recorder::default();
        let mut bus = EventBus::new("test-bus".to_owned());
        let guard = bus
            .subscribe(
                Box::new(recorder.clone()),
                &[Filter::new(EventKind::SUSPEND, CoIdFilter::Exact(1))],
            )
            .expect("subscribe");
        _ = bus.publish(&event(1, StateTag::Suspend)).expect("publish");
        // Filtered out by co_id.
        _ = bus.publish(&event(2, StateTag::Suspend)).expect("publish");
        drop(guard);
        // Filtered out by the unsubscribed guard.
        _ = bus.publish(&event(1, StateTag::Suspend)).expect("publish");
        assert_eq!(
            recorder
                .events
                .lock()
                .expect("recorder poisoned")
                .as_slice(),
            [(1, StateTag::Running, StateTag::Suspend)]
        );
    }

    #[test]
    fn rejects_invalid_filters() {
        let mut bus = EventBus::new("test-bus".to_owned());
        assert!(bus.subscribe(Box::new(Recorder::default()), &[]).is_err());
        assert!(
            bus.subscribe(
                Box::new(Recorder::default()),
                &[Filter::new(EventKind::NONE, CoIdFilter::Any)]
            )
            .is_err()
        );
    }
}
