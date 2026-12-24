//! AES70-22: connecting the streams of a Milan device with OCA.
//!
//! An [`Entity`] is a device's Milan streams as controllers see them. Its input streams are
//! bound to talkers, and let go, by a [`Listener`] that the device supplies: whatever speaks
//! Milan's own protocols. The device says how that goes with [`Entity::set_input`].
//!
//! Three things in AES70-22 are left to the device: the media clocks, the counters, and
//! changing which channel goes to which port.

use crate::classes::{MediaTransportApplication, MediaTransportSessionAgent, NetworkInterface};
use crate::types::*;
use crate::wire::{Decode, Encode};
use crate::{AddError, Device, classes::Block};
use alloc::{borrow::ToOwned, collections::BTreeMap, rc::Rc, string::String, vec, vec::Vec};
use core::fmt;
use futures_util::future::ready;

/// What says that this adaptation is in use, and what a session agent's sessions are.
pub const ADAPTATION: &str = "OcaMilan";

const CONNECTION: MediaTransportSessionConnectionID = 1;
const FIRST_INPUT: MediaStreamEndpointID = 1;
const FIRST_OUTPUT: MediaStreamEndpointID = 1001;

oca_class! {
    /// Has a session for each input stream, that connects it to a talker's.
    pub struct SessionAgent: MediaTransportSessionAgent {
        class "MilanOcaMediaTransportSessionAgent", 1, [1, 2, 20, 0xffff, 0x00, 0x0b5e, 2200];
    }
}

record! {
    /// Whose a stream is and which of its outputs, or inputs, it is. An output's is what an
    /// input is bound to.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub struct StreamID {
        pub entity: u64,
        pub index: u16,
    }
}

impl fmt::Display for StreamID {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}:{}", self.entity, self.index)
    }
}

record! {
    /// How a stream goes over the network. The last two are in nanoseconds.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct Transport {
        pub stream_id: u64,
        pub mac_address: [u8; 6],
        pub vlan_id: u16,
        pub buffer_length: u32,
        pub presentation_time_offset: u32,
    }
}

record! {
    /// The adaptation data of an entity's network interface.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct InterfaceSettings {
        pub time_source_ono: ONo,
        pub mac_address: [u8; 6],
    }
}

record! {
    /// One of the list that is the adaptation data of a network interface's status.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct MsrpMapping {
        pub class_id: u8,
        pub priority: u8,
        pub vlan_id: u16,
    }
}

impl Default for MsrpMapping {
    /// Class A, as Milan has it unless the network says otherwise.
    fn default() -> Self {
        Self {
            class_id: 6,
            priority: 3,
            vlan_id: 2,
        }
    }
}

record! {
    /// The adaptation data of the media transport application.
    #[derive(Debug, Clone, Default, PartialEq)]
    pub struct ApplicationData {
        pub entity: u64,
        pub protocol_version: u32,
        pub certification_version: u32,
        pub redundancy_supported: bool,
        pub audio_units: Vec<AudioUnit>,
    }
}

record! {
    #[derive(Debug, Clone, Default, PartialEq)]
    pub struct AudioUnit {
        pub name: String,
        pub clock_ono: ONo,
        pub rate_selector_ono: ONo,
        pub input_ports: Interval<u16>,
        pub output_ports: Interval<u16>,
    }
}

enumeration! {
    /// Why a session that has been configured is not connected.
    pub enum Substate: u8 {
        #[default]
        Undefined = 0,
        SourceNotPresent = 1,
        ProbingSource = 2,
        ReservationError = 3,
    }
}

record! {
    /// The adaptation data of a session's status.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct SessionDetail {
        pub substate: Substate,
        pub acmp_failure_code: u8,
        pub srp_failure_bridge_id: u64,
        pub srp_failure_code: u8,
        pub msrp_accumulated_latency: u32,
    }
}

/// What a controller has asked of an input stream, and what has come of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Binding {
    pub talker: StreamID,
    /// Whether what arrives is to be used.
    pub started: bool,
    /// Whether it is arriving, and is what was expected: Milan's media locked.
    pub is_locked: bool,
    pub progress: Progress,
}

