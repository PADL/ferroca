//! AES70-22's connection management, with a listener that finds every talker but one.

mod common;

use common::{Controller, run};
use ferroca::milan::{ApplicationData, Binding, Clock, Description, Endpoint, Entity};
use ferroca::milan::{InterfaceSettings, Listener, Progress, Ptp, SessionDetail};
use ferroca::milan::{Stream, StreamID, Substate, Transport, aaf, crf, input_counter};
use ferroca::types::*;
use ferroca::wire::{Decode, Encode};
use ferroca::{Device, Status};

const INTERFACE: ONo = 4096;
const APPLICATION: ONo = 4097;
const AGENT: ONo = 4098;

const TALKER: StreamID = StreamID {
    entity: 0x0011_22ff_fe33_4455,
    index: 1,
};
const LOCKED: StreamID = StreamID {
    entity: 1,
    index: 0,
};
const STREAM: Transport = Transport {
    stream_id: 0x0011_2233_4455_0001,
    mac_address: [0x91, 0xe0, 0xf0, 0, 0xfe, 1],
    vlan_id: 2,
    buffer_length: 0,
    presentation_time_offset: 0,
};

struct Finder {
    entity: Entity,
}

impl Listener for Finder {
    async fn bind(&self, input: u16, talker: StreamID) -> Result<(), Status> {
        if talker == LOCKED {
            return Err(Status::Locked);
        }
        let binding = Binding {
            talker,
            started: false,
            is_locked: false,
            progress: Progress::AwaitingTalker,
        };
        self.entity.set_input(input, Some(binding));
        Ok(())
    }

    async fn unbind(&self, input: u16) -> Result<(), Status> {
        self.entity.set_input(input, None);
        Ok(())
    }

    async fn set_started(&self, input: u16, started: bool) -> Result<(), Status> {
        self.entity.set_input(input, Some(reserved(started)));
        Ok(())
    }
}

/// Streams that nobody connects, but whose modes can be changed: once each, or else it panics.
struct Changer {
    entity: Entity,
}

impl Listener for Changer {
    async fn bind(&self, _: u16, _: StreamID) -> Result<(), Status> {
        unreachable!()
    }

    async fn unbind(&self, _: u16) -> Result<(), Status> {
        unreachable!()
    }

    async fn set_started(&self, _: u16, _: bool) -> Result<(), Status> {
        unreachable!()
    }

    async fn set_mode(&self, endpoint: Endpoint, mode: MediaStreamMode) -> Result<(), Status> {
        let endpoints = self.entity.application.endpoints.get();
        assert_eq!(endpoints[0].id_internal, endpoint.id());
        assert_ne!(
            endpoints[0].current_stream_mode, mode,
            "it is only told of changes"
        );
        self.entity.set_mode(endpoint, mode);
        Ok(())
    }
}

fn reserved(started: bool) -> Binding {
    Binding {
        talker: TALKER,
        started,
        is_locked: false,
        progress: Progress::Reserved {
            stream: STREAM,
            latency: 125_000,
        },
    }
}

fn device() -> (Device, Entity) {
    let device = Device::new();
    let stream = |name: &str| Stream {
        name: name.into(),
        mode: aaf(48000.0, 2),
    };
    let description = Description {
        entity: 0x0011_22ff_fe66_7788,
        model_name: "Box".into(),
        inputs: vec![stream("In 1"), stream("In 2")],
        outputs: vec![stream("Out")],
        ..Default::default()
    };
    let entity = Entity::add(&device, &device.root(), INTERFACE, description).unwrap();
    entity.listen(Finder {
        entity: entity.clone(),
    });
    (device, entity)
}

type Configure = (u32, u32, u32, Vec<u8>);

fn configure(session: u32, talker: StreamID) -> Configure {
    (session, 1, session, talker.to_bytes().unwrap())
}

async fn session(controller: &mut Controller, id: u32) -> (MediaTransportSession, StreamID) {
    let session: MediaTransportSession = controller.call(AGENT, (3, 3), 1, id).await.unwrap();
    let remote = StreamID::from_bytes(&session.connections[0].remote_endpoint_id).unwrap();
    (session, remote)
}

async fn status(
    controller: &mut Controller,
    id: u32,
) -> (MediaTransportSessionState, SessionDetail) {
    let status: MediaTransportSessionStatus = controller.call(AGENT, (3, 12), 1, id).await.unwrap();
    let detail = SessionDetail::from_bytes(&status.adaptation_data).unwrap();
    (status.state, detail)
}

