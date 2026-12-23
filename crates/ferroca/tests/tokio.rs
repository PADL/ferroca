//! A device as a controller finds it, over an in-memory stream with tokio's paused clock.

use embedded_io_adapters::tokio_1::FromTokio;
use ferroca::classes::{Block, Gain, Mute, Switch};
use ferroca::net::tokio::TokioClock;
use ferroca::types::*;
use ferroca::wire::{Command, *};
use ferroca::{Config, Device, ServeError, Status};
use std::cell::RefCell;
use std::future::Future;
use std::io::ErrorKind;
use std::rc::Rc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, split};
use tokio::task::{JoinHandle, LocalSet, spawn_local};
use tokio::time::{Instant, sleep, timeout};

type Served = JoinHandle<Result<(), ServeError<ErrorKind>>>;

const GAIN: ONo = 5000;
const MUTE: ONo = 5001;

struct Controller {
    stream: DuplexStream,
    served: Served,
}

/// Takes a message out of a PDU, without its size.
fn message(pdu: &[u8]) -> &[u8] {
    &pdu[14..]
}

impl Controller {
    fn connect(device: &Device) -> Self {
        Self::with_buffer(device, 1 << 16)
    }

    fn with_buffer(device: &Device, len: usize) -> Self {
        let (stream, theirs) = tokio::io::duplex(len);
        let device = device.clone();
        let served = spawn_local(async move {
            let (reader, writer) = split(theirs);
            device
                .serve(
                    FromTokio::new(reader),
                    FromTokio::new(writer),
                    &TokioClock::default(),
                )
                .await
                .map_err(|error| match error {
                    ServeError::Io(error) => ServeError::Io(error.kind()),
                    ServeError::Malformed(error) => ServeError::Malformed(error),
                    ServeError::Unresponsive => ServeError::Unresponsive,
                })
        });
        Self { stream, served }
    }

    async fn send(
        &mut self,
        handle: u32,
        target: ONo,
        method: (u16, u16),
        count: u8,
        parameters: impl Encode,
    ) {
        let data = parameters.to_bytes().unwrap();
        let method = MethodID::new(method.0, method.1);
        let command = Command {
            handle,
            target,
            method,
            parameters: Parameters { count, data: &data },
        };
        self.stream
            .write_all(&command.to_pdu(true).unwrap())
            .await
            .unwrap();
    }

    /// The next PDU's type and the whole of it.
    async fn receive(&mut self) -> (u8, Vec<u8>) {
        let mut pdu = vec![0; HEADER_LEN];
        self.stream.read_exact(&mut pdu).await.unwrap();
        let len = pdu_len(&pdu).unwrap().unwrap();
        pdu.resize(len, 0);
        self.stream
            .read_exact(&mut pdu[HEADER_LEN..])
            .await
            .unwrap();
        (pdu[7], pdu)
    }

    /// The next response: its handle, status, count and parameters.
    async fn response(&mut self) -> (u32, Status, u8, Vec<u8>) {
        let (kind, pdu) = self.receive().await;
        assert_eq!(kind, 3, "not a response: {pdu:?}");
        let mut reader = Reader::new(message(&pdu));
        let (handle, status, count) = Decode::decode(&mut reader).unwrap();
        (handle, status, count, reader.rest().to_vec())
    }

    async fn call<R: Decode>(
        &mut self,
        target: ONo,
        method: (u16, u16),
        count: u8,
        p: impl Encode,
    ) -> Result<R, Status> {
        self.send(7, target, method, count, p).await;
        let (handle, status, _, data) = self.response().await;
        assert_eq!(handle, 7);
        if status == Status::OK {
            Ok(R::from_bytes(&data).unwrap())
        } else {
            Err(status)
        }
    }

    async fn subscribe(&mut self, emitter_ono: ONo) {
        let event = Event {
            emitter_ono,
            event_id: EventID::new(1, 1),
        };
        let parameters = (event, NotificationDeliveryMode::Normal, Vec::<u8>::new());
        self.call::<()>(4, (3, 8), 3, parameters).await.unwrap();
    }

