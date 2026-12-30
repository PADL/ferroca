//! AES70-21's connection management, with streams that only say what they were asked.

mod common;

use common::{Controller, run};
use ferroca::aes67::*;
use ferroca::classes::CounterNotifier;
use ferroca::types::*;
use ferroca::wire::{Decode, Encode};
use ferroca::{Device, Status};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::rc::Rc;
use std::time::Duration;

const INTERFACE: ONo = 4096;
const APPLICATION: ONo = 4097;
const REGISTRY: ONo = 4098;
const TIME_SOURCE: ONo = 4099;
const MEDIA_CLOCK: ONo = 4100;
const INPUT: u32 = 1;
const OUTPUT: u32 = 1001;

const SDP: &str = "v=0\r\no=- 1 1 IN IP4 192.0.2.1\r\ns=Desk\r\nt=0 0\r\n\
    m=audio 5004 RTP/AVP 96\r\nc=IN IP4 239.1.2.3/32\r\na=rtpmap:96 L24/48000/2\r\n";
/// What the output says it sends, once it is connected.
const OURS: &str = "v=0\r\ns=Ours\r\nm=audio 5004 RTP/AVP 96\r\n";

/// What the fake is told to do wrong, and what it was asked.
#[derive(Default)]
struct Asked {
    calls: RefCell<Vec<String>>,
    /// The last that it was given.
    sdp: RefCell<String>,
    /// The method, by its first word here, that is to fail.
    failing: Cell<Option<(&'static str, Status)>>,
}

impl Asked {
    fn take(&self) -> Vec<String> {
        self.calls.take()
    }
}

struct Fake(Rc<Asked>);

impl Fake {
    fn ask(&self, call: String) -> Result<(), Status> {
        let failing = self.0.failing.get();
        let failing = failing.filter(|(method, _)| call.starts_with(method));
        self.0.calls.borrow_mut().push(call);
        failing.map_or(Ok(()), |(_, status)| Err(status))
    }
}

impl Streams for Fake {
    async fn configure(&self, endpoint: Endpoint, sdp: &str) -> Result<Flow, Status> {
        *self.0.sdp.borrow_mut() = sdp.into();
        self.ask(format!("configure {endpoint:?}"))?;
        Ok(flow([239, 1, 2, 3]))
    }

    async fn clear(&self, endpoint: Endpoint) -> Result<(), Status> {
        self.ask(format!("clear {endpoint:?}"))
    }

    async fn connect(&self, endpoint: Endpoint) -> Result<Option<String>, Status> {
        self.ask(format!("connect {endpoint:?}"))?;
        Ok(matches!(endpoint, Endpoint::Output(_)).then(|| OURS.into()))
    }

    async fn set_started(&self, endpoint: Endpoint, started: bool) -> Result<(), Status> {
        self.ask(format!("set_started {endpoint:?} {started}"))
    }

    async fn disconnect(&self, endpoint: Endpoint) -> Result<(), Status> {
        self.ask(format!("disconnect {endpoint:?}"))
    }

    async fn map_channels(&self, input: u16, sources: &[Option<u16>]) -> Result<(), Status> {
        self.ask(format!("map {input} {sources:?}"))
    }

