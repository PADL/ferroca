//! AES70-21: connecting the streams of an AES67 device with OCA.
//!
//! [`Endpoints`] are a device's AES67 streams as controllers see them. A controller gives an
//! endpoint the SDP of a stream, and then has it connect and start; [`Streams`], which the
//! device supplies, does so. The device says how that goes with [`Endpoints::set_error`],
//! [`Endpoints::halt`] and [`Endpoints::on_count`].
//!
//! Two more things are optional: a [`Registry`] of the streams that the device knows of, for
//! controllers to choose from, and a [`Clock`] that says how it keeps to PTP.
//!
//! AES70-21 is a draft, and this may change with it: SwiftOCA is what it is kept the same as.
//! Left to the device are changing which channel goes to which port, and giving an endpoint
//! its addresses other than by SDP. There is no session agent, as only SIP needs one.

mod registry;

pub use registry::*;

use crate::classes::{Block, MediaTransportApplication, NetworkInterface};
use crate::cm4::{self, LastCounts, blob, refuse, set_entry};
pub use crate::cm4::{CounterKind, Endpoint, Stream, input_counter, output_counter};
pub use crate::counters::CounterSetOwner;
pub use crate::media_clock::{Clock, Ptp};
use crate::types::*;
use crate::wire::Decode;
use crate::{AddError, Device, Operation, Property};
use alloc::rc::{Rc, Weak};
use alloc::string::{String, ToString};
use alloc::{vec, vec::Vec};
use core::net::Ipv4Addr;
use futures_util::future::ready;

/// What says that this adaptation is in use.
pub const ADAPTATION: &str = "OcaAes67";

type EndpointMode = (MediaStreamEndpointID, MediaStreamMode);

oca_class! {
    /// Has the endpoints, and connects them.
    pub struct Application: MediaTransportApplication {
        class "Aes67OcaMediaTransportApplication", 1, [1, 7, 1, 0xffff, 0x00, 0x0b5e, 2100];
        property stream_source_registry_ono: Property<ONo> = 1, get 3, set 4;
        /// Takes `endpoint_id`, `stream_mode`; returns `buffering_time_range`,
        /// `processing_time_range`.
        read get_endpoint_delay_constraints: Operation<EndpointMode, (Interval<TimeInterval>, Interval<TimeInterval>), 2, 2> = 1;
        /// Takes `endpoint_id`, `stream_mode`; returns `range`, `list`.
        read get_presentation_time_offset_constraints: Operation<EndpointMode, (Interval<TimeInterval>, Vec<TimeInterval>), 2, 2> = 2;
        /// Takes `endpoint_id`, `sdp_string`, `media_id_type`, `media_id`; returns nothing.
        write configure_endpoint_from_sdp: Operation<(MediaStreamEndpointID, String, MediaIDType, String), (), 4, 0> = 5;
    }
}

enumeration! {
    /// How a stream is picked out of an SDP that has several.
    pub enum MediaIDType: u8 {
        /// It has only one.
        #[default]
        None = 0,
        /// By its place, from 1.
        Ordinal = 1,
        /// By its `a=label`.
        Label = 2,
        /// By its `a=mid`.
        Mid = 3,
        /// By its UDP port.
        PortNo = 4,
        /// By its address and port, as `239.1.2.3:5004`.
        TransportAddress4 = 5,
        /// By an IPv6 address, of which AES67 has none.
        TransportAddress6 = 6,
    }
}

flags! {
    pub struct TransmissionCapabilities: u16 {
        UNICAST = 0x1;
        MULTICAST = 0x2;
        INSECURE = 0x4;
        DEFAULT_SECURITY = 0x8;
    }
}

record! {
    /// How an endpoint uses one network. The device chooses a `dscp` or `cos` of -1.
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct IPParameters {
        pub network_assignment_id: ID16,
        pub source_address: String,
        pub destination_address: String,
        pub time_to_live: u8,
        pub source_port: u16,
        pub destination_port: u16,
        pub dscp: i8,
        pub cos: i8,
    }
}