    /// The next property change: whose, and its data.
    async fn change<T: Decode>(&mut self) -> (ONo, T, PropertyChangeType) {
        let (kind, pdu) = self.receive().await;
        assert_eq!(kind, 5, "not a notification: {pdu:?}");
        type Notification<T> = (Event, u8, PropertyID, T, PropertyChangeType);
        let (event, _, _, value, change) = Notification::<T>::from_bytes(message(&pdu)).unwrap();
        (event.emitter_ono, value, change)
    }

    async fn is_quiet(&mut self) -> bool {
        timeout(Duration::from_millis(100), self.stream.read_u8())
            .await
            .is_err()
    }
}

fn device() -> (Device, Rc<Gain>, Rc<Mute>) {
    device_with(Config::default())
}

fn device_with(config: Config) -> (Device, Rc<Gain>, Rc<Mute>) {
    let device = Device::with_config(config);
    let channel = device.add(&device.root(), Block::new("Channel")).unwrap();
    let gain = Gain::new("Gain");
    gain.gain.set_range(-80.0, 10.0);
    let gain = device.add_at(&channel, GAIN, gain).unwrap();
    let mute = device.add_at(&channel, MUTE, Mute::new("Mute")).unwrap();
    (device, gain, mute)
}

/// Runs a test on one thread, with a clock that jumps when all are asleep.
fn run(test: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    LocalSet::new().block_on(&runtime, test);
}

#[test]
fn a_property_is_read_and_set() {
    run(async {
        let (device, gain, _) = device();
        let mut controller = Controller::connect(&device);
        assert_eq!(
            controller.call(GAIN, (4, 1), 0, ()).await,
            Ok((0.0f32, -80.0f32, 10.0f32))
        );
        assert_eq!(controller.call(GAIN, (4, 2), 1, -6.0f32).await, Ok(()));
        assert_eq!(gain.gain.get(), -6.0);
        assert_eq!(
            controller.call(GAIN, (1, 1), 0, ()).await,
            Ok(Gain::CLASS.identification())
        );
        assert_eq!(
            controller.call(GAIN, (1, 5), 0, ()).await,
            Ok("Gain".to_string())
        );
        assert_eq!(controller.call(GAIN, (2, 9), 1, "Vox").await, Ok(()));
        assert_eq!(gain.label.get(), "Vox");
        assert_eq!(controller.call(GAIN, (2, 1), 0, ()).await, Ok(true));
    });
}

#[test]
fn bad_commands_say_why() {
    run(async {
        let (device, gain, _) = device();
        let mut c = Controller::connect(&device);
        assert_eq!(c.call::<()>(9999, (4, 1), 0, ()).await, Err(Status::BadONo));
        assert_eq!(
            c.call::<()>(GAIN, (4, 3), 0, ()).await,
            Err(Status::BadMethod)
        );
        assert_eq!(
            c.call::<()>(GAIN, (5, 1), 0, ()).await,
            Err(Status::BadMethod)
        );
        assert_eq!(
            c.call::<()>(GAIN, (2, 3), 0, ()).await,
            Err(Status::NotImplemented)
        ); // AddPort
        assert_eq!(
            c.call::<()>(GAIN, (4, 2), 0, ()).await,
            Err(Status::ParameterError)
        );
        assert_eq!(
            c.call::<()>(GAIN, (4, 2), 1, 1u8).await,
            Err(Status::ParameterError)
        );
        assert_eq!(
            c.call::<()>(MUTE, (4, 2), 1, 9u8).await,
            Err(Status::BadFormat)
        );
        for out_of_range in [10.5, -81.0, f32::NAN, f32::INFINITY] {
            assert_eq!(
                c.call::<()>(GAIN, (4, 2), 1, out_of_range).await,
                Err(Status::ParameterOutOfRange)
            );
        }
        assert_eq!(gain.gain.get(), 0.0);
    });
}