    async fn set_presentation_time_offset(&self, input: u16, offset: f32) -> Result<(), Status> {
        self.ask(format!("offset {input} {offset}"))
    }
}

fn flow(destination: [u8; 4]) -> Flow {
    Flow {
        mode: l24(48000.0, 2, 125e-6),
        source: Ipv4Addr::UNSPECIFIED,
        source_port: 0,
        destination: destination.into(),
        destination_port: 5004,
        time_to_live: 32,
        payload_type: 96,
        timestamp_offset: 7,
    }
}

fn device() -> (Device, Endpoints, Rc<Asked>) {
    let device = Device::new();
    let stream = |name: &str| Stream {
        name: name.into(),
        mode: l24(48000.0, 2, 1e-3),
    };
    let description = Description {
        name: "Box".into(),
        interface: "eth0".into(),
        inputs: vec![stream("In 1"), stream("In 2")],
        outputs: vec![stream("Out")],
        transmission_capabilities: TransmissionCapabilities::MULTICAST,
        presentation_time_offset: 5e-3,
        ..Default::default()
    };
    let endpoints = Endpoints::add(&device, &device.root(), INTERFACE, description).unwrap();
    let asked = Rc::new(Asked::default());
    endpoints.control(Fake(asked.clone()));
    (device, endpoints, asked)
}

type Configure<'a> = (u32, &'a str, MediaIDType, &'a str);

async fn configure(controller: &mut Controller, id: u32, sdp: &str) -> Result<(), Status> {
    let parameters: Configure<'_> = (id, sdp, MediaIDType::None, "");
    controller.call(APPLICATION, (4, 5), 4, parameters).await
}

async fn apply(
    controller: &mut Controller,
    id: u32,
    command: MediaStreamEndpointCommand,
) -> Result<(), Status> {
    controller
        .call(APPLICATION, (3, 27), 2, (id, command))
        .await
}

async fn state(controller: &mut Controller, id: u32) -> (MediaStreamEndpointState, u16) {
    let status: MediaStreamEndpointStatus =
        controller.call(APPLICATION, (3, 24), 1, id).await.unwrap();
    (status.state, status.error_code)
}

async fn endpoint(controller: &mut Controller, id: u32) -> (MediaStreamEndpoint, EndpointData) {
    let endpoint: MediaStreamEndpoint = controller.call(APPLICATION, (3, 22), 1, id).await.unwrap();
    let data = EndpointData::from_bytes(&endpoint.adaptation_data).unwrap();
    (endpoint, data)
}

use MediaStreamEndpointCommand as Command;
use MediaStreamEndpointState::*;

#[test]
fn the_streams_are_described() {
    run(async {
        let (device, _, _) = device();
        let mut controller = Controller::connect(&device);
        let application = device.object(APPLICATION).unwrap();
        assert_eq!(
            application.class().id.to_string(),
            "1.7.1.65535.0.2910.2100"
        );
        assert_eq!(application.class().version, 3);
        assert_eq!(StreamEndpointRegistry::CLASS.version, 3);
        let adaptation: String = controller.call(APPLICATION, (2, 7), 0, ()).await.unwrap();
        assert_eq!(adaptation, ADAPTATION);
        let interface: String = controller.call(INTERFACE, (2, 13), 0, ()).await.unwrap();
        assert_eq!(interface, "OcaIP4");

        let (input, data) = endpoint(&mut controller, 2).await;
        assert_eq!(input.user_label, "In 2");
        assert_eq!(input.id_external, b"In 2");
        assert_eq!(input.current_stream_mode.encoding_type, "audio/L24");
        assert_eq!(data.presentation_time_offset, 5e-3);
        assert_eq!(
            data.transmission_capabilities,
            TransmissionCapabilities::MULTICAST
        );
        assert_eq!(data.active_sdp, "");
        assert_eq!(state(&mut controller, 2).await, (NotReady, 0));

        type Offsets = (Interval<f32>, Vec<f32>);
        let mode = input.current_stream_mode;
        let (range, list): Offsets = controller
            .call(APPLICATION, (4, 2), 2, (INPUT, &mode))
            .await
            .unwrap();
        assert_eq!((range.min, range.max, list), (5e-3, 5e-3, vec![5e-3]));
        let missing: Result<Offsets, _> =
            controller.call(APPLICATION, (4, 2), 2, (3u32, &mode)).await;
        assert_eq!(missing.unwrap_err(), Status::ParameterOutOfRange);
        let registry: ONo = controller.call(APPLICATION, (4, 3), 0, ()).await.unwrap();
        assert_eq!(registry, 0);
        let refused: Result<(), _> = controller.call(APPLICATION, (4, 4), 1, 9u32).await;
        assert_eq!(refused, Err(Status::NotImplemented));
    });
}

#[test]
fn the_adaptation_data_is_laid_out_as_others_have_it() {
    let data = EndpointData {
        ip_parameters: vec![IPParameters {
            network_assignment_id: 1,
            destination_address: "239.1.2.3".into(),
            time_to_live: 32,
            destination_port: 5004,
            dscp: -1,
            cos: -1,
            ..Default::default()
        }],
        payload_type: 96,
        presentation_time_offset: 1.0,
        active_sdp: "v=0".into(),
        media_id_type: MediaIDType::Mid,
        media_id: "a".into(),
        ..Default::default()
    };
    let expected: Vec<&[u8]> = vec![
        &[0, 1],             // one network
        &[0, 1],             // its assignment
        &[0, 0],             // source address
        b"\0\x09239.1.2.3",  // destination address
        &[32],               // time to live
        &[0, 0, 0x13, 0x8c], // ports
        &[0xff, 0xff],       // DSCP and COS
        &[96],               // payload type
        &[0, 0, 0, 0],       // timestamp offset
        &[0, 0, 0, 0],       // skew
        &[0, 0],             // remote name
        &[0, 0],             // remote control
        &[0, 0],             // capabilities
        &[0x3f, 0x80, 0, 0], // presentation time offset
        &[0, 0],             // media information
        b"\0\x03v=0",
        &[3],
        b"\0\x01a",
    ];
    assert_eq!(data.to_bytes().unwrap(), expected.concat());
}

#[test]
fn an_input_is_configured_connected_and_started() {
    run(async {
        let (device, _, asked) = device();
        let mut controller = Controller::connect(&device);
        configure(&mut controller, INPUT, SDP).await.unwrap();
        assert_eq!(asked.take(), ["configure Input(0)"]);
        assert_eq!(state(&mut controller, INPUT).await, (Ready, 0));
        let (input, data) = endpoint(&mut controller, INPUT).await;
        assert_eq!(input.current_stream_mode.packet_time, 125e-6);
        assert_eq!(input.stream_cast_mode, MediaStreamCastMode::Multicast);
        assert_eq!(data.active_sdp, SDP);
        assert_eq!((data.payload_type, data.rtp_timestamp_offset), (96, 7));
        let network = &data.ip_parameters[0];
        assert_eq!(network.destination_address, "239.1.2.3");
        assert_eq!(
            (network.destination_port, network.source_address.as_str()),
            (5004, "")
        );
        // what is not to do with the stream stays
        assert_eq!(data.presentation_time_offset, 5e-3);

        for (command, expected, calls) in [
            (Command::SetReady, Ready, vec![]),
            (Command::Connect, Connected, vec!["connect Input(0)"]),
            (Command::Connect, Connected, vec![]),
            (Command::Start, Running, vec!["set_started Input(0) true"]),
            (Command::Start, Running, vec![]),
            (Command::ConnectAndStart, Running, vec![]),
            (Command::Connect, Running, vec![]),
            (Command::Stop, Connected, vec!["set_started Input(0) false"]),
            (Command::Stop, Connected, vec![]),
            (
                Command::ConnectAndStart,
                Running,
                vec!["set_started Input(0) true"],
            ),
            (Command::Disconnect, Ready, vec!["disconnect Input(0)"]),
            (Command::Disconnect, Ready, vec![]),
            (Command::Stop, Ready, vec![]),
            (
                Command::ConnectAndStart,
                Running,
                vec!["connect Input(0)", "set_started Input(0) true"],
            ),
            (
                Command::StopAndDisconnect,
                Ready,
                vec!["disconnect Input(0)"],
            ),
            (Command::Connect, Connected, vec!["connect Input(0)"]),
            (Command::SetReady, Ready, vec!["disconnect Input(0)"]),
            (Command::None, Ready, vec![]),
        ] {
            assert_eq!(
                apply(&mut controller, INPUT, command).await,
                Ok(()),
                "{command:?}"
            );
            assert_eq!(
                state(&mut controller, INPUT).await,
                (expected, 0),
                "{command:?}"
            );
            assert_eq!(asked.take(), calls, "{command:?}");
        }
        // its SDP is still there to connect to again
        assert_eq!(endpoint(&mut controller, INPUT).await.1.active_sdp, SDP);

        configure(&mut controller, INPUT, "").await.unwrap();
        assert_eq!(asked.take(), ["clear Input(0)"]);
        assert_eq!(state(&mut controller, INPUT).await, (NotReady, 0));
        let (_, data) = endpoint(&mut controller, INPUT).await;
        assert_eq!(
            (data.active_sdp.as_str(), data.ip_parameters.len()),
            ("", 0)
        );
        // the other input has nothing to do with it
        assert_eq!(state(&mut controller, 2).await, (NotReady, 0));
    });
}

#[test]
fn an_output_has_an_sdp_while_it_is_connected() {
    run(async {
        let (device, endpoints, asked) = device();
        let mut controller = Controller::connect(&device);
        endpoints.set_flow(Endpoint::Output(0), Some(flow([192, 0, 2, 9])));
        assert_eq!(state(&mut controller, OUTPUT).await, (Ready, 0));
        let (output, data) = endpoint(&mut controller, OUTPUT).await;
        assert_eq!(output.stream_cast_mode, MediaStreamCastMode::Unicast);
        assert_eq!(data.active_sdp, "");

        apply(&mut controller, OUTPUT, Command::Connect)
            .await
            .unwrap();
        assert_eq!(asked.take(), ["connect Output(0)"]);
        assert_eq!(endpoint(&mut controller, OUTPUT).await.1.active_sdp, OURS);
        apply(&mut controller, OUTPUT, Command::Disconnect)
            .await
            .unwrap();
        let (_, data) = endpoint(&mut controller, OUTPUT).await;
        assert_eq!(data.active_sdp, "");
        assert_eq!(data.ip_parameters[0].destination_address, "192.0.2.9");
    });
}

#[test]
fn what_cannot_be_done_is_refused_and_changes_nothing() {
    run(async {
        let (device, endpoints, asked) = device();
        let mut controller = Controller::connect(&device);
        for command in [
            Command::SetReady,
            Command::Connect,
            Command::Start,
            Command::ConnectAndStart,
            Command::Stop,
            Command::Disconnect,
        ] {
            let result = apply(&mut controller, INPUT, command).await;
            assert_eq!(
                result,
                Err(Status::InvalidRequest),
                "{command:?} when not ready"
            );
        }
        let missing = Err(Status::ParameterOutOfRange);
        for id in [0, 3, 1000, 1002] {
            assert_eq!(configure(&mut controller, id, SDP).await, missing);
            assert_eq!(apply(&mut controller, id, Command::Connect).await, missing);
        }
        assert!(asked.take().is_empty());

        configure(&mut controller, INPUT, SDP).await.unwrap();
        let result = apply(&mut controller, INPUT, Command::Start).await;
        assert_eq!(result, Err(Status::InvalidRequest), "not connected");

        // by the device, having got half way
        asked.take();
        asked
            .failing
            .set(Some(("set_started", Status::ProcessingFailed)));
        let result = apply(&mut controller, INPUT, Command::ConnectAndStart).await;
        assert_eq!(result, Err(Status::ProcessingFailed));
        assert_eq!(state(&mut controller, INPUT).await, (Ready, 0));
        assert_eq!(asked.take().last().unwrap(), "disconnect Input(0)");

        asked.failing.set(None);
        apply(&mut controller, INPUT, Command::ConnectAndStart)
            .await
            .unwrap();
        asked.take();
        let before = endpoint(&mut controller, INPUT).await;
        for (sdp, status) in [
            ("What?", Status::BadFormat),
            ("v=0\r\ns=-\r\n", Status::BadFormat),
        ] {
            assert_eq!(configure(&mut controller, INPUT, sdp).await, Err(status));
        }
        assert!(asked.take().is_empty());
        asked
            .failing
            .set(Some(("configure", Status::ParameterError)));
        let result = configure(&mut controller, INPUT, SDP).await;
        assert_eq!(result, Err(Status::ParameterError));
        assert_eq!(endpoint(&mut controller, INPUT).await, before);
        assert_eq!(state(&mut controller, INPUT).await, (Running, 0));

        // and if it cannot disconnect, it has not
        asked
            .failing
            .set(Some(("disconnect", Status::ProcessingFailed)));
        let result = apply(&mut controller, INPUT, Command::Disconnect).await;
        assert_eq!(result, Err(Status::ProcessingFailed));
        assert_eq!(state(&mut controller, INPUT).await, (Running, 0));

        // a new stream has to be started too
        asked.failing.set(None);
        configure(&mut controller, INPUT, SDP).await.unwrap();
        assert_eq!(state(&mut controller, INPUT).await, (Ready, 0));

        endpoints.halt(Endpoint::Input(0), 5);
        assert_eq!(state(&mut controller, INPUT).await, (ErrorHalt, 5));
        let result = apply(&mut controller, INPUT, Command::ConnectAndStart).await;
        assert_eq!(result, Err(Status::InvalidRequest));
        apply(&mut controller, INPUT, Command::SetReady)
            .await
            .unwrap();
        assert_eq!(state(&mut controller, INPUT).await, (Ready, 0));
    });
}

#[test]
fn a_stream_is_picked_out_of_several() {
    let session = "v=0\r\no=- 1 1 IN IP4 192.0.2.1\r\ns=Two\r\nc=IN IP4 239.1.2.3/32\r\nt=0 0\r\n";
    let first = "m=audio 5004 RTP/AVP 96\r\na=mid:p\r\na=label:left\r\n";
    let second =
        "m=audio 5006/1 RTP/AVP 97\r\nc=IN IP4 239.1.2.4/32\r\na=mid:s\r\na=label:left\r\n";
    let several = format!("{session}a=group:DUP p s\r\n{first}{second}");
    run(async {
        let (device, _, asked) = device();
        let mut controller = Controller::connect(&device);
        let error = Err(Status::ParameterError);
        for (kind, id, expected) in [
            (MediaIDType::None, "", error),
            (MediaIDType::Ordinal, "1", Ok(0)),
            (MediaIDType::Ordinal, "2", Ok(1)),
            (MediaIDType::Ordinal, "02", Ok(1)),
            (MediaIDType::Ordinal, "0", error),
            (MediaIDType::Ordinal, "3", error),
            (MediaIDType::Ordinal, "two", error),
            (MediaIDType::Mid, "s", Ok(1)),
            (MediaIDType::Mid, "x", error),
            (MediaIDType::Label, "left", error), // there are two
            (MediaIDType::PortNo, "5006", Ok(1)),
            (MediaIDType::PortNo, "", error),
            (MediaIDType::TransportAddress4, "239.1.2.3:5004", Ok(0)),
            (MediaIDType::TransportAddress4, "239.1.2.4:5006", Ok(1)),
            (MediaIDType::TransportAddress4, "239.1.2.3:5006", error),
            (MediaIDType::TransportAddress4, "239.1.2.3", error),
            (MediaIDType::TransportAddress6, "[ff02::1]:5004", error),
        ] {
            // some have only line feeds
            for end in ["\r\n", "\n"] {
                let sdp = several.replace("\r\n", end);
                let parameters: Configure<'_> = (INPUT, &sdp, kind, id);
                let result: Result<(), _> =
                    controller.call(APPLICATION, (4, 5), 4, parameters).await;
                assert_eq!(result, expected.map(|_| ()), "{kind:?} {id}");
                let chosen = expected.map(|index: usize| {
                    format!("{session}{}", [first, second][index]).replace("\r\n", end)
                });
                assert_eq!(asked.sdp.take(), chosen.unwrap_or_default());
            }
        }
        let (_, data) = endpoint(&mut controller, INPUT).await;
        assert_eq!(data.active_sdp, several.replace('\r', ""), "all of it");
        let chosen = (data.media_id_type, data.media_id.as_str());
        assert_eq!(chosen, (MediaIDType::TransportAddress4, "239.1.2.4:5006"));
    });
}

#[test]
fn controllers_are_told_what_becomes_of_a_stream() {
    run(async {
        let (device, endpoints, _) = device();
        let mut controller = Controller::connect(&device);
        let mut other = Controller::connect(&device);
        controller.subscribe(APPLICATION).await;
        type Statuses = BTreeMap<u32, MediaStreamEndpointStatus>;

        configure(&mut other, INPUT, SDP).await.unwrap();
        let (_, all, change) = controller.change::<Vec<MediaStreamEndpoint>>().await;
        assert_eq!(change, PropertyChangeType::ItemChanged);
        let data = EndpointData::from_bytes(&all[0].adaptation_data).unwrap();
        assert_eq!(data.active_sdp, SDP);
        let (_, statuses, _) = controller.change::<Statuses>().await;
        assert_eq!(statuses[&INPUT].state, Ready);

        // both steps at once are told of once
        apply(&mut other, INPUT, Command::ConnectAndStart)
            .await
            .unwrap();
        let (_, statuses, _) = controller.change::<Statuses>().await;
        assert_eq!(statuses[&INPUT].state, Running);
        assert!(controller.is_quiet().await);

        endpoints.set_error(Endpoint::Input(0), 3);
        endpoints.set_error(Endpoint::Input(0), 3);
        let (_, statuses, _) = controller.change::<Statuses>().await;
        let status = &statuses[&INPUT];
        assert_eq!((status.state, status.error_code), (Running, 3));
        assert!(controller.is_quiet().await);
        endpoints.set_error(Endpoint::Input(0), 0);
        let (_, statuses, _) = controller.change::<Statuses>().await;
        assert_eq!(statuses[&INPUT].error_code, 0);

        // nor of what an endpoint counts, nor one that there is not
        endpoints.set_counters(Endpoint::Input(0), &[(input_counter::FRAMES_RX, 5)]);
        endpoints.set_error(Endpoint::Input(9), 1);
        endpoints.halt(Endpoint::Output(9), 1);
        assert!(controller.is_quiet().await);
    });
}

#[test]
fn counters_are_reset() {
    run(async {
        let (device, endpoints, _) = device();
        let mut controller = Controller::connect(&device);
        let count = |frames| {
            let counts = [
                (input_counter::FRAMES_RX, frames),
                (input_counter::LATE_TIMESTAMP, 2),
            ];
            endpoints.set_counters(Endpoint::Input(0), &counts);
        };
        count(100);
        endpoints.set_counters(Endpoint::Output(0), &[(output_counter::FRAMES_TX, 50)]);
        endpoints.set_counters(Endpoint::Output(9), &[(output_counter::FRAMES_TX, 50)]);

        async fn read(controller: &mut Controller) -> [u64; 3] {
            let sets: BTreeMap<u32, CounterSet> =
                controller.call(APPLICATION, (3, 34), 0, ()).await.unwrap();
            assert_eq!(sets.keys().copied().collect::<Vec<_>>(), [INPUT, OUTPUT]);
            let owner = CounterSetOwner::from_bytes(&sets[&OUTPUT].id).unwrap();
            assert_eq!((owner.owner_ono, owner.endpoint_id), (APPLICATION, OUTPUT));
            assert_eq!(owner.property_id, PropertyID::new(3, 12));
            let of = |id, index: usize| sets[&id].counters[index].value;
            [of(INPUT, 0), of(INPUT, 1), of(OUTPUT, 0)]
        }
        async fn reset(controller: &mut Controller, endpoint: u32, id: u16) -> Result<(), Status> {
            controller
                .call(APPLICATION, (3, 39), 2, (endpoint, id))
                .await
        }
        assert_eq!(read(&mut controller).await, [100, 2, 50]);
        let counter: Counter = controller
            .call(APPLICATION, (3, 36), 2, (INPUT, 12u16))
            .await
            .unwrap();
        assert_eq!((counter.role.as_str(), counter.value), ("Frames Rx", 100));

        reset(&mut controller, INPUT, 12).await.unwrap();
        assert_eq!(read(&mut controller).await, [0, 2, 50]);
        count(130);
        assert_eq!(read(&mut controller).await, [30, 2, 50]);
        reset(&mut controller, INPUT, 0).await.unwrap();
        count(131);
        assert_eq!(read(&mut controller).await, [1, 0, 50]);
        // of whichever endpoints have it
        reset(&mut controller, 0, 5).await.unwrap();
        assert_eq!(read(&mut controller).await, [1, 0, 0]);
        reset(&mut controller, 0, 0).await.unwrap();
        assert_eq!(read(&mut controller).await, [0, 0, 0]);

        let missing = Err(Status::ParameterOutOfRange);
        for (endpoint, id) in [(INPUT, 5), (0, 9), (2, 0), (7, 0)] {
            assert_eq!(reset(&mut controller, endpoint, id).await, missing);
        }
    });
}

#[test]
fn a_notifier_stays_attached_as_an_endpoint_counts() {
    run(async {
        let (device, endpoints, _) = device();
        const NOTIFIER: ONo = 5000;
        let notifier = CounterNotifier::new("Notifier");
        let notifier = device
            .add_numbered(&device.root(), NOTIFIER, notifier)
            .unwrap();
        let mut controller = Controller::connect(&device);
        let count = |lost| {
            let counts = [
                (input_counter::FRAMES_RX, 1000 * lost),
                (input_counter::SEQ_NUM_MISMATCH, lost),
            ];
            endpoints.set_counters(Endpoint::Input(0), &counts);
        };
        count(1);
        let lost = input_counter::SEQ_NUM_MISMATCH.id;
        let attached = (INPUT, lost, NOTIFIER);
        let result: Result<(), _> = controller.call(APPLICATION, (3, 37), 3, attached).await;
        assert_eq!(result, Ok(()));
        notifier
            .filter_parameters
            .set(CounterNotifierFilterParameters {
                count_delta: 2,
                ..Default::default()
            });
        async fn last(controller: &mut Controller) -> Vec<(u16, u64)> {
            let last: Vec<CounterUpdate> = controller.call(NOTIFIER, (3, 1), 0, ()).await.unwrap();
            last.iter().map(|u| (u.counter_id, u.value)).collect()
        }
        count(2);
        assert_eq!(last(&mut controller).await, []);
        count(3);
        assert_eq!(last(&mut controller).await, [(lost, 3)]);
        // a controller's reset is not undone by what the device counts next
        let all: Result<(), _> = controller
            .call(APPLICATION, (3, 39), 2, (INPUT, 0u16))
            .await;
        assert_eq!(all, Ok(()));
        assert_eq!(last(&mut controller).await, [(lost, 0)]);
        count(5);
        assert_eq!(last(&mut controller).await, [(lost, 2)]);
    });
}

/// A device that never answers the first time.
struct Slow(Cell<bool>, Rc<Asked>);

impl Streams for Slow {
    async fn configure(&self, _: Endpoint, _: &str) -> Result<Flow, Status> {
        Ok(flow([239, 1, 2, 3]))
    }
    async fn clear(&self, _: Endpoint) -> Result<(), Status> {
        Ok(())
    }
    async fn connect(&self, _: Endpoint) -> Result<Option<String>, Status> {
        self.1.calls.borrow_mut().push("connect".into());
        if !self.0.replace(true) {
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
        Ok(None)
    }
    async fn set_started(&self, _: Endpoint, _: bool) -> Result<(), Status> {
        Ok(())
    }
    async fn disconnect(&self, _: Endpoint) -> Result<(), Status> {
        Ok(())
    }
}

#[test]
fn one_that_takes_too_long_can_be_asked_again() {
    run(async {
        let (device, endpoints, asked) = device();
        endpoints.control(Slow(Cell::new(false), asked.clone()));
        let mut controller = Controller::connect(&device);
        configure(&mut controller, INPUT, SDP).await.unwrap();
        let result = apply(&mut controller, INPUT, Command::Connect).await;
        assert_eq!(result, Err(Status::DeviceError));
        assert_eq!(state(&mut controller, INPUT).await, (Ready, 0));
        apply(&mut controller, INPUT, Command::Connect)
            .await
            .unwrap();
        assert_eq!(state(&mut controller, INPUT).await, (Connected, 0));
        assert_eq!(asked.take(), ["connect", "connect"]);
    });
}

fn source(name: &str, group: [u8; 4], sdp: &str) -> Source {
    Source {
        name: name.into(),
        flow: flow(group),
        sdp: sdp.into(),
        info: "SAP 192.0.2.1".into(),
        timestamp: Time {
            seconds: 5,
            ..Default::default()
        },
    }
}

#[test]
fn controllers_choose_from_the_registry() {
    run(async {
        let (device, endpoints, _) = device();
        let registry = Registry::add(&device, &device.root(), REGISTRY).unwrap();
        let mut controller = Controller::connect(&device);
        type Entries = Vec<StreamEndpointDescriptor>;
        async fn entry(
            controller: &mut Controller,
            name: &[u8],
        ) -> Result<StreamEndpointDescriptor, Status> {
            let id = name.to_vec();
            controller.call(REGISTRY, (3, 2), 1, id).await
        }

        let none: ONo = controller.call(APPLICATION, (4, 3), 0, ()).await.unwrap();
        endpoints.set_registry(&registry);
        let ono: ONo = controller.call(APPLICATION, (4, 3), 0, ()).await.unwrap();
        assert_eq!((none, ono), (0, REGISTRY));

        registry.insert(source("Desk", [239, 1, 2, 3], SDP));
        registry.insert(source("Stage", [192, 0, 2, 7], SDP));
        let entries: Entries = controller.call(REGISTRY, (3, 1), 0, ()).await.unwrap();
        assert_eq!(entries.len(), 2);
        let desk = entry(&mut controller, b"Desk").await.unwrap();
        assert!(desk.alignment_level.is_nan());
        assert_eq!(desk.id_external, entries[0].id_external);
        assert_eq!(
            (desk.direction, &*desk.sdp_string),
            (IODirection::Output, SDP)
        );
        assert_eq!(desk.addresses[0].address, "239.1.2.3");
        assert_eq!(desk.stream_mode, l24(48000.0, 2, 125e-6));
        assert_eq!(desk.stream_cast_mode, MediaStreamCastMode::Multicast);
        let data = EndpointData::from_bytes(&desk.adaptation_data).unwrap();
        assert_eq!((data.payload_type, data.rtp_timestamp_offset), (96, 7));
        let stage = entry(&mut controller, b"Stage").await.unwrap();
        assert_eq!(stage.stream_cast_mode, MediaStreamCastMode::Unicast);
        let missing = entry(&mut controller, b"Hall").await;
        assert_eq!(missing, Err(Status::ParameterOutOfRange));

        // they are told of a change twice: as a property, and by the registry's own event
        controller.subscribe(REGISTRY).await;
        registry.insert(source("Desk", [239, 1, 2, 4], SDP));
        let (_, entries, change) = controller.change::<Entries>().await;
        assert_eq!(change, PropertyChangeType::ItemChanged);
        assert_eq!(entries[0].addresses[0].address, "239.1.2.4");
        registry.remove("Hall");
        registry.remove("Desk");
        let (_, entries, change) = controller.change::<Entries>().await;
        assert_eq!(
            (entries.len(), change),
            (1, PropertyChangeType::ItemDeleted)
        );
        assert_eq!(entries[0].id_external, b"Stage");
    });
}

#[test]
fn controllers_change_the_registry() {
    run(async {
        const ADD: (u16, u16) = (3, 3);
        const SET: (u16, u16) = (3, 4);
        const DELETE: (u16, u16) = (3, 5);
        let device = Device::new();
        let registry = Registry::add(&device, &device.root(), REGISTRY).unwrap();
        let mut controller = Controller::connect(&device);
        async fn ask(
            controller: &mut Controller,
            method: (u16, u16),
            entry: &StreamEndpointDescriptor,
        ) -> Result<(), Status> {
            let entry = entry.clone();
            controller.call(REGISTRY, method, 1, entry).await
        }
        let hall = StreamEndpointDescriptor {
            id_external: b"Hall".to_vec(),
            sdp_string: SDP.into(),
            ..Default::default()
        };
        let missing = Err(Status::ParameterOutOfRange);
        assert_eq!(ask(&mut controller, SET, &hall).await, missing);
        assert_eq!(ask(&mut controller, ADD, &hall).await, Ok(()));
        assert!(registry.contains("Hall") && !registry.contains("Desk"));
        let again = ask(&mut controller, ADD, &hall).await;
        assert_eq!(again, Err(Status::InvalidRequest));

        // one whose SDP has two streams is to say which
        let mut two = StreamEndpointDescriptor {
            sdp_string: format!("{SDP}m=audio 5006 RTP/AVP 97\r\n"),
            ..hall.clone()
        };
        let unclear = ask(&mut controller, SET, &two).await;
        assert_eq!(unclear, Err(Status::ParameterError));
        two.media_id_type = MediaIDType::Ordinal;
        two.media_id = "2".into();
        assert_eq!(ask(&mut controller, SET, &two).await, Ok(()));
        assert_eq!(registry.object.registry.borrow()[0].media_id, "2");

        for expected in [Ok(()), missing] {
            let id = b"Hall".to_vec();
            let deleted: Result<(), _> = controller.call(REGISTRY, DELETE, 1, id).await;
            assert_eq!(deleted, expected);
        }
        assert!(!registry.contains("Hall"));
    });
}

/// Byte for byte, as a controller of SwiftOCA's reads it.
#[test]
fn a_registry_entry_on_the_wire() {
    let entry = StreamEndpointDescriptor {
        id_external: b"A".to_vec(),
        addresses: vec![StreamTransportAddress {
            version: IPVersion::IP4,
            address: "10.0.0.1".into(),
            port: 5004,
        }],
        direction: IODirection::Output,
        alignment_level: 1.0,
        stream_mode: l24(48000.0, 2, 1.0),
        stream_cast_mode: MediaStreamCastMode::Multicast,
        sdp_string: "v".into(),
        media_id_type: MediaIDType::Mid,
        media_id: "p".into(),
        info_source: b"i".to_vec(),
        ..Default::default()
    };
    let expected = [
        &b"\x00\x01A\x00\x01\x00\x00\x0810.0.0.1\x13\x8c\x02\x3f\x80\x00\x00"[..],
        &entry.stream_mode.to_bytes().unwrap(),
        b"\x00\x02\x00\x00\x00\x01v\x03\x00\x01p\x00\x00\x00\x01i",
        &[0; 13],
    ];
    assert_eq!(entry.to_bytes().unwrap(), expected.concat());
}

fn add_clock(device: &Device) -> Clock {
    let mechanism = TimeDeliveryMechanism::IEEE1588_2008;
    let rates = [48000.0, 96000.0];
    Clock::add(device, &device.root(), TIME_SOURCE, mechanism, &rates).unwrap()
}

#[test]
fn a_clock_says_what_it_follows() {
    run(async {
        let (device, endpoints, _) = device();
        let clock = add_clock(&device);
        let mut controller = Controller::connect(&device);
        for (id, expected) in [
            (INPUT, Status::InvalidRequest),
            (9, Status::ParameterOutOfRange),
        ] {
            let none: Result<(TimeReferenceType, String), _> =
                controller.call(APPLICATION, (3, 32), 1, id).await;
            assert_eq!(none, Err(expected));
        }
        endpoints.set_clock(&clock);
        for id in [INPUT, OUTPUT] {
            let (endpoint, _) = endpoint(&mut controller, id).await;
            assert_eq!(endpoint.clock_ono, MEDIA_CLOCK);
        }
        let (rate, source): (MediaClockRate, ONo) =
            controller.call(MEDIA_CLOCK, (3, 3), 0, ()).await.unwrap();
        assert_eq!((rate.nominal_rate, source), (48000.0, TIME_SOURCE));

        async fn read(controller: &mut Controller) -> (bool, TimeSourceSyncStatus, String) {
            let availability: TimeSourceAvailability =
                controller.call(TIME_SOURCE, (3, 1), 0, ()).await.unwrap();
            let status = controller.call(TIME_SOURCE, (3, 10), 0, ()).await.unwrap();
            let reference = controller.call(TIME_SOURCE, (3, 4), 0, ()).await.unwrap();
            let is_available = availability == TimeSourceAvailability::Available;
            (is_available, status, reference)
        }
        let unsynchronized = (false, TimeSourceSyncStatus::Unsynchronized, String::new());
        assert_eq!(read(&mut controller).await, unsynchronized);
        clock.set(Some(Ptp {
            grandmaster: [0, 0x1d, 0xc1, 0xff, 0xfe, 0x12, 0x34, 0x56],
            domain: 3,
            sync_status: TimeSourceSyncStatus::Synchronized,
        }));
        let reference = "ptp=IEEE1588-2008:00-1D-C1-FF-FE-12-34-56:3".to_string();
        let deprecated = controller.call(TIME_SOURCE, (3, 16), 0, ()).await;
        assert_eq!(deprecated.as_ref(), Ok(&reference));
        let protocol = controller.call(TIME_SOURCE, (3, 14), 0, ()).await;
        assert_eq!(protocol, Ok(TimeProtocol::IEEE1588_2008));
        let synchronized = (true, TimeSourceSyncStatus::Synchronized, reference);
        assert_eq!(read(&mut controller).await, synchronized);
        clock.set(None);
        assert_eq!(read(&mut controller).await, unsynchronized);

        let time_source: Result<(TimeReferenceType, String), _> =
            controller.call(APPLICATION, (3, 32), 1, INPUT).await;
        assert_eq!(time_source, Ok((TimeReferenceType::TAI, String::new())));
        for method in [(3, 5), (3, 17)] {
            let refused: Result<(), _> = controller
                .call(TIME_SOURCE, method, 1, "ptp=traceable")
                .await;
            assert_eq!(refused, Err(Status::NotImplemented));
        }

        // the network interface is SwiftOCA's too
        controller
            .call::<()>(INTERFACE, (2, 12), 1, 300u16)
            .await
            .unwrap();
        let precedence = controller.call(INTERFACE, (2, 11), 0, ()).await;
        assert_eq!(precedence, Ok(300u16));
    });
}

#[test]
fn a_controller_chooses_the_sampling_rate() {
    run(async {
        const SET_RATE: (u16, u16) = (3, 4);
        let (device, endpoints, _) = device();
        let clock = add_clock(&device);
        endpoints.set_clock(&clock);
        let mut controller = Controller::connect(&device);
        let rate = |nominal_rate| MediaClockRate {
            nominal_rate,
            ..Default::default()
        };
        let wanted = (rate(96000.0), TIME_SOURCE);
        let set: Result<(), _> = controller.call(MEDIA_CLOCK, SET_RATE, 2, wanted).await;
        assert_eq!(set, Err(Status::NotImplemented), "the device has to let it");

        let (streams, asked) = (endpoints.clone(), Rc::new(Cell::new(0)));
        let count = asked.clone();
        clock.on_set_rate(move |rate| {
            count.set(count.get() + 1);
            let streams = streams.clone();
            async move {
                let status = streams.status(Endpoint::Input(0)).unwrap();
                if status.state == MediaStreamEndpointState::Running {
                    return Err(Status::InvalidRequest);
                }
                streams.set_sampling_rate(rate);
                Ok(())
            }
        });
        let capabilities: Vec<MediaStreamModeCapability> =
            controller.call(APPLICATION, (3, 15), 0, ()).await.unwrap();
        assert_eq!(capabilities[0].sampling_rate_list, [48000.0, 96000.0]);

        for (rate, source, expected) in [
            (rate(44100.0), TIME_SOURCE, Err(Status::ParameterOutOfRange)),
            (rate(96000.0), MEDIA_CLOCK, Err(Status::BadONo)),
            (rate(48000.0), TIME_SOURCE, Ok(())),
        ] {
            let set: Result<(), _> = controller
                .call(MEDIA_CLOCK, SET_RATE, 2, (rate, source))
                .await;
            assert_eq!(set, expected);
        }
        assert_eq!(asked.get(), 0, "there was nothing to do");

        // a controller may say more of a rate than its number
        let wanted = MediaClockRate {
            accuracy: 1.0,
            ..rate(96000.0)
        };
        let wanted = (wanted, TIME_SOURCE);
        controller
            .call::<()>(MEDIA_CLOCK, SET_RATE, 2, wanted)
            .await
            .unwrap();
        assert_eq!((asked.get(), clock.sampling_rate()), (1, 96000.0));
        let now: (MediaClockRate, ONo) = controller.call(MEDIA_CLOCK, (3, 3), 0, ()).await.unwrap();
        assert_eq!(now, (rate(96000.0), TIME_SOURCE));
        for id in [INPUT, OUTPUT] {
            let (endpoint, _) = endpoint(&mut controller, id).await;
            assert_eq!(endpoint.current_stream_mode.sampling_rate, 96000.0);
        }

        endpoints.set_flow(Endpoint::Input(0), Some(flow([239, 1, 2, 3])));
        apply(&mut controller, INPUT, Command::ConnectAndStart)
            .await
            .unwrap();
        let wanted = (rate(48000.0), TIME_SOURCE);
        let set: Result<(), _> = controller.call(MEDIA_CLOCK, SET_RATE, 2, wanted).await;
        assert_eq!(set, Err(Status::InvalidRequest));
        assert_eq!(clock.sampling_rate(), 96000.0);
    });
}

#[test]
fn an_output_changes_its_sdp() {
    run(async {
        let (device, endpoints, _) = device();
        let mut controller = Controller::connect(&device);
        endpoints.set_flow(Endpoint::Output(0), Some(flow([239, 1, 2, 3])));
        endpoints.set_sdp(0, "v=0 new".into());
        let (_, data) = endpoint(&mut controller, OUTPUT).await;
        assert_eq!(data.active_sdp, "", "it is not connected");
        apply(&mut controller, OUTPUT, Command::Connect)
            .await
            .unwrap();
        endpoints.set_sdp(0, "v=0 new".into());
        let (_, data) = endpoint(&mut controller, OUTPUT).await;
        assert_eq!(data.active_sdp, "v=0 new");
    });
}

#[test]
fn a_device_counts_only_when_somebody_wants_to_know() {
    run(async {
        const NOTIFIER: ONo = 5000;
        const PERIOD: Duration = Duration::from_secs(10);
        let (device, endpoints, _) = device();
        let notifier = CounterNotifier::new("Notifier");
        let notifier = device
            .add_numbered(&device.root(), NOTIFIER, notifier)
            .unwrap();
        // how far the device has got, and how often it has been asked
        let (frames, asked) = (Rc::new(Cell::new(7)), Rc::new(Cell::new(0)));
        let (now, times) = (frames.clone(), asked.clone());
        endpoints.on_count(move |endpoint| match endpoint {
            Endpoint::Input(0) => {
                times.set(times.get() + 1);
                vec![(input_counter::FRAMES_RX, now.get())]
            }
            Endpoint::Input(_) => vec![],
            Endpoint::Output(_) => vec![(output_counter::FRAMES_TX, 1)],
        });
        let mut controller = Controller::connect(&device);
        let frames_rx = (INPUT, input_counter::FRAMES_RX.id);
        async fn read(controller: &mut Controller, counter: (u32, u16)) -> u64 {
            let read = controller.call(APPLICATION, (3, 36), 2, counter);
            let counter: Counter = read.await.unwrap();
            counter.value
        }
        assert_eq!(read(&mut controller, frames_rx).await, 7);
        frames.set(9);
        assert_eq!(read(&mut controller, frames_rx).await, 9);
        let set: CounterSet = controller
            .call(APPLICATION, (3, 35), 1, OUTPUT)
            .await
            .unwrap();
        assert_eq!(set.counters[0].value, 1);
        // what there was before a reset, though nobody saw it, is not there after
        frames.set(20);
        let reset: Result<(), _> = controller.call(APPLICATION, (3, 39), 2, frames_rx).await;
        assert_eq!(reset, Ok(()));
        frames.set(25);
        let sets: BTreeMap<u32, CounterSet> =
            controller.call(APPLICATION, (3, 34), 0, ()).await.unwrap();
        assert_eq!(sets[&INPUT].counters[0].value, 5);
        assert_eq!(sets.len(), 2, "one input counts nothing");
        let so_far = asked.get();
        assert_eq!(so_far, 5, "once each time");
        tokio::time::sleep(PERIOD).await;
        assert_eq!(asked.get(), so_far, "nobody has wanted to know");

        // while one is to be told of each that comes, it is asked often enough for that
        let filter = |period, count_delta| CounterNotifierFilterParameters {
            period,
            count_delta,
            ..Default::default()
        };
        async fn last(controller: &mut Controller) -> Vec<u64> {
            let last: Vec<CounterUpdate> = controller.call(NOTIFIER, (3, 1), 0, ()).await.unwrap();
            last.iter().map(|update| update.value).collect()
        }
        notifier.filter_parameters.set(filter(0.0, 1));
        let attachment = (frames_rx.0, frames_rx.1, NOTIFIER);
        let attached: Result<(), _> = controller.call(APPLICATION, (3, 37), 3, attachment).await;
        assert_eq!(attached, Ok(()));
        frames.set(26);
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(last(&mut controller).await, [6]);
        // or only every so often, if that is what is wanted
        notifier
            .filter_parameters
            .set(filter(PERIOD.as_secs_f32(), 0));
        tokio::time::sleep(Duration::from_millis(150)).await;
        let so_far = asked.get();
        frames.set(30);
        tokio::time::sleep(3 * PERIOD).await;
        assert_eq!(last(&mut controller).await, [10]);
        assert_eq!(asked.get(), so_far + 3);

        let detached: Result<(), _> = controller.call(APPLICATION, (3, 38), 3, attachment).await;
        assert_eq!(detached, Ok(()));
        let so_far = asked.get();
        tokio::time::sleep(PERIOD).await;
        assert_eq!(asked.get(), so_far);
    });
}

#[test]
fn an_input_has_streams_of_several_sizes() {
    run(async {
        let device = Device::new();
        let stream = |name: &str| Stream {
            name: name.into(),
            mode: l24(48000.0, 2, 1e-3),
        };
        let description = Description {
            inputs: vec![stream("In 1"), stream("In 2")],
            outputs: vec![stream("Out")],
            input_channel_counts: vec![1, 2, 8],
            ..Default::default()
        };
        let endpoints = Endpoints::add(&device, &device.root(), INTERFACE, description).unwrap();
        let asked = Rc::<Asked>::default();
        endpoints.control(Sizes(Fake(asked.clone()), 8));
        let mut controller = Controller::connect(&device);

        let capabilities: Vec<MediaStreamModeCapability> =
            controller.call(APPLICATION, (3, 15), 0, ()).await.unwrap();
        let (input, _) = endpoint(&mut controller, 2).await;
        let (output, _) = endpoint(&mut controller, OUTPUT).await;
        let counts = |endpoint: &MediaStreamEndpoint| {
            let id = endpoint.stream_mode_capability_ids[0];
            let one = capabilities.iter().find(|one| one.id == id).unwrap();
            one.channel_count_list.clone()
        };
        assert_eq!(counts(&input), [1, 2, 8]);
        assert_eq!(counts(&output), [2]);
        assert!(input.channel_map_dynamic && !output.channel_map_dynamic);
        let port = |index| PortID {
            direction: IODirection::Output,
            index,
        };
        assert_eq!(input.channel_map, [(1, port(3)), (2, port(4))]);

        // a stream of another size starts with its first channels
        configure(&mut controller, 2, SDP).await.unwrap();
        assert_eq!(
            asked.take(),
            ["configure Input(1)", "map 1 [Some(0), Some(1)]"]
        );
        // and one of the same size keeps what a controller chose
        let mut map = async |id: u32, map: &[(u16, PortID)]| -> Result<(), Status> {
            let map = map.to_vec();
            controller.call(APPLICATION, (3, 30), 2, (id, map)).await
        };
        map(2, &[(8, port(3))]).await.unwrap();
        assert_eq!(asked.take(), ["map 1 [Some(7), None]"]);
        for (id, wrong, status) in [
            (2, vec![(9, port(3))], Status::ParameterOutOfRange),
            (2, vec![(0, port(3))], Status::ParameterOutOfRange),
            (2, vec![(1, port(1))], Status::ParameterOutOfRange),
            (2, vec![(1, port(3)), (2, port(3))], Status::ParameterError),
            (OUTPUT, vec![(1, port(1))], Status::NotImplemented),
            (7, vec![], Status::ParameterOutOfRange),
        ] {
            assert_eq!(map(id, &wrong).await, Err(status), "{id} {wrong:?}");
        }
        configure(&mut controller, 2, SDP).await.unwrap();
        assert_eq!(asked.take(), ["configure Input(1)"]);
        let (input, _) = endpoint(&mut controller, 2).await;
        assert_eq!(input.channel_map, [(8, port(3))]);
        assert_eq!(input.current_stream_mode.channel_count, 8);
    });
}

/// A fake whose streams have this many channels.
struct Sizes(Fake, u16);

impl Streams for Sizes {
    async fn configure(&self, endpoint: Endpoint, sdp: &str) -> Result<Flow, Status> {
        let mut flow = self.0.configure(endpoint, sdp).await?;
        flow.mode.channel_count = self.1;
        Ok(flow)
    }