record! {
    /// The adaptation data of an endpoint. The last three are as a controller gave them, but
    /// an output that is connected has an SDP of its own.
    #[derive(Debug, Clone, Default, PartialEq)]
    pub struct EndpointData {
        pub ip_parameters: Vec<IPParameters>,
        pub payload_type: u8,
        pub rtp_timestamp_offset: u32,
        pub time_skew_max_tolerated: TimeInterval,
        pub remote_endpoint_name: Vec<u8>,
        pub remote_control_type: String,
        pub transmission_capabilities: TransmissionCapabilities,
        pub presentation_time_offset: TimeInterval,
        pub media_info: String,
        pub active_sdp: String,
        pub media_id_type: MediaIDType,
        pub media_id: String,
    }
}

/// How a stream goes over the network.
#[derive(Debug, Clone, PartialEq)]
pub struct Flow {
    pub mode: MediaStreamMode,
    /// Unspecified where it is not known.
    pub source: Ipv4Addr,
    pub source_port: u16,
    /// A group, or a receiver.
    pub destination: Ipv4Addr,
    pub destination_port: u16,
    pub time_to_live: u8,
    pub payload_type: u8,
    /// How far ahead of the PTP clock's its timestamps are, in samples: the SDP's `mediaclk`.
    pub timestamp_offset: u32,
}

impl Flow {
    fn cast_mode(&self) -> MediaStreamCastMode {
        match self.destination.is_multicast() {
            true => MediaStreamCastMode::Multicast,
            false => MediaStreamCastMode::Unicast,
        }
    }
}

/// What a controller has a device's streams do. It is answered once these are done.
///
/// One is asked at a time. If one takes too long it is dropped where it waits, and so may be
/// asked again for what it has done already, which is then to succeed.
pub trait Streams {
    /// Has an endpoint be for the stream that `sdp` describes. If that is refused, whatever
    /// the endpoint is doing it goes on with; if not, it is disconnected from it. Nothing is
    /// to be received or sent until the controller asks for that. There is only one stream in
    /// `sdp`: any others that the controller's had are left out of it.
    ///
    /// Refuse what is not SDP with [`BadFormat`](Status::BadFormat) and a stream that the
    /// endpoint cannot carry with [`ParameterError`](Status::ParameterError).
    async fn configure(&self, endpoint: Endpoint, sdp: &str) -> Result<Flow, Status>;

    /// Disconnects an endpoint and forgets what its stream was.
    async fn clear(&self, endpoint: Endpoint) -> Result<(), Status>;

    /// Opens an endpoint's connection: an input joins its group, but nothing is heard yet. An
    /// output has nothing to send yet but says what its SDP is, for receivers.
    async fn connect(&self, endpoint: Endpoint) -> Result<Option<String>, Status>;

    /// Has a connected endpoint's audio flow or, still connected, stop.
    async fn set_started(&self, endpoint: Endpoint, started: bool) -> Result<(), Status>;

    /// Closes an endpoint's connection, whether or not it is started.
    async fn disconnect(&self, endpoint: Endpoint) -> Result<(), Status>;

    /// Has each of an input's ports, in order, be given a channel of its stream, numbered from zero, or none.
    /// This is asked when a controller does, and when the stream that an input is configured for has
    /// another number of channels than the last, but only if the device's
    /// [`Description`] has `input_channel_counts`. It holds until it is asked again.
    async fn map_channels(&self, _input: u16, _sources: &[Option<u16>]) -> Result<(), Status> {
        Err(Status::NotImplemented)
    }

    /// Has an input's samples be played this long after their timestamps, in seconds. This is asked
    /// whatever the input is doing, but only if the device's [`Description`] has
    /// `input_presentation_time_offsets`, and only for what is between them.
    ///
    /// Refuse what is too short for the input's stream with [`ParameterError`](Status::ParameterError).
    async fn set_presentation_time_offset(
        &self,
        _input: u16,
        _offset: TimeInterval,
    ) -> Result<(), Status> {
        Err(Status::NotImplemented)
    }
}

/// A stream of 24-bit samples in packets of `packet_time`, in seconds.
pub fn l24(
    sampling_rate: Frequency,
    channel_count: u16,
    packet_time: TimeInterval,
) -> MediaStreamMode {
    MediaStreamMode {
        frame_format: MediaFrameFormat::RTP,
        encoding_type: "audio/L24".into(),
        sampling_rate,
        channel_count,
        packet_time,
    }
}

