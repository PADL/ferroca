//! Counters, and what their notifiers tell of them.

mod common;

use common::{Controller, message, run};
use ferroca::classes::*;
use ferroca::types::*;
use ferroca::wire::{Decode, Encode};
use ferroca::{Device, Status};
use std::rc::Rc;
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout};

const NOTIFIER: ONo = 5000;
const AGENT: ONo = 5001;
const APPLICATION: ONo = 5002;
const INTERFACE: ONo = 5003;
const OUT_OF_RANGE: Result<(), Status> = Err(Status::ParameterOutOfRange);

fn counters(ids: &[u16]) -> CounterSet {
    let counters = ids.iter().map(|&id| Counter {
        id,
        role: format!("Counter {id}"),
        ..Default::default()
    });
    CounterSet {
        counters: counters.collect(),
        ..Default::default()
    }
}

fn filter(period: f32, count_delta: u64) -> CounterNotifierFilterParameters {
    CounterNotifierFilterParameters {
        period,
        count_delta,
        ..Default::default()
    }
}

struct Bench {
    device: Device,
    notifier: Rc<CounterNotifier>,
    agent: Rc<CounterSetAgent>,
    /// Asks, and hears nothing else.
    controller: Controller,
    /// Has subscribed to the notifier.
    watcher: Controller,
}

async fn watch(device: &Device) -> Controller {
    let mut watcher = Controller::connect(device);
    let event = Event {
        emitter_ono: NOTIFIER,
        event_id: EventID::new(3, 1),
    };
    let parameters = (event, NotificationDeliveryMode::Normal, Vec::<u8>::new());
    watcher.call::<()>(4, (3, 8), 3, parameters).await.unwrap();
    watcher
}

/// What a notifier tells: by counter, with only the last of the ID of the set that it is in.
async fn told(watcher: &mut Controller) -> Vec<(u8, u16, u64)> {
    let received = timeout(Duration::from_secs(60), watcher.receive()).await;
    let (kind, pdu) = received.expect("told nothing");
    assert_eq!(kind, 5, "not a notification: {pdu:?}");
    let (event, _, data): (Event, u8, CounterUpdateEventData) =
        Decode::from_bytes(message(&pdu)).unwrap();
    assert_eq!(event.emitter_ono, NOTIFIER);
    let updates = data.updates.iter();
    updates
        .map(|u| (*u.counter_set_id.last().unwrap(), u.counter_id, u.value))
        .collect()
}

impl Bench {
    async fn new() -> Self {
        let device = Device::new();
        let root = device.root();
        let agent = CounterSetAgent::new("Counts");
        agent.counter_set.set(counters(&[1, 2]));
        let agent = device.add_numbered(&root, AGENT, agent).unwrap();
        let notifier = CounterNotifier::new("Notifier");
        let notifier = device.add_numbered(&root, NOTIFIER, notifier).unwrap();
        Self {
            controller: Controller::connect(&device),
            watcher: watch(&device).await,
            device,
            notifier,
            agent,
        }
    }

    async fn ask(&mut self, target: ONo, method: (u16, u16), p: impl Encode) -> Result<(), Status> {
        // how many there are is no matter of these tests
        let count = match method {
            (3, 37 | 38) => 3,
            (3, 39) | (3, 4 | 5) | (2, 22 | 23) => 2,
            (2, 24) | (3, 6) => 0,
            _ => 1,
        };
        self.controller.call(target, method, count, p).await
    }

    async fn attach(&mut self, counter: u16) {
        self.ask(AGENT, (3, 4), (counter, NOTIFIER)).await.unwrap();
    }

    /// The device counts.
    fn count(&self, index: usize, value: u64) {
        let change = PropertyChangeType::ItemChanged;
        let set = &self.agent.counter_set;
        set.update(change, |set| set.counters[index].value = value);
    }
}

#[test]
fn a_notifier_tells_every_so_many_counts() {
    run(async {
        let mut bench = Bench::new().await;
        bench.count(0, 100);
        bench.attach(1).await;
        // nothing, until it is given a filter
        bench.count(0, 200);
        assert!(bench.watcher.is_quiet().await);

        bench.ask(NOTIFIER, (3, 3), filter(0.0, 10)).await.unwrap();
        // it goes from what there was when it was attached
        bench.count(0, 201);
        assert_eq!(told(&mut bench.watcher).await, [(1, 1, 201)]);
        bench.count(0, 210);
        bench.count(1, 1000); // not attached
        assert!(bench.watcher.is_quiet().await);
        bench.count(0, 211);
        assert_eq!(told(&mut bench.watcher).await, [(1, 1, 211)]);
        let last: Vec<CounterUpdate> = bench
            .controller
            .call(NOTIFIER, (3, 1), 0, ())
            .await
            .unwrap();
        assert_eq!((last.len(), last[0].value), (1, 211));

        // down is as far as up
        bench.count(0, 201);
        assert_eq!(told(&mut bench.watcher).await, [(1, 1, 201)]);

        bench.ask(AGENT, (3, 5), (1u16, NOTIFIER)).await.unwrap();
        bench.count(0, 900);
        // attached anew, it starts anew
        bench.attach(1).await;
        bench.count(0, 905);
        assert!(bench.watcher.is_quiet().await);
    });
}

