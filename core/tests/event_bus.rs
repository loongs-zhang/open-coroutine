#[cfg(feature = "ci")]
use open_coroutine_core::common::ci::Guard;
use open_coroutine_core::common::event::{
    CoIdFilter, Event, EventKind, Filter, StateTag, Subscriber,
};
use open_coroutine_core::scheduler::Scheduler;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Default, Clone)]
struct Recorder {
    events: Arc<Mutex<Vec<(u64, StateTag, StateTag)>>>,
}

impl Subscriber for Recorder {
    fn on_event(&self, event: &Event<'_, '_>) {
        self.events
            .lock()
            .expect("recorder poisoned")
            .push((event.co_id, event.old, event.new));
    }
}

fn subscribe_all(
    scheduler: &mut Scheduler<'_>,
) -> (
    Recorder,
    open_coroutine_core::common::event::SubscriptionGuard,
) {
    let recorder = Recorder::default();
    let filter = Filter::new(EventKind::ALL, CoIdFilter::Any);
    let guard = scheduler
        .subscribe_event(Box::new(recorder.clone()), &[filter])
        .expect("subscribe");
    (recorder, guard)
}

#[test]
fn scheduler_publishes_state_events() {
    #[cfg(feature = "ci")]
    let _guard = Guard::init();
    let mut scheduler = Scheduler::default();
    let (recorder, _subscription) = subscribe_all(&mut scheduler);
    scheduler
        .submit_co(|_, _| None, None, None)
        .expect("submit");
    _ = scheduler
        .try_timed_schedule(Duration::from_secs(5))
        .expect("schedule");
    let events = recorder.events.lock().expect("recorder poisoned");
    assert!(
        events.iter().any(|&(_, _, new)| new == StateTag::Running),
        "a running event should be published: {events:?}"
    );
    assert!(
        events.iter().any(|&(_, _, new)| new == StateTag::Complete),
        "a complete event should be published: {events:?}"
    );
}

#[test]
fn raii_unsubscribe_stops_events() {
    #[cfg(feature = "ci")]
    let _guard = Guard::init();
    let mut scheduler = Scheduler::default();
    let recorder = Recorder::default();
    let filter = Filter::new(EventKind::ALL, CoIdFilter::Any);
    let subscription = scheduler
        .subscribe_event(Box::new(recorder.clone()), &[filter])
        .expect("subscribe");
    scheduler
        .submit_co(|_, _| None, None, None)
        .expect("submit");
    _ = scheduler
        .try_timed_schedule(Duration::from_secs(5))
        .expect("schedule");
    let first_round = recorder.events.lock().expect("recorder poisoned").len();
    assert!(first_round > 0, "events should be published: {first_round}");
    drop(subscription);
    scheduler
        .submit_co(|_, _| None, None, None)
        .expect("submit again");
    _ = scheduler
        .try_timed_schedule(Duration::from_secs(5))
        .expect("schedule again");
    let second_round = recorder.events.lock().expect("recorder poisoned").len();
    assert_eq!(
        first_round, second_round,
        "no events after the subscription is dropped"
    );
}

#[test]
fn invalid_filters_are_rejected() {
    #[cfg(feature = "ci")]
    let _guard = Guard::init();
    let mut scheduler = Scheduler::default();
    assert!(
        scheduler
            .subscribe_event(Box::new(Recorder::default()), &[])
            .is_err()
    );
    assert!(
        scheduler
            .subscribe_event(
                Box::new(Recorder::default()),
                &[Filter::new(EventKind::NONE, CoIdFilter::Any)]
            )
            .is_err()
    );
}