/// What a device's streams are, for as long as it is on.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Description {
    /// The application's label.
    pub name: String,
    /// The network interface's name in the operating system.
    pub interface: String,
    pub settings: IP4NetworkSettings,
    /// Each has as many ports as its mode has channels.
    pub inputs: Vec<Stream>,
    pub outputs: Vec<Stream>,
    /// How many channels an input's stream may have, if that is not only what its mode has. Controllers
    /// then choose which go to its ports: see [`Streams::map_channels`].
    pub input_channel_counts: Vec<u16>,
    pub transmission_capabilities: TransmissionCapabilities,
    /// How long after its timestamp a sample is played, in seconds: AES67's link offset.
    pub presentation_time_offset: TimeInterval,
    /// The least and the most that controllers can make that for an input, if they can. They do it by
    /// setting the endpoint's adaptation data, in which nothing else can be changed.
    pub input_presentation_time_offsets: Option<(TimeInterval, TimeInterval)>,
}

/// A device's AES67 streams, and the two objects that there are for them.
#[derive(Debug, Clone)]
pub struct Endpoints {
    pub interface: Rc<NetworkInterface>,
    pub application: Rc<Application>,
    last_counts: Rc<LastCounts>,
    /// The first of each input's ports, and after the last one's, if their channels can be mapped.
    input_ports: Rc<[u16]>,
    input_offsets: Option<(TimeInterval, TimeInterval)>,
}

impl Endpoints {
    /// Adds the objects to a block, numbered from `first_ono`: the network interface and the
    /// media transport application.
    pub fn add(
        device: &Device,
        block: &Block,
        first_ono: ONo,
        description: Description,
    ) -> Result<Self, AddError> {
        let interface = NetworkInterface::new("AES67 Interface");
        interface
            .system_io_interface_name
            .set(description.interface.clone());
        interface.adaptation_identifier.set("OcaIP4".into());
        interface
            .active_network_settings
            .set(blob(&description.settings));
        interface.status.set(NetworkInterfaceStatus {
            state: NetworkInterfaceState::Ready,
            adaptation_data: Vec::new(),
        });
        refuse! {
            interface.system_io_interface_name.on_set;
            interface.group_id.on_set;
            interface.target_network_settings.on_set;
        }
        let interface = device.add_numbered(block, first_ono, interface)?;

        let application = Application::new("AES67 Streams");
        cm4::describe(
            &application,
            (first_ono + 1, first_ono),
            &description.inputs,
            &description.outputs,
            |_, stream| stream.name.clone().into_bytes(),
            &blob(&EndpointData {
                transmission_capabilities: description.transmission_capabilities,
                presentation_time_offset: description.presentation_time_offset,
                ..Default::default()
            }),
        );
        let input_ports = match description.input_channel_counts.is_empty() {
            true => Rc::default(),
            false => {
                cm4::vary_input_channels(&application, &description.input_channel_counts);
                let counts = description
                    .inputs
                    .iter()
                    .map(|stream| stream.mode.channel_count);
                let ends = counts.scan(1, |end, count| {
                    *end += count;
                    Some(*end)
                });
                core::iter::once(1).chain(ends).collect()
            }
        };
        application.label.set(description.name);
        application.adaptation_identifier.set(ADAPTATION.into());
        refuse! { application.stream_source_registry_ono.on_set; }
        let application = device.add_numbered(block, first_ono + 1, application)?;

        let this = Self {
            interface,
            application,
            last_counts: Rc::default(),
            input_ports,
            input_offsets: description.input_presentation_time_offsets,
        };
        this.answer_about_offsets(description.presentation_time_offset);
        Ok(this)
    }

    /// Has `streams` do what controllers ask.
    pub fn control(&self, streams: impl Streams + 'static) {
        let control = Rc::new(Control {
            application: Rc::downgrade(&self.application),
            streams,
            input_ports: self.input_ports.clone(),
            input_offsets: self.input_offsets,
        });
        let this = control.clone();
        if self.input_offsets.is_some() {
            let this = control.clone();
            self.application
                .set_endpoint_adaptation_data
                .on_call(move |(id, data)| {
                    let this = this.clone();
                    async move { this.set_data(id, &data).await }
                });
        }
        if !self.input_ports.is_empty() {
            let this = control.clone();
            self.application
                .set_endpoint_channel_map
                .on_call(move |(id, map)| {
                    let this = this.clone();
                    async move { this.map_channels(id, map).await }
                });
        }
        self.application
            .configure_endpoint_from_sdp
            .on_call(move |(id, sdp, kind, media)| {
                let this = this.clone();
                async move { this.configure(id, sdp, kind, media).await }
            });
        self.application
            .apply_endpoint_command
            .on_call(move |(id, command)| {
                let this = control.clone();
                async move { this.apply(id, command).await }
            });
    }