/// How far a bound input stream has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    /// Nothing has been heard of the talker.
    AwaitingTalker,
    /// The talker is being asked about its stream. `acmp_status` is its last answer, zero
    /// if there was none or it was a good one.
    Probing { acmp_status: u8 },
    /// The talker has said what its stream is, but no bandwidth is reserved for it. `code`
    /// is MSRP's reason and `bridge` where it was; both are zero until there is one.
    Unreserved {
        stream: Transport,
        bridge: u64,
        code: u8,
    },
    /// The stream can flow, and takes this many nanoseconds to arrive.
    Reserved { stream: Transport, latency: u32 },
}

/// What binds a device's input streams, numbered from zero, to talkers. A controller is
/// answered once these are done, which should be with the outcome [reported](Entity::set_input):
/// it may ask straight away.
pub trait Listener {
    /// Binds an input to a talker's stream, or another than it had. It is not started until
    /// [`set_started`](Self::set_started). This is Milan's `BIND_RX`, and as there, being
    /// bound does not mean that the talker is there.
    async fn bind(&self, input: u16, talker: StreamID) -> Result<(), Status>;

    /// Lets go of an input's talker, if it has one: Milan's `UNBIND_RX`.
    async fn unbind(&self, input: u16) -> Result<(), Status>;

    /// Starts or stops a bound input.
    async fn set_started(&self, input: u16, started: bool) -> Result<(), Status>;
}

/// One of a device's streams. Each of its channels has a port to itself.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stream {
    pub name: String,
    pub mode: MediaStreamMode,
}

/// An AAF stream of 32-bit samples.
pub fn aaf(sampling_rate: Frequency, channel_count: u16) -> MediaStreamMode {
    MediaStreamMode {
        frame_format: MediaFrameFormat::AAF,
        encoding_type: "audio/L32".into(),
        sampling_rate,
        channel_count,
        packet_time: 125e-6,
    }
}

/// What an entity is, for as long as the device is on.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Description {
    pub entity: u64,
    pub model_name: String,
    pub entity_name: String,
    pub mac_address: [u8; 6],
    pub certification_version: u32,
    pub inputs: Vec<Stream>,
    pub outputs: Vec<Stream>,
}

/// A device's Milan streams: the three objects that AES70-22 has for them.
#[derive(Debug, Clone)]
pub struct Entity {
    pub interface: Rc<NetworkInterface>,
    pub application: Rc<MediaTransportApplication>,
    pub agent: Rc<SessionAgent>,
}

fn blob(value: &impl Encode) -> Vec<u8> {
    // only a list of 65536 could fail
    value.to_bytes().unwrap_or_default()
}

fn index_of(first: MediaStreamEndpointID, index: usize) -> MediaStreamEndpointID {
    first + index as MediaStreamEndpointID
}

macro_rules! refuse {
    ($($object:ident.$method:ident.$hook:ident;)*) => {$(
        $object.$method.$hook(|_| ready(Err(Status::NotImplemented)));
    )*};
}

impl Entity {
    /// Adds the objects to a block, numbered from `first_ono`: the network interface, the
    /// media transport application and the session agent.
    pub fn add(
        device: &Device,
        block: &Block,
        first_ono: ONo,
        description: Description,
    ) -> Result<Self, AddError> {
        let interface = NetworkInterface::new("Milan Interface");
        interface.adaptation_identifier.set(ADAPTATION.into());
        interface
            .active_network_settings
            .set(blob(&InterfaceSettings {
                time_source_ono: 0,
                mac_address: description.mac_address,
            }));
        interface.status.set(NetworkInterfaceStatus {
            state: NetworkInterfaceState::Ready,
            adaptation_data: blob(&vec![MsrpMapping::default()]),
        });
        refuse! {
            interface.group_id.on_set;
            interface.target_network_settings.on_set;
        }
        let interface = device.add_at(block, first_ono, interface)?;

        let agent = SessionAgent::new("Milan Sessions");
        agent.session_type.set(ADAPTATION.into());
        refuse! { agent.adaptation_data.on_set; }

        let application = MediaTransportApplication::new(description.model_name.clone());
        describe(&application, &agent, &description, first_ono);
        let application = device.add_at(block, first_ono + 1, application)?;
        let agent = device.add_at(block, first_ono + 2, agent)?;
        Ok(Self {
            interface,
            application,
            agent,
        })
    }