#[test]
fn an_entity_is_described() {
    run(async {
        let (device, _) = device();
        let mut controller = Controller::connect(&device);
        let agent = device.object(AGENT).unwrap();
        assert_eq!(agent.class().id.to_string(), "1.2.20.65535.0.2910.2200");

        let counts: (u16, u16) = controller.call(APPLICATION, (3, 11), 0, ()).await.unwrap();
        assert_eq!(counts, (1, 2), "outputs come first");
        let output: MediaStreamEndpoint = controller
            .call(APPLICATION, (3, 22), 1, 1001u32)
            .await
            .unwrap();
        assert_eq!(output.direction, IODirection::Output);
        // what an input elsewhere is to be bound to
        let id = StreamID::from_bytes(&output.id_external).unwrap();
        assert_eq!(id.to_string(), "001122fffe667788:0");

        // the second input's channels come out of ports 3 and 4
        let input: MediaStreamEndpoint = controller
            .call(APPLICATION, (3, 22), 1, 2u32)
            .await
            .unwrap();
        let ports: Vec<u16> = input
            .channel_map
            .iter()
            .map(|(_, port)| port.index)
            .collect();
        assert_eq!(ports, [3, 4]);
        let name: String = controller
            .call(APPLICATION, (3, 4), 1, input.channel_map[1].1)
            .await
            .unwrap();
        assert_eq!(name, "In 2 2");
        // there being one mode, it is said once, to be for both directions
        let modes: Vec<MediaStreamModeCapability> =
            controller.call(APPLICATION, (3, 15), 0, ()).await.unwrap();
        assert_eq!(modes.len(), 1);
        assert_eq!(modes[0].direction.0, 3);

        let missing: Result<MediaStreamEndpoint, _> =
            controller.call(APPLICATION, (3, 22), 1, 3u32).await;
        assert_eq!(missing.unwrap_err(), Status::ParameterOutOfRange);
    });
}

#[test]
fn a_clock_has_no_channels() {
    run(async {
        let device = Device::new();
        let clock = |name: &str| Stream {
            name: name.into(),
            mode: crf(48000.0),
        };
        let description = Description {
            inputs: vec![clock("Clock In")],
            outputs: vec![clock("Clock Out")],
            ..Default::default()
        };
        let entity = Entity::add(&device, &device.root(), INTERFACE, description).unwrap();
        let mut controller = Controller::connect(&device);
        let input: MediaStreamEndpoint = controller
            .call(APPLICATION, (3, 22), 1, 1u32)
            .await
            .unwrap();
        let format = input.current_stream_mode.frame_format;
        assert_eq!(format, MediaFrameFormat::CRF_MILAN);
        assert!(input.channel_map.is_empty());
        // these are what SwiftOCA has too
        let modes: Vec<MediaStreamModeCapability> =
            controller.call(APPLICATION, (3, 15), 0, ()).await.unwrap();
        assert_eq!(modes.len(), 1);
        assert!(modes[0].encoding_type_list.is_empty());
        assert_eq!(modes[0].channel_count_list, [0]);

        let counts = [
            (input_counter::MEDIA_LOCKED, 1),
            (input_counter::FRAMES_RX, 500),
        ];
        entity.set_counters(Endpoint::Input(0), &counts);
        entity.set_counters(Endpoint::Input(1), &counts);
        let sets = entity.application.endpoint_counter_sets.borrow();
        assert_eq!(sets.len(), 1, "there is no second input");
        assert_eq!(sets[&1].counters[1].value, 500);
    });
}