    /// Has controllers look in `registry` for streams to receive.
    pub fn set_registry(&self, registry: &Registry) {
        let ono = &self.application.stream_source_registry_ono;
        ono.set(registry.ono());
    }

    /// Has every endpoint go by `clock`, and be able to have any of its rates.
    pub fn set_clock(&self, clock: &Clock) {
        cm4::set_clock(&self.application, clock);
    }

    /// Says that the clock's rate is another, and so each endpoint's.
    pub fn set_sampling_rate(&self, rate: Frequency) {
        let changed = PropertyChangeType::CurrentChanged;
        self.application.endpoints.update(changed, |all| {
            for endpoint in all {
                endpoint.current_stream_mode.sampling_rate = rate;
            }
        });
    }

    /// Says that the SDP of a connected output is no longer what it was, as when its clock
    /// follows another.
    pub fn set_sdp(&self, output: u16, sdp: String) {
        let id = Endpoint::Output(output).id();
        edit_data(&self.application, id, |data| {
            if !data.active_sdp.is_empty() {
                data.active_sdp = sdp;
            }
        });
    }

    /// Gives an endpoint that is not connected a stream, or none, without a controller asking:
    /// where an output sends unless it is told otherwise.
    pub fn set_flow(&self, endpoint: Endpoint, flow: Option<Flow>) {
        show_flow(&self.application, endpoint.id(), flow, |data| {
            forget_sdp(data)
        });
    }

    /// Says what last went wrong with an endpoint that carries on, in the device's own codes,
    /// or with zero that all is well again: that an input's stream has been interrupted, say.
    pub fn set_error(&self, endpoint: Endpoint, error_code: u16) {
        if let Some(status) = self.status(endpoint) {
            show_status(&self.application, endpoint.id(), status.state, error_code);
        }
    }

    /// Says that an endpoint has failed, and does nothing until a controller sets it ready.
    pub fn halt(&self, endpoint: Endpoint, error_code: u16) {
        let halted = MediaStreamEndpointState::ErrorHalt;
        show_status(&self.application, endpoint.id(), halted, error_code);
    }

    /// How an endpoint is doing, if there is one.
    pub fn status(&self, endpoint: Endpoint) -> Option<MediaStreamEndpointStatus> {
        let statuses = self.application.endpoint_statuses.borrow();
        statuses.get(&endpoint.id()).cloned()
    }

    /// Has `count` say what an endpoint has counted since the device started: always the same
    /// kinds, and what it cannot count left out. It is only asked when a controller wants to know,
    /// or has attached a [`CounterNotifier`](crate::classes::CounterNotifier) that does, and is to
    /// answer at once. Controllers see how much it is since they reset it, and are told of it only
    /// as their notifiers have it, of which the device adds as many as it likes.
    pub fn on_count(&self, count: impl Fn(Endpoint) -> Vec<(CounterKind, u64)> + 'static) {
        cm4::on_count(&self.application, &self.last_counts, count);
    }

    /// Says what an endpoint has counted, as [`on_count`](Self::on_count) has it, for a device that
    /// cannot say at once when it is asked.
    pub fn set_counters(&self, endpoint: Endpoint, counts: &[(CounterKind, u64)]) {
        cm4::set_counters(&self.application, &self.last_counts, endpoint, counts);
    }

    /// An output's offset is fixed, and an input's may be, whatever the stream.
    fn answer_about_offsets(&self, offset: TimeInterval) {
        let application = Rc::downgrade(&self.application);
        let input_offsets = self.input_offsets;
        self.application
            .get_presentation_time_offset_constraints
            .on_call(move |(id, _)| {
                ready(find(&application, id).map(|_| {
                    let is_input = matches!(Endpoint::from_id(id), Endpoint::Input(_));
                    let variable = input_offsets.filter(|_| is_input);
                    let (min, max) = variable.unwrap_or((offset, offset));
                    let range = Interval {
                        min,
                        max,
                        bounds: IntervalBounds::MIN_INCLUSIVE | IntervalBounds::MAX_INCLUSIVE,
                    };
                    let list = if variable.is_some() {
                        vec![]
                    } else {
                        vec![offset]
                    };
                    (range, list)
                }))
            });
    }
}