#[test]
fn a_change_reaches_every_subscriber_but_only_once() {
    run(async {
        let (device, gain, _) = device();
        let (mut a, mut b) = (Controller::connect(&device), Controller::connect(&device));
        a.subscribe(GAIN).await;
        b.subscribe(GAIN).await;
        gain.gain.set(-3.0);
        for controller in [&mut a, &mut b] {
            assert_eq!(
                controller.change().await,
                (GAIN, -3.0f32, PropertyChangeType::CurrentChanged)
            );
        }
        gain.gain.set(-3.0);
        assert!(a.is_quiet().await);
        // the notification comes before the response to the set that caused it
        a.send(1, GAIN, (4, 2), 1, -4.0f32).await;
        assert_eq!(a.change::<f32>().await.1, -4.0);
        assert_eq!(a.response().await.1, Status::OK);
    });
}

#[test]
fn a_property_subscription_is_to_that_property_alone() {
    run(async {
        let (device, gain, _) = device();
        let mut controller = Controller::connect(&device);
        let parameters = (
            GAIN,
            PropertyID::new(4, 1),
            NotificationDeliveryMode::Normal,
            Vec::<u8>::new(),
        );
        controller
            .call::<()>(4, (3, 10), 4, parameters.clone())
            .await
            .unwrap();
        assert_eq!(
            controller
                .call::<()>(4, (3, 10), 4, parameters.clone())
                .await,
            Err(Status::InvalidRequest)
        );
        gain.label.set("not this".into());
        gain.gain.set(1.0);
        assert_eq!(controller.change::<f32>().await.1, 1.0);
        controller
            .call::<()>(4, (3, 11), 4, parameters)
            .await
            .unwrap();
        gain.gain.set(2.0);
        assert!(controller.is_quiet().await);
    });
}

#[test]
fn an_ev1_subscriber_gets_its_context_back() {
    run(async {
        let (device, gain, _) = device();
        let mut controller = Controller::connect(&device);
        let event = Event {
            emitter_ono: GAIN,
            event_id: EventID::new(1, 1),
        };
        let subscriber = Method {
            ono: 77,
            method_id: MethodID::new(1, 1),
        };
        let rest = (NotificationDeliveryMode::Normal, Vec::<u8>::new());
        controller
            .call::<()>(4, (3, 1), 5, (event, subscriber, vec![9u8], rest.clone()))
            .await
            .unwrap();
        let too_long = controller
            .call::<()>(4, (3, 1), 5, (event, subscriber, vec![9u8; 5], rest))
            .await;
        assert_eq!(too_long, Err(Status::ParameterOutOfRange));
        gain.gain.set(1.0);
        let (kind, pdu) = controller.receive().await;
        assert_eq!(kind, 2);
        type Notification = (
            (Method, u8, Vec<u8>, Event),
            (PropertyID, f32, PropertyChangeType),
        );
        let expected = (
            (subscriber, 2, vec![9], event),
            (
                PropertyID::new(4, 1),
                1.0,
                PropertyChangeType::CurrentChanged,
            ),
        );
        assert_eq!(Notification::from_bytes(message(&pdu)).unwrap(), expected);
        controller
            .call::<()>(4, (3, 2), 2, (event, subscriber))
            .await
            .unwrap();
        gain.gain.set(2.0);
        assert!(controller.is_quiet().await);
    });
}

#[test]
fn a_failed_handler_changes_nothing_and_tells_nobody() {
    run(async {
        let (device, gain, _) = device();
        gain.gain
            .on_set(|_| async { Err(Status::ProcessingFailed) });
        let mut controller = Controller::connect(&device);
        controller.subscribe(GAIN).await;
        assert_eq!(
            controller.call::<()>(GAIN, (4, 2), 1, 1.0f32).await,
            Err(Status::ProcessingFailed)
        );
        assert_eq!(gain.gain.get(), 0.0);
        assert!(controller.is_quiet().await);
    });
}