#[test]
fn a_clock_and_a_stream_have_rates_of_their_own() {
    run(async {
        const TIME_SOURCE: ONo = 5000;
        const MEDIA_CLOCK: ONo = 5001;
        let device = Device::new();
        let description = Description {
            mac_address: [1, 2, 3, 4, 5, 6],
            inputs: vec![Stream {
                name: "Input".into(),
                mode: aaf(48000.0, 2),
            }],
            outputs: vec![Stream {
                name: "Clock Output".into(),
                mode: crf(48000.0),
            }],
            ..Default::default()
        };
        let entity = Entity::add(&device, &device.root(), INTERFACE, description).unwrap();
        let mechanism = TimeDeliveryMechanism::IEEE8021AS;
        let rates = [48000.0, 96000.0];
        let clock = Clock::add(&device, &device.root(), TIME_SOURCE, mechanism, &rates).unwrap();
        entity.set_clock(&clock);
        let settings = entity.interface.active_network_settings.get();
        let settings = InterfaceSettings::from_bytes(&settings).unwrap();
        assert_eq!(settings.time_source_ono, TIME_SOURCE);
        assert_eq!(settings.mac_address, [1, 2, 3, 4, 5, 6]);
        let data = ApplicationData::from_bytes(&entity.application.adaptation_data.get()).unwrap();
        assert_eq!(data.audio_units[0].clock_ono, MEDIA_CLOCK);

        clock.set(Some(Ptp {
            grandmaster: [0, 0x1d, 0xc1, 0xff, 0xfe, 0x12, 0x34, 0x56],
            domain: 0,
            sync_status: TimeSourceSyncStatus::Synchronized,
        }));
        let reference = clock.time_source.reference_sdp_description.get();
        assert_eq!(reference, "ptp=IEEE802.1AS-2011:00-1D-C1-FF-FE-12-34-56");

        let modes = entity.application.media_stream_mode_capabilities.get();
        assert_eq!(modes[0].sampling_rate_list, rates);
        assert_eq!(modes[1].sampling_rate_list, [48000.0], "a CRF stream's");
        clock.set_sampling_rate(96000.0);
        assert_eq!(clock.sampling_rate(), 96000.0);
        clock.set_sampling_rate(44100.0);
        assert_eq!(clock.sampling_rate(), 96000.0, "it has no other");
        let endpoints = entity.application.endpoints.get();
        let has = |index: usize| {
            let endpoint = &endpoints[index];
            (
                endpoint.clock_ono,
                endpoint.current_stream_mode.sampling_rate,
            )
        };
        assert_eq!(has(0), (MEDIA_CLOCK, 48000.0));
        assert_eq!(has(1), (MEDIA_CLOCK, 48000.0));

        let mut controller = Controller::connect(&device);
        let fast = aaf(96000.0, 2);
        let parameters = (1u32, fast.clone());
        let status: Result<(), _> = controller.call(APPLICATION, (3, 29), 2, parameters).await;
        assert_eq!(status.unwrap_err(), Status::NotImplemented);
        entity.listen(Changer {
            entity: entity.clone(),
        });
        for (endpoint, mode, expected) in [
            (1, fast.clone(), Ok(())),
            (1, fast.clone(), Ok(())),
            (1, aaf(44100.0, 2), Err(Status::ParameterOutOfRange)),
            (1, aaf(48000.0, 8), Err(Status::ParameterOutOfRange)),
            (1, crf(48000.0), Err(Status::ParameterOutOfRange)),
            (1001, crf(48000.0), Ok(())),
            (1001, crf(96000.0), Err(Status::ParameterOutOfRange)),
            (2, fast.clone(), Err(Status::ParameterOutOfRange)),
        ] {
            let status: Result<(), _> = controller
                .call(APPLICATION, (3, 29), 2, (endpoint as u32, mode.clone()))
                .await;
            assert_eq!(status, expected, "{endpoint} {mode:?}");
        }
        let endpoints = entity.application.endpoints.get();
        assert_eq!(endpoints[0].current_stream_mode, fast);
        assert_eq!(clock.sampling_rate(), 96000.0, "which is not the stream's");
    });
}

#[test]
fn a_stream_is_bound_started_and_let_go() {
    run(async {
        let (device, _) = device();
        let mut controller = Controller::connect(&device);
        let unbound = (
            MediaTransportSessionState::Unconfigured,
            SessionDetail::default(),
        );
        assert_eq!(status(&mut controller, 1).await, unbound);
        // it cannot be started before it is bound
        let started = controller.call::<()>(AGENT, (3, 8), 2, (1u32, true)).await;
        assert_eq!(started, Err(Status::InvalidRequest));

        let bind = configure(1, TALKER);
        controller
            .call::<()>(AGENT, (3, 14), 4, bind)
            .await
            .unwrap();
        let (bound, talker) = session(&mut controller, 1).await;
        assert_eq!(talker, TALKER);
        assert!(!bound.streaming_enabled);
        let (state, detail) = status(&mut controller, 1).await;
        assert_eq!(state, MediaTransportSessionState::Configured);
        assert_eq!(detail.substate, Substate::SourceNotPresent);

        controller
            .call::<()>(AGENT, (3, 8), 2, (1u32, true))
            .await
            .unwrap();
        assert!(session(&mut controller, 1).await.0.streaming_enabled);
        let (state, detail) = status(&mut controller, 1).await;
        assert_eq!(state, MediaTransportSessionState::ConnectedStreaming);
        assert_eq!(detail.msrp_accumulated_latency, 125_000);
        let endpoint: MediaStreamEndpoint = controller
            .call(APPLICATION, (3, 22), 1, 1u32)
            .await
            .unwrap();
        assert_eq!(endpoint.adaptation_data, STREAM.to_bytes().unwrap());
        let state: MediaStreamEndpointStatus = controller
            .call(APPLICATION, (3, 24), 1, 1u32)
            .await
            .unwrap();
        assert_eq!(state.state, MediaStreamEndpointState::Ready);
        // the other input has nothing to do with it
        assert_eq!(status(&mut controller, 2).await, unbound);

        controller.call::<()>(AGENT, (3, 7), 1, 1u32).await.unwrap();
        assert_eq!(status(&mut controller, 1).await, unbound);
        assert_eq!(session(&mut controller, 1).await.1, StreamID::default());
    });
}