#[test]
fn a_threshold_holds_back_what_does_not_pass() {
    run(async {
        use RelationalOperator::*;
        let mut bench = Bench::new().await;
        bench.attach(1).await;
        // whether 4, 5 and 6 pass
        for (operator, passes) in [
            (None, [true, true, true]),
            (Equality, [false, true, false]),
            (Inequality, [true, false, true]),
            (GreaterThan, [false, false, true]),
            (GreaterThanOrEqual, [false, true, true]),
            (LessThan, [true, false, false]),
            (LessThanOrEqual, [true, true, false]),
        ] {
            bench.notifier.filter_parameters.set(filter(0.0, 0));
            bench.count(0, 100);
            bench.ask(AGENT, (3, 7), 1u16).await.unwrap();
            told(&mut bench.watcher).await;
            let filter = CounterNotifierFilterParameters {
                threshold: 5,
                operator,
                ..filter(0.0, 1)
            };
            bench.notifier.filter_parameters.set(filter);
            for (value, passes) in [4, 5, 6].into_iter().zip(passes) {
                bench.count(0, value);
                if passes {
                    let expected = [(1, 1, value)];
                    assert_eq!(told(&mut bench.watcher).await, expected, "{operator:?}");
                } else {
                    assert!(bench.watcher.is_quiet().await, "{operator:?} {value}");
                }
            }
        }
    });
}

#[test]
fn a_reset_is_told_once_whatever_the_filter() {
    run(async {
        let mut bench = Bench::new().await;
        bench.attach(1).await;
        bench.attach(2).await;
        for delta in [0, 1] {
            bench.notifier.filter_parameters.set(filter(0.0, 0));
            bench.count(0, 7);
            bench.notifier.filter_parameters.set(filter(0.0, delta));
            bench.ask(AGENT, (3, 7), 1u16).await.unwrap();
            assert_eq!(told(&mut bench.watcher).await, [(1, 1, 0)]);
            // even of one that was zero, and of all of them together
            bench.ask(AGENT, (3, 6), ()).await.unwrap();
            assert_eq!(told(&mut bench.watcher).await, [(1, 1, 0), (1, 2, 0)]);
            assert!(bench.watcher.is_quiet().await);
        }
        assert_eq!(bench.ask(AGENT, (3, 7), 3u16).await, OUT_OF_RANGE);
        assert_eq!(bench.ask(AGENT, (3, 7), 0u16).await, OUT_OF_RANGE);
    });
}

#[test]
fn a_notifier_tells_every_period() {
    run(async {
        let mut bench = Bench::new().await;
        let mut other = watch(&bench.device).await;
        bench.attach(1).await;
        bench.attach(2).await;
        bench.count(0, 7);
        let above_five = CounterNotifierFilterParameters {
            threshold: 5,
            operator: RelationalOperator::GreaterThan,
            ..filter(0.5, 0)
        };
        let start = Instant::now();
        bench.ask(NOTIFIER, (3, 3), above_five).await.unwrap();
        for tick in 1..=3 {
            assert_eq!(told(&mut bench.watcher).await, [(1, 1, 7)]);
            assert_eq!(start.elapsed().as_millis(), 500 * tick);
            // once each, however many controllers there are
            assert_eq!(told(&mut other).await, [(1, 1, 7)]);
        }

        // whoever goes, it goes on
        drop(bench.controller);
        for _ in 0..2 {
            assert_eq!(told(&mut bench.watcher).await, [(1, 1, 7)]);
        }
        drop(bench.watcher);
        while start.elapsed() < Duration::from_secs(5) {
            assert_eq!(told(&mut other).await, [(1, 1, 7)]);
        }

        // the device may change it, and even set what a controller cannot
        for (period, milliseconds) in [(0.2, 200), (0.001, 100)] {
            bench.notifier.filter_parameters.set(filter(period, 0));
            told(&mut other).await;
            let last = Instant::now();
            assert_eq!(told(&mut other).await, [(1, 1, 7), (1, 2, 0)]);
            assert_eq!(last.elapsed().as_millis(), milliseconds);
        }
        for period in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            bench.notifier.filter_parameters.set(filter(period, 0));
            sleep(Duration::from_millis(1)).await;
            assert!(other.is_quiet().await, "{period}");
        }
    });
}