    async fn clear(&self, endpoint: Endpoint) -> Result<(), Status> {
        self.0.clear(endpoint).await
    }

    async fn connect(&self, endpoint: Endpoint) -> Result<Option<String>, Status> {
        self.0.connect(endpoint).await
    }

    async fn set_started(&self, endpoint: Endpoint, started: bool) -> Result<(), Status> {
        self.0.set_started(endpoint, started).await
    }

    async fn disconnect(&self, endpoint: Endpoint) -> Result<(), Status> {
        self.0.disconnect(endpoint).await
    }

    async fn map_channels(&self, input: u16, sources: &[Option<u16>]) -> Result<(), Status> {
        self.0.map_channels(input, sources).await
    }
}

#[test]
fn a_controller_changes_an_inputs_offset_and_nothing_else() {
    run(async {
        let device = Device::new();
        let stream = |name: &str| Stream {
            name: name.into(),
            mode: l24(48000.0, 2, 1e-3),
        };
        let description = Description {
            inputs: vec![stream("In")],
            outputs: vec![stream("Out")],
            presentation_time_offset: 5e-3,
            input_presentation_time_offsets: Some((4e-3, 2e-2)),
            ..Default::default()
        };
        let endpoints = Endpoints::add(&device, &device.root(), INTERFACE, description).unwrap();
        let asked = Rc::<Asked>::default();
        endpoints.control(Fake(asked.clone()));
        let mut controller = Controller::connect(&device);
        configure(&mut controller, INPUT, SDP).await.unwrap();
        asked.take();

        type Offsets = (Interval<f32>, Vec<f32>);
        let mode = l24(48000.0, 2, 1e-3);
        for (id, least, most, list) in [
            (INPUT, 4e-3, 2e-2, vec![]),
            (OUTPUT, 5e-3, 5e-3, vec![5e-3]),
        ] {
            let (range, offsets): Offsets = controller
                .call(APPLICATION, (4, 2), 2, (id, &mode))
                .await
                .unwrap();
            assert_eq!((range.min, range.max, offsets), (least, most, list));
        }

        let (_, before) = endpoint(&mut controller, INPUT).await;
        assert!(!before.active_sdp.is_empty());
        let mut set = async |id: u32, data: EndpointData| -> Result<(), Status> {
            let blob = data.to_bytes().unwrap();
            controller.call(APPLICATION, (3, 33), 2, (id, blob)).await
        };
        let with = |offset| EndpointData {
            presentation_time_offset: offset,
            ..before.clone()
        };
        let only = |offset| EndpointData {
            presentation_time_offset: offset,
            ..Default::default()
        };
        set(INPUT, with(1e-2)).await.unwrap();
        set(INPUT, with(1e-2)).await.unwrap();
        assert_eq!(asked.take(), ["offset 0 0.01"]);
        set(INPUT, only(2e-2)).await.unwrap();
        assert_eq!(asked.take(), ["offset 0 0.02"]);
        let other = EndpointData {
            payload_type: 9,
            ..with(1e-2)
        };
        for (id, wrong, status) in [
            (INPUT, with(3e-3), Status::ParameterOutOfRange),
            (INPUT, with(3e-2), Status::ParameterOutOfRange),
            (INPUT, with(f32::NAN), Status::ParameterError),
            (INPUT, other, Status::ParameterError),
            (OUTPUT, only(1e-2), Status::NotImplemented),
            (7, only(1e-2), Status::ParameterOutOfRange),
        ] {
            assert_eq!(set(id, wrong).await, Err(status));
        }
        asked.failing.set(Some(("offset", Status::ParameterError)));
        assert_eq!(set(INPUT, with(1e-2)).await, Err(Status::ParameterError));
        let (_, after) = endpoint(&mut controller, INPUT).await;
        assert_eq!(after, with(2e-2));
    });
}