    /// Has `listener` do what controllers ask of the input streams.
    pub fn listen(&self, listener: impl Listener + 'static) {
        let listener = Rc::new(listener);
        let find = {
            let agent = Rc::downgrade(&self.agent);
            move |session: MediaTransportSessionID| {
                let agent = agent.upgrade().ok_or(Status::ProcessingFailed)?;
                let statuses = agent.session_statuses.borrow();
                let status = statuses.get(&session).ok_or(Status::ParameterOutOfRange)?;
                // there are not more inputs than fit
                Ok::<_, Status>(((session - FIRST_INPUT) as u16, status.state))
            }
        };

        let (this, sessions) = (listener.clone(), find.clone());
        self.agent.configure_connection.on_call(
            move |(session, connection, endpoint, talker): (_, _, _, Vec<u8>)| {
                let (this, found) = (this.clone(), sessions(session));
                async move {
                    let (input, _) = found?;
                    if connection != CONNECTION || endpoint != session {
                        return Err(Status::ParameterOutOfRange);
                    }
                    let talker =
                        StreamID::from_bytes(&talker).map_err(|_| Status::ParameterError)?;
                    if talker.entity == 0 {
                        return Err(Status::ParameterOutOfRange);
                    }
                    this.bind(input, talker).await
                }
            },
        );

        let (this, sessions) = (listener.clone(), find.clone());
        self.agent.reset_session.on_call(move |session| {
            let (this, found) = (this.clone(), sessions(session));
            async move { this.unbind(found?.0).await }
        });

        self.agent
            .set_streaming_enabled
            .on_call(move |(session, is_enabled)| {
                let (this, found) = (listener.clone(), find(session));
                async move {
                    let (input, state) = found?;
                    if state == MediaTransportSessionState::Unconfigured {
                        return Err(Status::InvalidRequest);
                    }
                    this.set_started(input, is_enabled).await
                }
            });
    }

    /// Says how an input stream is getting on, `None` being that it is bound to nothing.
    /// Controllers are told only of what is new.
    pub fn set_input(&self, input: u16, binding: Option<Binding>) {
        let id = index_of(FIRST_INPUT, input.into());
        let (session, status, transport) = represent(id, binding.as_ref());
        let state = session.connection_states[&CONNECTION].local_endpoint_state;
        self.set_endpoint(id, transport, state);
        if let Some(old) = self
            .agent
            .sessions
            .get()
            .iter()
            .find(|s| s.id_internal == id)
            && *old != session
        {
            self.agent
                .sessions
                .update(PropertyChangeType::ItemChanged, |all| {
                    all.iter_mut()
                        .filter(|s| s.id_internal == id)
                        .for_each(|s| *s = session.clone());
                });
        }
        set_entry(&self.agent.session_statuses, id, status);
    }

    /// Says how an output stream goes over the network, `None` until it is known, and
    /// whether it is being sent.
    pub fn set_output(&self, output: u16, stream: Option<Transport>, is_streaming: bool) {
        let id = index_of(FIRST_OUTPUT, output.into());
        self.set_endpoint(id, stream, endpoint_state(stream.is_some(), is_streaming));
    }

    fn set_endpoint(
        &self,
        id: MediaStreamEndpointID,
        transport: Option<Transport>,
        state: MediaStreamEndpointState,
    ) {
        let data = blob(&transport.unwrap_or_default());
        let endpoints = &self.application.endpoints;
        let position = endpoints
            .borrow()
            .iter()
            .position(|e| e.id_internal == id && e.adaptation_data != data);
        if let Some(index) = position {
            endpoints.update(PropertyChangeType::ItemChanged, |all| {
                all[index].adaptation_data = data
            });
        }
        let status = MediaStreamEndpointStatus {
            state,
            error_code: 0,
        };
        set_entry(&self.application.endpoint_statuses, id, status);
    }
}