#[test]
fn a_periodic_update_is_what_counts_are_counted_from() {
    run(async {
        let mut bench = Bench::new().await;
        bench.attach(1).await;
        bench.count(0, 3);
        bench.notifier.filter_parameters.set(filter(10.0, 5));
        assert_eq!(told(&mut bench.watcher).await, [(1, 1, 3)]);
        bench.count(0, 7);
        assert!(bench.watcher.is_quiet().await);
        bench.count(0, 8);
        assert_eq!(told(&mut bench.watcher).await, [(1, 1, 8)]);
    });
}

#[test]
fn what_cannot_be_is_refused() {
    run(async {
        let mut bench = Bench::new().await;
        for period in [1e11, 0.05, 0.001, -1.0, f32::NAN, f32::INFINITY] {
            let refused = bench.ask(NOTIFIER, (3, 3), filter(period, 0)).await;
            assert_eq!(refused, OUT_OF_RANGE, "{period}");
        }
        for period in [0.0, 0.1, 3600.0, 1e9] {
            let accepted = bench.ask(NOTIFIER, (3, 3), filter(period, 0)).await;
            assert_eq!(accepted, Ok(()), "{period}");
        }
        for (counter, notifier) in [(3u16, NOTIFIER), (1, AGENT), (1, 77)] {
            let refused = bench.ask(AGENT, (3, 4), (counter, notifier)).await;
            assert_eq!(refused, OUT_OF_RANGE);
        }
        // locked by another, a bad period is not what is wrong
        let lock = bench.watcher.call(NOTIFIER, (1, 6), 0, ()).await;
        assert_eq!(lock, Ok(()));
        let locked = bench.ask(NOTIFIER, (3, 3), filter(1e11, 0)).await;
        assert_eq!(locked, Err(Status::Locked));
    });
}

#[test]
fn a_controller_gives_an_agent_its_counters() {
    run(async {
        let mut bench = Bench::new().await;
        const SET: (u16, u16) = (3, 2);
        let mut wanted = counters(&[4]);
        wanted.id = b"another".to_vec();
        wanted.counters[0].notifiers = vec![NOTIFIER, NOTIFIER];
        bench.ask(AGENT, SET, wanted.clone()).await.unwrap();
        // it stays the same set
        let (owner, property): (ONo, PropertyID) =
            Decode::from_bytes(&bench.agent.counter_set.get().id).unwrap();
        assert_eq!((owner, property), (AGENT, PropertyID::new(3, 1)));
        let counter: Counter = bench.controller.call(AGENT, (3, 3), 1, 4u16).await.unwrap();
        assert_eq!(counter.notifiers, [NOTIFIER]);
        bench.notifier.filter_parameters.set(filter(0.0, 1));
        bench.count(0, 1);
        assert_eq!(told(&mut bench.watcher).await, [(1, 4, 1)]);

        let mut stranger = wanted.clone();
        stranger.counters[0].notifiers = vec![AGENT];
        let mut reserved = wanted;
        reserved.counters[0].role = "OCA something".into();
        let most: Vec<u16> = (0..257).collect();
        for refused in [stranger, reserved, counters(&[1, 1]), counters(&most)] {
            assert_eq!(bench.ask(AGENT, SET, refused).await, OUT_OF_RANGE);
        }
        assert_eq!(bench.ask(AGENT, SET, counters(&most[1..])).await, Ok(()));
    });
}

#[test]
fn nobody_is_told_that_a_counter_set_has_changed() {
    run(async {
        let mut bench = Bench::new().await;
        bench.controller.subscribe(AGENT).await;
        bench.controller.subscribe(NOTIFIER).await;
        bench.attach(1).await;
        bench.count(0, 5);
        bench.agent.counter_set.set(counters(&[1]));
        assert!(bench.controller.is_quiet().await);
        // but of a filter, as of any other property
        bench.notifier.filter_parameters.set(filter(0.0, 3));
        let (emitter, value, _): (_, CounterNotifierFilterParameters, _) =
            bench.controller.change().await;
        assert_eq!((emitter, value.count_delta), (NOTIFIER, 3));
    });
}