struct Control<S> {
    application: Weak<Application>,
    streams: S,
    input_ports: Rc<[u16]>,
    input_offsets: Option<(TimeInterval, TimeInterval)>,
}

fn channel_count(application: &Application, id: MediaStreamEndpointID) -> u16 {
    let endpoints = application.endpoints.borrow();
    let endpoint = endpoints.iter().find(|one| one.id_internal == id);
    endpoint.map_or(0, |one| one.current_stream_mode.channel_count)
}

impl<S: Streams> Control<S> {
    async fn configure(
        &self,
        id: MediaStreamEndpointID,
        sdp: String,
        kind: MediaIDType,
        media: String,
    ) -> Result<(), Status> {
        let (application, _) = find(&self.application, id)?;
        let endpoint = Endpoint::from_id(id);
        let flow = if sdp.is_empty() {
            self.streams.clear(endpoint).await?;
            None
        } else {
            let chosen = select_media(&sdp, kind, &media)?;
            Some(self.streams.configure(endpoint, &chosen).await?)
        };
        let is_cleared = flow.is_none();
        let count = flow.as_ref().map(|flow| flow.mode.channel_count);
        let is_other = count.is_some_and(|count| count != channel_count(&application, id));
        show_flow(&application, id, flow, |data| {
            forget_sdp(data);
            if !is_cleared {
                data.active_sdp = sdp;
                data.media_id_type = kind;
                data.media_id = media;
            }
        });
        if let (true, Some(count), Endpoint::Input(input)) = (is_other, count, endpoint)
            && let Some(ports) = self.ports(input)
        {
            // the first of its channels, and the last again if there are more ports
            let map = ports.enumerate().map(|(channel, index)| {
                let direction = IODirection::Output;
                (count.min(channel as u16 + 1), PortID { direction, index })
            });
            self.map_channels(id, map.collect()).await?;
        }
        Ok(())
    }

    /// Only an input's offset can be changed: the rest is to be as it was, or not there.
    async fn set_data(&self, id: MediaStreamEndpointID, data: &[u8]) -> Result<(), Status> {
        let (application, _) = find(&self.application, id)?;
        let (Endpoint::Input(input), Some((least, most))) =
            (Endpoint::from_id(id), self.input_offsets)
        else {
            return Err(Status::NotImplemented);
        };
        let wanted = EndpointData::from_bytes(data).map_err(|_| Status::BadFormat)?;
        let offset = wanted.presentation_time_offset;
        let now = endpoint_data(&application, id);
        let is_same = |data: EndpointData| {
            wanted
                == EndpointData {
                    presentation_time_offset: offset,
                    ..data
                }
        };
        if !is_same(now.clone()) && !is_same(EndpointData::default()) {
            return Err(Status::ParameterError);
        }
        // which NaN is not
        if !(least..=most).contains(&offset) {
            return Err(Status::ParameterOutOfRange);
        }
        if offset != now.presentation_time_offset {
            self.streams
                .set_presentation_time_offset(input, offset)
                .await?;
            edit_data(&application, id, |data| {
                data.presentation_time_offset = offset
            });
        }
        Ok(())
    }

    /// Those of an input whose channels can be mapped.
    fn ports(&self, input: u16) -> Option<core::ops::Range<u16>> {
        let input = usize::from(input);
        Some(*self.input_ports.get(input)?..*self.input_ports.get(input + 1)?)
    }

    async fn map_channels(
        &self,
        id: MediaStreamEndpointID,
        map: Vec<(u16, PortID)>,
    ) -> Result<(), Status> {
        let (application, _) = find(&self.application, id)?;
        let Endpoint::Input(input) = Endpoint::from_id(id) else {
            return Err(Status::NotImplemented);
        };
        let ports = self.ports(input).ok_or(Status::NotImplemented)?;
        let count = channel_count(&application, id);
        let mut sources = vec![None; ports.len()];
        for (channel, port) in &map {
            // which is the network's output, as the application sees it
            let is_ours = port.direction == IODirection::Output && ports.contains(&port.index);
            if !is_ours || !(1..=count).contains(channel) {
                return Err(Status::ParameterOutOfRange);
            }
            let source = &mut sources[usize::from(port.index - ports.start)];
            if source.replace(channel - 1).is_some() {
                return Err(Status::ParameterError);
            }
        }
        self.streams.map_channels(input, &sources).await?;
        cm4::edit_endpoint(&application, id, |endpoint| endpoint.channel_map = map);
        Ok(())
    }