/// Changes what a map has for a key that it has already.
fn set_entry<V: Encode + Decode + Clone + PartialEq + 'static>(
    map: &crate::Property<BTreeMap<u32, V>>,
    key: u32,
    value: V,
) {
    if map.borrow().get(&key).is_some_and(|old| *old != value) {
        map.update(PropertyChangeType::ItemChanged, |map| {
            map.insert(key, value)
        });
    }
}

fn endpoint_state(is_known: bool, is_flowing: bool) -> MediaStreamEndpointState {
    match (is_known, is_flowing) {
        (false, _) => MediaStreamEndpointState::NotReady,
        (true, false) => MediaStreamEndpointState::Ready,
        (true, true) => MediaStreamEndpointState::Running,
    }
}

/// A binding as AES70-22 has it: a session, its status, and the endpoint's adaptation data.
fn represent(
    id: MediaStreamEndpointID,
    binding: Option<&Binding>,
) -> (
    MediaTransportSession,
    MediaTransportSessionStatus,
    Option<Transport>,
) {
    use MediaTransportSessionState::*;
    let mut detail = SessionDetail::default();
    let mut transport = None;
    let state = match binding.map(|binding| binding.progress) {
        None => Unconfigured,
        Some(Progress::AwaitingTalker) => {
            detail.substate = Substate::SourceNotPresent;
            Configured
        }
        Some(Progress::Probing { acmp_status }) => {
            detail.substate = Substate::ProbingSource;
            detail.acmp_failure_code = acmp_status;
            Configured
        }
        Some(Progress::Unreserved {
            stream,
            bridge,
            code,
        }) => {
            transport = Some(stream);
            detail.substate = Substate::ReservationError;
            detail.srp_failure_bridge_id = bridge;
            detail.srp_failure_code = code;
            Configured
        }
        Some(Progress::Reserved { stream, latency }) => {
            transport = Some(stream);
            detail.msrp_accumulated_latency = latency;
            ConnectedStreaming
        }
    };
    let is_locked = binding.is_some_and(|binding| binding.is_locked);
    let session = MediaTransportSession {
        id_internal: id,
        streaming_enabled: binding.is_some_and(|binding| binding.started),
        connections: vec![MediaTransportSessionConnection {
            id: CONNECTION,
            local_endpoint_id: id,
            remote_endpoint_id: blob(&binding.map(|b| b.talker).unwrap_or_default()),
        }],
        connection_states: BTreeMap::from([(
            CONNECTION,
            MediaTransportSessionConnectionState {
                local_endpoint_state: endpoint_state(transport.is_some(), is_locked),
                remote_endpoint_state: MediaStreamEndpointState::Unknown,
            },
        )]),
        ..Default::default()
    };
    let status = MediaTransportSessionStatus {
        state,
        adaptation_data: blob(&detail),
    };
    (session, status, transport)
}