#[test]
fn a_controller_hears_what_the_hardware_made_of_its_value() {
    run(async {
        let (device, gain, _) = device();
        gain.gain.on_set(|_| async { Ok(0.0) });
        let mut controller = Controller::connect(&device);
        controller.subscribe(GAIN).await;
        // it was 0 and is 0 again, but the controller asked for 0.2
        controller.send(1, GAIN, (4, 2), 1, 0.2f32).await;
        assert_eq!(controller.change::<f32>().await.1, 0.0);
        assert_eq!(controller.response().await.1, Status::OK);
    });
}

#[test]
fn a_getter_can_ask_the_hardware() {
    run(async {
        let (device, gain, _) = device();
        gain.gain.on_get(|| async {
            sleep(Duration::from_millis(5)).await;
            Ok(-12.0)
        });
        let mut controller = Controller::connect(&device);
        assert_eq!(
            controller.call(GAIN, (4, 1), 0, ()).await,
            Ok((-12.0f32, -80.0f32, 10.0f32))
        );
    });
}

#[test]
fn a_slow_object_holds_up_only_itself() {
    run(async {
        let (device, gain, _) = device();
        let order = Rc::new(RefCell::new(Vec::new()));
        let log = order.clone();
        gain.gain.on_set(move |db| {
            let log = log.clone();
            async move {
                // the first is the slowest, so would finish last if they were not queued
                sleep(Duration::from_millis(if db == 1.0 { 500 } else { 10 })).await;
                log.borrow_mut().push(db);
                Ok(db)
            }
        });
        let mut controller = Controller::connect(&device);
        controller.send(1, GAIN, (4, 2), 1, 1.0f32).await;
        controller.send(2, GAIN, (4, 2), 1, 2.0f32).await;
        controller.send(3, MUTE, (4, 1), 0, ()).await;
        let start = Instant::now();
        assert_eq!(controller.response().await.0, 3);
        assert!(start.elapsed() < Duration::from_millis(100));
        assert_eq!(controller.response().await.0, 1);
        assert_eq!(controller.response().await.0, 2);
        assert_eq!(*order.borrow(), [1.0, 2.0]);
    });
}

#[test]
fn a_hung_handler_is_given_up_on() {
    run(async {
        let (device, gain, _) = device();
        gain.gain
            .on_set(|_| std::future::pending::<Result<f32, Status>>());
        let mut controller = Controller::connect(&device);
        assert_eq!(
            controller.call::<()>(GAIN, (4, 2), 1, 1.0f32).await,
            Err(Status::DeviceError)
        );
        // and the object is not left stuck
        assert!(
            controller
                .call::<(f32, f32, f32)>(GAIN, (4, 1), 0, ())
                .await
                .is_ok()
        );
    });
}

#[test]
fn a_command_is_finished_though_its_controller_has_gone() {
    run(async {
        let (device, gain, _) = device();
        gain.gain.on_set(|db| async move {
            sleep(Duration::from_secs(1)).await;
            Ok(db)
        });
        let mut controller = Controller::connect(&device);
        controller.send(1, GAIN, (4, 2), 1, 5.0f32).await;
        let Controller { stream, served } = controller;
        drop(stream);
        served.await.unwrap().unwrap();
        assert_eq!(gain.gain.get(), 5.0);
    });
}