    async fn apply(
        &self,
        id: MediaStreamEndpointID,
        command: MediaStreamEndpointCommand,
    ) -> Result<(), Status> {
        use MediaStreamEndpointCommand as Command;
        use MediaStreamEndpointState::*;
        let (application, state) = find(&self.application, id)?;
        let endpoint = Endpoint::from_id(id);
        let show = |state| show_status(&application, id, state, 0);
        // what has been done already succeeds
        match (command, state) {
            (Command::None, _) => {}
            (_, Unknown | NotReady) => return Err(Status::InvalidRequest),
            (Command::SetReady | Command::Disconnect | Command::StopAndDisconnect, Ready) => {}
            // disconnected even after an error, as the device may have left it half open
            (Command::SetReady, _)
            | (Command::Disconnect | Command::StopAndDisconnect, Connected | Running) => {
                self.streams.disconnect(endpoint).await?;
                if let Endpoint::Output(_) = endpoint {
                    edit_data(&application, id, forget_sdp);
                }
                show(Ready);
            }
            (_, ErrorHalt) => return Err(Status::InvalidRequest),
            (Command::Connect | Command::ConnectAndStart, Ready) => {
                let sdp = self.streams.connect(endpoint).await?;
                let is_started = command == Command::ConnectAndStart;
                if is_started && let Err(status) = self.streams.set_started(endpoint, true).await {
                    // it is why it did not start that the controller should hear
                    let _ = self.streams.disconnect(endpoint).await;
                    return Err(status);
                }
                if let Some(sdp) = sdp {
                    edit_data(&application, id, |data| {
                        forget_sdp(data);
                        data.active_sdp = sdp;
                    });
                }
                show(if is_started { Running } else { Connected });
            }
            (Command::Start | Command::ConnectAndStart, Connected) => {
                self.streams.set_started(endpoint, true).await?;
                show(Running);
            }
            (Command::Stop, Running) => {
                self.streams.set_started(endpoint, false).await?;
                show(Connected);
            }
            (Command::Start, Ready) => return Err(Status::InvalidRequest),
            (Command::Connect | Command::Start | Command::ConnectAndStart, Running)
            | (Command::Connect, Connected)
            | (Command::Stop, Ready | Connected) => {}
        }
        Ok(())
    }
}

/// The application, and the state of its endpoint that has an ID.
fn find(
    application: &Weak<Application>,
    id: MediaStreamEndpointID,
) -> Result<(Rc<Application>, MediaStreamEndpointState), Status> {
    let application = application.upgrade().ok_or(Status::ProcessingFailed)?;
    let status = application.endpoint_statuses.borrow().get(&id).cloned();
    let state = status.ok_or(Status::ParameterOutOfRange)?.state;
    Ok((application, state))
}

fn show_status(
    application: &Application,
    id: MediaStreamEndpointID,
    state: MediaStreamEndpointState,
    error_code: u16,
) {
    let status = MediaStreamEndpointStatus { state, error_code };
    set_entry(&application.endpoint_statuses, id, status);
}

fn edit_data(
    application: &Application,
    id: MediaStreamEndpointID,
    edit: impl FnOnce(&mut EndpointData),
) {
    cm4::edit_endpoint(application, id, |endpoint| {
        edit_endpoint_data(endpoint, edit)
    });
}

pub(crate) fn endpoint_data(application: &Application, id: MediaStreamEndpointID) -> EndpointData {
    let endpoints = application.endpoints.borrow();
    let endpoint = endpoints.iter().find(|one| one.id_internal == id);
    let data = endpoint.and_then(|one| EndpointData::from_bytes(&one.adaptation_data).ok());
    data.unwrap_or_default()
}

fn edit_endpoint_data(endpoint: &mut MediaStreamEndpoint, edit: impl FnOnce(&mut EndpointData)) {
    // only this module writes it
    let mut data = EndpointData::from_bytes(&endpoint.adaptation_data).unwrap_or_default();
    edit(&mut data);
    endpoint.adaptation_data = blob(&data);
}

fn forget_sdp(data: &mut EndpointData) {
    data.active_sdp.clear();
    data.media_id_type = MediaIDType::None;
    data.media_id.clear();
}