#[test]
fn a_binding_that_makes_no_sense_is_refused() {
    run(async {
        let (device, _) = device();
        let mut controller = Controller::connect(&device);
        let out_of_range = Status::ParameterOutOfRange;
        let talker = TALKER.to_bytes().unwrap();
        for (what, expected) in [
            (configure(3, TALKER), out_of_range),
            (configure(1001, TALKER), out_of_range),
            ((1, 2, 1, talker.clone()), out_of_range),
            ((1, 1, 2, talker), out_of_range),
            (configure(1, StreamID::default()), out_of_range),
            ((1, 1, 1, vec![1, 2, 3]), Status::ParameterError),
            // and this by the listener
            (configure(1, LOCKED), Status::Locked),
        ] {
            let result = controller.call::<()>(AGENT, (3, 14), 4, what.clone()).await;
            assert_eq!(result, Err(expected), "{what:?}");
        }
        assert_eq!(session(&mut controller, 1).await.1, StreamID::default());
    });
}

#[test]
fn what_milan_fixes_cannot_be_changed() {
    run(async {
        let (device, _) = device();
        let mut controller = Controller::connect(&device);
        let refused = Err(Status::NotImplemented);
        let nothing = Vec::<u8>::new();
        let result = controller
            .call::<()>(APPLICATION, (2, 9), 1, &nothing)
            .await;
        assert_eq!(result, refused);
        // an empty list and an empty map look the same
        for method in [(2, 6), (3, 7), (3, 16), (3, 41)] {
            let result = controller
                .call::<()>(APPLICATION, method, 1, &nothing)
                .await;
            assert_eq!(result, refused, "{method:?}");
        }
        for (method, id) in [((3, 6), 1u32), ((3, 9), 1), ((3, 10), 1), ((3, 16), 1)] {
            let result = controller.call::<()>(AGENT, method, 1, id).await;
            assert_eq!(result, refused, "{method:?}");
        }
        // a name is not fixed
        let name = (1u32, "Stage Left");
        controller
            .call::<()>(APPLICATION, (3, 28), 2, name)
            .await
            .unwrap();
        let named: MediaStreamEndpoint = controller
            .call(APPLICATION, (3, 22), 1, 1u32)
            .await
            .unwrap();
        assert_eq!(named.user_label, "Stage Left");
    });
}

#[test]
fn controllers_are_told_what_becomes_of_a_binding() {
    run(async {
        let (device, entity) = device();
        let mut controller = Controller::connect(&device);
        controller.subscribe(AGENT).await;
        entity.set_input(0, Some(reserved(true)));
        let (from, sessions, _) = controller.change::<Vec<MediaTransportSession>>().await;
        assert_eq!((from, sessions[0].streaming_enabled), (AGENT, true));
        type Statuses = std::collections::BTreeMap<u32, MediaTransportSessionStatus>;
        let (_, statuses, change) = controller.change::<Statuses>().await;
        assert_eq!(change, PropertyChangeType::ItemChanged);
        let state = statuses[&1].state;
        assert_eq!(state, MediaTransportSessionState::ConnectedStreaming);

        // the same again is no news, and neither is an input that there is not
        entity.set_input(0, Some(reserved(true)));
        entity.set_input(9, Some(reserved(true)));
        assert!(controller.is_quiet().await);

        // the talker's bridge has run out of bandwidth
        let failed = Binding {
            progress: Progress::Unreserved {
                stream: STREAM,
                bridge: 42,
                code: 1,
            },
            ..reserved(true)
        };
        entity.set_input(0, Some(failed));
        let (_, statuses, _) = controller.change::<Statuses>().await;
        assert_eq!(statuses[&1].state, MediaTransportSessionState::Configured);
        let detail = SessionDetail::from_bytes(&statuses[&1].adaptation_data).unwrap();
        assert_eq!(detail.substate, Substate::ReservationError);
        assert_eq!(
            (detail.srp_failure_bridge_id, detail.srp_failure_code),
            (42, 1)
        );
    });
}