#[test]
fn a_lock_keeps_others_out_until_its_holder_goes() {
    run(async {
        let (device, gain, _) = device();
        let (mut a, mut b) = (Controller::connect(&device), Controller::connect(&device));
        a.call::<()>(GAIN, (1, 6), 0, ()).await.unwrap(); // no write
        assert_eq!(
            b.call::<()>(GAIN, (4, 2), 1, 1.0f32).await,
            Err(Status::Locked)
        );
        assert!(b.call::<(f32, f32, f32)>(GAIN, (4, 1), 0, ()).await.is_ok());
        a.call::<()>(GAIN, (1, 3), 0, ()).await.unwrap(); // nor read
        assert_eq!(b.call::<()>(GAIN, (4, 1), 0, ()).await, Err(Status::Locked));
        assert_eq!(b.call::<()>(GAIN, (1, 4), 0, ()).await, Err(Status::Locked));
        assert_eq!(
            b.call(GAIN, (1, 7), 0, ()).await,
            Ok(LockState::LockNoReadWrite)
        );
        a.call::<()>(GAIN, (4, 2), 1, 1.0f32).await.unwrap();
        drop(a.stream);
        a.served.await.unwrap().unwrap();
        assert_eq!(gain.lock_state(), LockState::NoLock);
        assert_eq!(
            b.call::<()>(GAIN, (1, 4), 0, ()).await,
            Err(Status::InvalidRequest)
        );
        // locking the device manager locks everything
        b.call::<()>(1, (1, 6), 0, ()).await.unwrap();
        let mut c = Controller::connect(&device);
        assert_eq!(
            c.call::<()>(GAIN, (4, 2), 1, 2.0f32).await,
            Err(Status::Locked)
        );
    });
}

#[test]
fn heartbeats_are_kept_up_and_expected() {
    run(async {
        let (device, _, _) = device();
        let mut controller = Controller::connect(&device);
        controller
            .stream
            .write_all(&encode_keep_alive(Duration::from_secs(1)).unwrap())
            .await
            .unwrap();
        let start = Instant::now();
        assert_eq!(controller.receive().await.0, 4);
        assert!(start.elapsed() <= Duration::from_millis(1100));
        let result = controller.served.await.unwrap();
        assert_eq!(result, Err(ServeError::Unresponsive));
        assert!(
            (2900..3200).contains(&start.elapsed().as_millis()),
            "{:?}",
            start.elapsed()
        );
    });
}

#[test]
fn a_controller_that_reads_nothing_is_let_go_and_harms_no_other() {
    run(async {
        let (device, gain, _) = device_with(Config {
            max_backlog: 1000,
            ..Config::default()
        });
        let mut stalled = Controller::with_buffer(&device, 64);
        let mut other = Controller::connect(&device);
        stalled.subscribe(GAIN).await;
        other.subscribe(GAIN).await;
        for step in 1..100 {
            gain.gain.set(-(step as f32) / 2.0);
            assert_eq!(other.change::<f32>().await.1, -(step as f32) / 2.0);
        }
        assert_eq!(stalled.served.await.unwrap(), Err(ServeError::Unresponsive));
    });
}

#[test]
fn what_is_not_ocp1_ends_the_connection() {
    run(async {
        let (device, _, _) = device_with(Config {
            max_pdu_len: 1000,
            ..Config::default()
        });
        for bad in [
            &b"GET / HTTP/1.1\r\n\r\n"[..],
            &[0x3b, 0, 1, 0, 1, 0, 0, 1, 0, 1],
        ] {
            let mut controller = Controller::connect(&device);
            controller.stream.write_all(bad).await.unwrap();
            assert!(matches!(
                controller.served.await.unwrap(),
                Err(ServeError::Malformed(_))
            ));
        }
    });
}

#[test]
fn a_pdu_may_come_in_pieces_or_with_others() {
    run(async {
        let (device, _, _) = device();
        let mut controller = Controller::connect(&device);
        let command = Command {
            handle: 1,
            target: GAIN,
            method: MethodID::new(1, 5),
            parameters: Parameters::default(),
        };
        let pdu = command.to_pdu(true).unwrap();
        for byte in &pdu {
            controller.stream.write_all(&[*byte]).await.unwrap();
            sleep(Duration::from_millis(1)).await;
        }
        controller.response().await;
        controller.stream.write_all(&pdu.repeat(50)).await.unwrap();
        for _ in 0..50 {
            controller.response().await;
        }
    });
}