/// Has an endpoint be ready for a stream, or not ready for want of one.
fn show_flow(
    application: &Application,
    id: MediaStreamEndpointID,
    flow: Option<Flow>,
    edit: impl FnOnce(&mut EndpointData),
) {
    let state = match flow {
        Some(_) => MediaStreamEndpointState::Ready,
        None => MediaStreamEndpointState::NotReady,
    };
    cm4::edit_endpoint(application, id, |endpoint| {
        edit_endpoint_data(endpoint, |data| {
            data.ip_parameters.clear();
            data.payload_type = 0;
            data.rtp_timestamp_offset = 0;
            if let Some(flow) = &flow {
                let is_known = !flow.source.is_unspecified();
                data.ip_parameters.push(IPParameters {
                    network_assignment_id: 1,
                    source_address: if is_known {
                        flow.source.to_string()
                    } else {
                        String::new()
                    },
                    destination_address: flow.destination.to_string(),
                    time_to_live: flow.time_to_live,
                    source_port: flow.source_port,
                    destination_port: flow.destination_port,
                    dscp: -1,
                    cos: -1,
                });
                data.payload_type = flow.payload_type;
                data.rtp_timestamp_offset = flow.timestamp_offset;
            }
            edit(data);
        });
        if let Some(flow) = flow {
            endpoint.stream_cast_mode = flow.cast_mode();
            endpoint.current_stream_mode = flow.mode;
        }
    });
    show_status(application, id, state, 0);
}

/// The SDP of one of the streams in `sdp`: the only one that has the `id` which a controller
/// gives. This reads no more of it than it needs to for that.
pub(crate) fn select_media(sdp: &str, kind: MediaIDType, id: &str) -> Result<String, Status> {
    #[derive(Default)]
    struct Media<'a> {
        lines: Vec<&'a str>,
        port: Option<u16>,
        address: Option<Ipv4Addr>,
        label: Option<&'a str>,
        mid: Option<&'a str>,
    }

    // IN IP4 239.1.2.3/32
    let address = |line: &str| {
        let address = line.strip_prefix("IN IP4 ")?.split('/').next()?;
        address.trim().parse::<Ipv4Addr>().ok()
    };
    if sdp.lines().next().map(str::trim_end) != Some("v=0") {
        return Err(Status::BadFormat);
    }
    let mut session = Media::default();
    let mut all: Vec<Media<'_>> = Vec::new();
    for whole in sdp.split_inclusive('\n') {
        let line = whole.trim_end();
        if let Some(line) = line.strip_prefix("m=") {
            // audio 5004 RTP/AVP 96, and a port may say how many, as 5004/1
            let port = line
                .split(' ')
                .nth(1)
                .and_then(|port| port.split('/').next());
            all.push(Media {
                port: port.and_then(|port| port.parse().ok()),
                address: session.address,
                ..Default::default()
            });
        }
        let media = all.last_mut().unwrap_or(&mut session);
        media.lines.push(whole);
        if let Some(line) = line.strip_prefix("c=") {
            media.address = address(line);
        } else if let Some(label) = line.strip_prefix("a=label:") {
            media.label = Some(label);
        } else if let Some(mid) = line.strip_prefix("a=mid:") {
            media.mid = Some(mid);
        }
    }
    if all.is_empty() {
        return Err(Status::BadFormat);
    }

    let is_wanted = |index: usize, media: &Media<'_>| match kind {
        MediaIDType::None => true,
        MediaIDType::Ordinal => id.parse() == Ok(index + 1),
        MediaIDType::Label => media.label == Some(id),
        MediaIDType::Mid => media.mid == Some(id),
        MediaIDType::PortNo => media.port.is_some() && id.parse().ok() == media.port,
        MediaIDType::TransportAddress4 => id.rsplit_once(':').is_some_and(|(address, port)| {
            let (address, port) = (address.parse().ok(), port.parse().ok());
            address.is_some() && port.is_some() && (address, port) == (media.address, media.port)
        }),
        MediaIDType::TransportAddress6 => false,
    };
    let mut wanted = (0..)
        .zip(&all)
        .filter(|(index, media)| is_wanted(*index, media));
    let (Some((_, media)), None) = (wanted.next(), wanted.next()) else {
        return Err(Status::ParameterError);
    };
    // a group is of streams that are no longer there
    session.lines.retain(|line| !line.starts_with("a=group:"));
    Ok(session.lines.concat() + &media.lines.concat())
}