#[test]
fn an_endpoint_has_counters_as_an_interface_has() {
    run(async {
        let mut bench = Bench::new().await;
        let root = bench.device.root();
        let application = MediaTransportApplication::new("Streams");
        let sets = [(1, counters(&[1])), (2, counters(&[1, 2]))];
        application.endpoint_counter_sets.set(sets.into());
        let application = bench
            .device
            .add_numbered(&root, APPLICATION, application)
            .unwrap();
        let interface = NetworkInterface::new("Interface");
        interface.counter_set.set(counters(&[1]));
        let interface = bench
            .device
            .add_numbered(&root, INTERFACE, interface)
            .unwrap();
        bench.notifier.filter_parameters.set(filter(0.0, 1));

        const ATTACH: (u16, u16) = (3, 37);
        const DETACH: (u16, u16) = (3, 38);
        const RESET: (u16, u16) = (3, 39);
        for (endpoint, counter) in [(1u32, 1u16), (2, 1), (2, 2)] {
            let attached = bench
                .ask(APPLICATION, ATTACH, (endpoint, counter, NOTIFIER))
                .await;
            assert_eq!(attached, Ok(()));
        }
        for (endpoint, counter) in [(0u32, 1u16), (3, 1), (1, 2)] {
            let missing = (endpoint, counter, NOTIFIER);
            assert_eq!(bench.ask(APPLICATION, ATTACH, missing).await, OUT_OF_RANGE);
            assert_eq!(bench.ask(APPLICATION, DETACH, missing).await, OUT_OF_RANGE);
        }
        let count = |endpoint, index: usize, value| {
            let change = PropertyChangeType::ItemChanged;
            application.endpoint_counter_sets.update(change, |sets| {
                sets.get_mut(&endpoint).unwrap().counters[index].value = value
            });
        };
        count(2, 1, 9);
        assert_eq!(told(&mut bench.watcher).await, [(2, 2, 9)]);
        // the one counter, wherever it is, and then all
        bench.ask(APPLICATION, RESET, (0u32, 2u16)).await.unwrap();
        assert_eq!(told(&mut bench.watcher).await, [(2, 2, 0)]);
        bench.ask(APPLICATION, RESET, (0u32, 0u16)).await.unwrap();
        let all = [(1, 1, 0), (2, 1, 0), (2, 2, 0)];
        assert_eq!(told(&mut bench.watcher).await, all);
        let refused = bench.ask(APPLICATION, RESET, (0u32, 3u16)).await;
        assert_eq!(refused, OUT_OF_RANGE);
        let gone = (2u32, 1u16, NOTIFIER);
        bench.ask(APPLICATION, DETACH, gone).await.unwrap();
        count(2, 0, 9);
        assert!(bench.watcher.is_quiet().await);

        // the interface numbers its methods from elsewhere
        let attached = bench.ask(INTERFACE, (2, 22), (1u16, NOTIFIER)).await;
        assert_eq!(attached, Ok(()));
        let change = PropertyChangeType::ItemChanged;
        interface
            .counter_set
            .update(change, |set| set.counters[0].value = 4);
        let own = PropertyID::new(2, 13).property_index as u8;
        assert_eq!(told(&mut bench.watcher).await, [(own, 1, 4)]);
        bench.ask(INTERFACE, (2, 24), ()).await.unwrap();
        assert_eq!(told(&mut bench.watcher).await, [(own, 1, 0)]);
        let detached = bench.ask(INTERFACE, (2, 23), (1u16, NOTIFIER)).await;
        assert_eq!(detached, Ok(()));
    });
}

#[test]
fn objects_come_and_go() {
    run(async {
        let mut bench = Bench::new().await;
        bench.attach(1).await;
        bench.count(0, 50);
        assert!(bench.device.remove(NOTIFIER));

        // another with its number, which the counter still names, counts from now
        let notifier = CounterNotifier::new("Another");
        notifier.filter_parameters.set(filter(0.3, 5));
        let root = bench.device.root();
        bench
            .device
            .add_numbered(&root, NOTIFIER, notifier)
            .unwrap();
        let start = Instant::now();
        let last = bench.controller.call(NOTIFIER, (3, 1), 0, ()).await;
        assert_eq!(last, Ok(Vec::<CounterUpdate>::new()));
        let mut watcher = watch(&bench.device).await;
        bench.count(0, 54);
        assert!(watcher.is_quiet().await);
        bench.count(0, 55);
        assert_eq!(told(&mut watcher).await, [(1, 1, 55)]);
        assert!(start.elapsed() < Duration::from_millis(300));
        // and tells every period, though nobody has set it since
        assert_eq!(told(&mut watcher).await, [(1, 1, 55)]);
        assert!((300..=301).contains(&start.elapsed().as_millis()));

        assert!(bench.device.remove(AGENT));
        sleep(Duration::from_millis(1)).await;
        for _ in 0..5 {
            assert!(watcher.is_quiet().await);
        }
    });
}