/// Fills in what never changes, and what everything is to begin with.
fn describe(
    application: &MediaTransportApplication,
    agent: &SessionAgent,
    description: &Description,
    first_ono: ONo,
) {
    type Direction = MediaStreamModeCapabilityDirection;
    let mut capabilities: Vec<(MediaStreamMode, Direction)> = Vec::new();
    let mut endpoints = Vec::new();
    let mut ports = Vec::new();
    // a port's direction is as the application sees it: what comes in goes out of it
    for (streams, first, direction, port_direction, flag) in [
        (
            &description.inputs,
            FIRST_INPUT,
            IODirection::Input,
            IODirection::Output,
            Direction::INPUT,
        ),
        (
            &description.outputs,
            FIRST_OUTPUT,
            IODirection::Output,
            IODirection::Input,
            Direction::OUTPUT,
        ),
    ] {
        let mut next_port = 1;
        for (index, stream) in streams.iter().enumerate() {
            let known = capabilities
                .iter()
                .position(|(mode, _)| *mode == stream.mode);
            let capability = known.unwrap_or_else(|| {
                capabilities.push((stream.mode.clone(), Direction::default()));
                capabilities.len() - 1
            });
            capabilities[capability].1 = capabilities[capability].1 | flag;

            let mut channel_map = Vec::new();
            for channel in 1..=stream.mode.channel_count {
                let id = PortID {
                    direction: port_direction,
                    index: next_port,
                };
                next_port += 1;
                channel_map.push((channel, id));
                ports.push(Port {
                    owner: first_ono + 1,
                    id,
                    role: alloc::format!("{} {channel}", stream.name),
                });
            }
            endpoints.push(MediaStreamEndpoint {
                id_internal: index_of(first, index),
                id_external: blob(&StreamID {
                    entity: description.entity,
                    index: index as u16,
                }),
                direction,
                user_label: stream.name.clone(),
                network_assignment_ids: vec![1],
                stream_mode_capability_ids: vec![capability as ID16 + 1],
                channel_map,
                current_stream_mode: stream.mode.clone(),
                stream_cast_mode: MediaStreamCastMode::Multicast,
                adaptation_data: blob(&Transport::default()),
                ..Default::default()
            });
        }
    }
    let range = |direction| {
        let count = ports
            .iter()
            .filter(|p: &&Port| p.id.direction == direction)
            .count();
        Interval {
            min: count.min(1) as u16,
            max: count as u16,
            ..Default::default()
        }
    };

    application.label.set(description.entity_name.clone());
    application
        .network_interface_assignments
        .set(vec![NetworkInterfaceAssignment {
            id: 1,
            network_interface_ono: first_ono,
            ..Default::default()
        }]);
    application.adaptation_identifier.set(ADAPTATION.into());
    application.adaptation_data.set(blob(&ApplicationData {
        entity: description.entity,
        protocol_version: 1,
        certification_version: description.certification_version,
        redundancy_supported: false,
        audio_units: vec![AudioUnit {
            name: description.entity_name.clone(),
            input_ports: range(IODirection::Input),
            output_ports: range(IODirection::Output),
            ..Default::default()
        }],
    }));
    let count = |streams: &[Stream]| streams.len() as u16;
    application
        .max_input_endpoints
        .set(count(&description.inputs));
    application
        .max_output_endpoints
        .set(count(&description.outputs));
    let channels = endpoints
        .iter()
        .map(|e| e.current_stream_mode.channel_count);
    application
        .max_channels_per_endpoint
        .set(channels.max().unwrap_or(0));
    application.media_stream_mode_capabilities.set(
        capabilities
            .into_iter()
            .zip(1..)
            .map(|((mode, direction), id)| MediaStreamModeCapability {
                id,
                direction,
                frame_format_list: vec![mode.frame_format],
                encoding_type_list: vec![mode.encoding_type.to_owned()],
                sampling_rate_list: vec![mode.sampling_rate],
                channel_count_list: vec![mode.channel_count],
                packet_time_list: vec![mode.packet_time],
                ..Default::default()
            })
            .collect(),
    );
    application.endpoint_statuses.set(
        endpoints
            .iter()
            .map(|endpoint| {
                let status = MediaStreamEndpointStatus {
                    state: MediaStreamEndpointState::NotReady,
                    error_code: 0,
                };
                (endpoint.id_internal, status)
            })
            .collect(),
    );
    application
        .transport_session_control_agent_onos
        .set(vec![first_ono + 2]);

    let inputs = endpoints
        .iter()
        .filter(|endpoint| endpoint.direction == IODirection::Input)
        .map(|endpoint| represent(endpoint.id_internal, None));
    let (sessions, statuses) = inputs
        .map(|(session, status, _)| (session.clone(), (session.id_internal, status)))
        .unzip();
    agent.sessions.set(sessions);
    agent.session_statuses.set(statuses);
    application.ports.set(ports);
    application.endpoints.set(endpoints);

    // what is fixed in a Milan device, and so cannot be set
    refuse! {
        application.network_interface_assignments.on_set;
        application.adaptation_data.on_set;
        application.port_clock_map.on_set;
        application.set_port_clock_map_entry.on_call;
        application.delete_port_clock_map_entry.on_call;
        application.transport_timing_parameters.on_set;
        application.alignment_level_limits.on_set;
        application.media_stream_mode_capabilities.on_set;
        application.transport_session_control_agent_onos.on_set;
    }
}