#[test]
fn the_tree_is_found_by_path_and_role() {
    run(async {
        let (device, _, _) = device();
        let mut c = Controller::connect(&device);
        let channel = device.root().action_objects.get()[0].ono;
        let path: (Vec<String>, Vec<ONo>) = c.call(GAIN, (2, 13), 0, ()).await.unwrap();
        assert_eq!(
            path,
            (vec!["Channel".into(), "Gain".into()], vec![channel, GAIN])
        );
        let members: Vec<BlockMember> = c.call(100, (3, 6), 0, ()).await.unwrap();
        let found: Vec<_> = members
            .iter()
            .map(|m| {
                (
                    m.member_object_identification.ono,
                    m.container_object_number,
                )
            })
            .collect();
        assert_eq!(found, [(channel, 100), (GAIN, channel), (MUTE, channel)]);

        let flags =
            ActionObjectSearchResultFlags::ONO | ActionObjectSearchResultFlags::CONTAINER_PATH;
        let query = (
            "GA",
            StringComparisonType::SubstringCaseInsensitive,
            Gain::CLASS.id.clone(),
            flags,
        );
        // a result has only the fields that were asked for
        let results: Vec<(ONo, Vec<ONo>)> = c.call(100, (3, 18), 4, query.clone()).await.unwrap();
        assert_eq!(results, [(GAIN, vec![channel])]);
        let nearby: Vec<(ONo, Vec<ONo>)> = c.call(100, (3, 17), 4, query).await.unwrap();
        assert!(nearby.is_empty());
        let by_path = (
            vec!["Channel".to_string(), "Mute".into()],
            ActionObjectSearchResultFlags::ROLE,
        );
        let results: Vec<String> = c.call(100, (3, 20), 2, by_path).await.unwrap();
        assert_eq!(results, ["Mute"]);
    });
}

#[test]
fn objects_come_and_go() {
    run(async {
        let (device, gain, _) = device();
        let mut c = Controller::connect(&device);
        c.subscribe(100).await;
        c.subscribe(GAIN).await;
        let switch = Switch::new("Source");
        switch.position_names.set(vec!["A".into(), "B".into()]);
        let switch = device.add(&device.root(), switch).unwrap();
        let (_, objects, change) = c.change::<Vec<ObjectIdentification>>().await;
        assert_eq!((objects.len(), change), (2, PropertyChangeType::ItemAdded));
        assert_eq!(
            c.call(switch.ono(), (4, 3), 1, 1u16).await,
            Ok("B".to_string())
        );
        assert_eq!(
            c.call::<()>(switch.ono(), (4, 3), 1, 2u16).await,
            Err(Status::ParameterOutOfRange)
        );

        assert!(device.remove(GAIN) && !device.remove(GAIN) && !device.remove(100));
        let (kind, pdu) = c.receive().await;
        assert_eq!((kind, message(&pdu)[8]), (5, 1)); // the subscription is over
        gain.gain.set(9.0);
        assert_eq!(c.call::<()>(GAIN, (1, 1), 0, ()).await, Err(Status::BadONo));
        assert_eq!(
            device
                .add_at(&device.root(), MUTE, Gain::new("x"))
                .unwrap_err(),
            ferroca::AddError::NumberInUse(MUTE)
        );
    });
}

#[test]
fn notifications_can_be_held_back() {
    run(async {
        let (device, gain, _) = device();
        let mut c = Controller::connect(&device);
        c.subscribe(GAIN).await;
        let event = Event {
            emitter_ono: 4,
            event_id: EventID::new(3, 2),
        };
        c.call::<()>(
            4,
            (3, 8),
            3,
            (event, NotificationDeliveryMode::Normal, Vec::<u8>::new()),
        )
        .await
        .unwrap();
        c.call::<()>(4, (3, 3), 0, ()).await.unwrap();
        gain.gain.set(1.0);
        assert!(c.is_quiet().await);
        c.send(1, 4, (3, 4), 0, ()).await;
        let (_, pdu) = c.receive().await;
        let (found, _, changed) = <(Event, u8, Vec<ONo>)>::from_bytes(message(&pdu)).unwrap();
        assert_eq!(found, event);
        assert!(changed.contains(&GAIN), "{changed:?}");
        assert_eq!(c.response().await.1, Status::OK);
    });
}
