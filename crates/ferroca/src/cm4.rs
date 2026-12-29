//! What the adaptations of CM4 have in common: how a device whose streams are fixed is
//! described, and how what becomes of them is told.

use crate::classes::MediaTransportApplication;
use crate::media_clock::Clock;
use crate::types::*;
use crate::wire::{Decode, Encode};
use crate::{Object, Property, Status};
use alloc::{collections::BTreeMap, rc::Rc, string::String, vec, vec::Vec};
use core::cell::RefCell;
use futures_util::future::ready;

/// Inputs are numbered from here, and outputs from where there is room for a lot of inputs.
pub(crate) const FIRST_INPUT: MediaStreamEndpointID = 1;
pub(crate) const FIRST_OUTPUT: MediaStreamEndpointID = 1001;

/// One of a device's streams. Each of its channels has a port to itself.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stream {
    pub name: String,
    pub mode: MediaStreamMode,
}

/// Something that an endpoint counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CounterKind {
    pub id: ID16,
    pub role: &'static str,
}

macro_rules! counters {
    ($($name:ident = $id:literal, $role:literal;)*) => {$(
        pub const $name: super::CounterKind = super::CounterKind { id: $id, role: $role };
    )*};
}

/// What an input counts.
pub mod input_counter {
    counters! {
        MEDIA_LOCKED = 1, "Media Locked";
        MEDIA_UNLOCKED = 2, "Media Unlocked";
        STREAM_INTERRUPTED = 3, "Stream Interrupted";
        SEQ_NUM_MISMATCH = 4, "Seq Num Mismatch";
        MEDIA_RESET = 5, "Media Reset";
        TIMESTAMP_UNCERTAIN = 6, "Timestamp Uncertain";
        UNSUPPORTED_FORMAT = 9, "Unsupported Format";
        LATE_TIMESTAMP = 10, "Late Timestamp";
        EARLY_TIMESTAMP = 11, "Early Timestamp";
        FRAMES_RX = 12, "Frames Rx";
    }
}

/// What an output counts.
pub mod output_counter {
    counters! {
        STREAM_START = 1, "Stream Start";
        STREAM_STOP = 2, "Stream Stop";
        MEDIA_RESET = 3, "Media Reset";
        TIMESTAMP_UNCERTAIN = 4, "Timestamp Uncertain";
        FRAMES_TX = 5, "Frames Tx";
    }
}

/// Which of a device's streams, numbered from zero each way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Endpoint {
    Input(u16),
    Output(u16),
}

impl Endpoint {
    /// What controllers know it by.
    pub fn id(self) -> MediaStreamEndpointID {
        match self {
            Self::Input(index) => FIRST_INPUT + u32::from(index),
            Self::Output(index) => FIRST_OUTPUT + u32::from(index),
        }
    }

    /// The reverse, for an ID that some endpoint has.
    pub(crate) fn from_id(id: MediaStreamEndpointID) -> Self {
        match id.checked_sub(FIRST_OUTPUT) {
            Some(index) => Self::Output(index as u16),
            None => Self::Input((id - FIRST_INPUT) as u16),
        }
    }
}

/// Answers methods with `NotImplemented` that otherwise the library would carry out.
macro_rules! refuse {
    ($($object:ident.$method:ident.$hook:ident;)*) => {$(
        $object.$method.$hook(|_| ready(Err(Status::NotImplemented)));
    )*};
}
pub(crate) use refuse;

pub(crate) fn blob(value: &impl Encode) -> Vec<u8> {
    // only a list of 65536 could fail
    value.to_bytes().unwrap_or_default()
}

pub(crate) fn nth_endpoint(first: MediaStreamEndpointID, index: usize) -> MediaStreamEndpointID {
    first + index as MediaStreamEndpointID
}

/// Changes what a map has for a key that it has already, if it is to be different.
pub(crate) fn set_entry<V: Encode + Decode + Clone + PartialEq + 'static>(
    map: &Property<BTreeMap<u32, V>>,
    key: u32,
    value: V,
) {
    if map.borrow().get(&key).is_some_and(|old| *old != value) {
        map.update(PropertyChangeType::ItemChanged, |map| {
            map.insert(key, value)
        });
    }
}

/// By endpoint and counter: how far the device's own had got when it last said.
pub(crate) type LastCounts = RefCell<BTreeMap<(MediaStreamEndpointID, ID16), u64>>;

/// Says what an endpoint, if there is one, has counted since the device started.
pub(crate) fn set_counters(
    application: &MediaTransportApplication,
    last_counts: &LastCounts,
    endpoint: Endpoint,
    counts: &[(CounterKind, u64)],
) {
    let id = endpoint.id();
    if counts.is_empty() || !application.endpoint_statuses.borrow().contains_key(&id) {
        return;
    }
    let sets = &application.endpoint_counter_sets;
    let mut set = sets.borrow().get(&id).cloned().unwrap_or_default();
    let known = core::mem::take(&mut set.counters);
    let mut last_counts = last_counts.borrow_mut();
    for &(kind, count) in counts {
        let counter = known.iter().find(|counter| counter.id == kind.id);
        let mut counter = counter.cloned().unwrap_or_else(|| Counter {
            id: kind.id,
            role: kind.role.into(),
            ..Default::default()
        });
        let last = last_counts.insert((id, kind.id), count).unwrap_or(0);
        counter.value += count.saturating_sub(last);
        set.counters.push(counter);
    }
    drop(last_counts);
    if sets.borrow().get(&id) != Some(&set) {
        sets.update(PropertyChangeType::ItemChanged, |sets| sets.insert(id, set));
    }
}

/// Has `count` say what an endpoint has counted since the device started, whenever that is wanted.
pub(crate) fn on_count(
    application: &MediaTransportApplication,
    last_counts: &Rc<LastCounts>,
    count: impl Fn(Endpoint) -> Vec<(CounterKind, u64)> + 'static,
) {
    let root = application.root();
    let Some(device) = root.emitter().device() else {
        return; // it has gone, and its controllers with it
    };
    let last_counts = last_counts.clone();
    device.on_recount(root.ono(), move |object| {
        if let Some(application) = object.cast::<MediaTransportApplication>() {
            let ids = Vec::from_iter(application.endpoint_statuses.borrow().keys().copied());
            for endpoint in ids.into_iter().map(Endpoint::from_id) {
                set_counters(application, &last_counts, endpoint, &count(endpoint));
            }
        }
    });
}

/// Changes an endpoint, if there is one with that ID and `edit` makes it different.
pub(crate) fn edit_endpoint(
    application: &MediaTransportApplication,
    id: MediaStreamEndpointID,
    edit: impl FnOnce(&mut MediaStreamEndpoint),
) {
    let endpoints = &application.endpoints;
    let Some(index) = endpoints.borrow().iter().position(|e| e.id_internal == id) else {
        return;
    };
    let mut endpoint = endpoints.borrow()[index].clone();
    edit(&mut endpoint);
    if endpoints.borrow()[index] != endpoint {
        endpoints.update(PropertyChangeType::ItemChanged, |all| all[index] = endpoint);
    }
}

/// Has every endpoint go by `clock`, and says that streams of samples can have any of its rates.
/// The other kind is of another clock's times, at whatever rate that has.
pub(crate) fn set_clock(application: &MediaTransportApplication, clock: &Clock) {
    let changed = PropertyChangeType::CurrentChanged;
    application.endpoints.update(changed, |all| {
        for endpoint in all {
            endpoint.clock_ono = clock.ono();
        }
    });
    let supported = clock.media_clock.supported_rates.borrow();
    let rates = Vec::from_iter(supported.values().flatten().map(|rate| rate.nominal_rate));
    let capabilities = &application.media_stream_mode_capabilities;
    capabilities.update(changed, |all| {
        for capability in all {
            if !capability
                .frame_format_list
                .contains(&MediaFrameFormat::CRF_MILAN)
            {
                capability.sampling_rate_list = rates.clone();
            }
        }
    });
}

/// Has every input's stream have any of these numbers of channels, and which go to its ports be changed.
pub(crate) fn vary_input_channels(application: &MediaTransportApplication, counts: &[u16]) {
    let changed = PropertyChangeType::CurrentChanged;
    let most = counts.iter().copied().max().unwrap_or(0);
    let max_channels = &application.max_channels_per_endpoint;
    max_channels.set(most.max(max_channels.get()));
    application
        .media_stream_mode_capabilities
        .update(changed, |all| {
            application.endpoints.update(changed, |endpoints| {
                let inputs = endpoints
                    .iter_mut()
                    .filter(|endpoint| endpoint.direction == IODirection::Input);
                for endpoint in inputs {
                    endpoint.channel_map_dynamic = true;
                    let id = &mut endpoint.stream_mode_capability_ids[0];
                    let old = usize::from(*id) - 1;
                    if all[old].direction != MediaStreamModeCapabilityDirection::INPUT {
                        // an output has it too, and that does not vary
                        let own = MediaStreamModeCapability {
                            id: all.len() as ID16 + 1,
                            direction: MediaStreamModeCapabilityDirection::INPUT,
                            ..all[old].clone()
                        };
                        all[old].direction = MediaStreamModeCapabilityDirection::OUTPUT;
                        *id = own.id;
                        all.push(own);
                    }
                    all[usize::from(*id) - 1].channel_count_list = counts.to_vec();
                }
            });
        });
}

/// Fills in what a device's streams are, none of them ready, and refuses to change what is
/// fixed. `external_id` is of the input or output with an index, from zero, and a stream.
pub(crate) fn describe(
    application: &MediaTransportApplication,
    (application_ono, interface_ono): (ONo, ONo),
    inputs: &[Stream],
    outputs: &[Stream],
    external_id: impl Fn(u16, &Stream) -> Vec<u8>,
    adaptation_data: &[u8],
) {
    type Direction = MediaStreamModeCapabilityDirection;
    let mut capabilities: Vec<(MediaStreamMode, Direction)> = Vec::new();
    let mut endpoints = Vec::new();
    let mut ports = Vec::new();
    // a port's direction is as the application sees it: what comes in goes out of it
    for (streams, first, direction, port_direction, flag) in [
        (
            inputs,
            FIRST_INPUT,
            IODirection::Input,
            IODirection::Output,
            Direction::INPUT,
        ),
        (
            outputs,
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
                    owner: application_ono,
                    id,
                    role: alloc::format!("{} {channel}", stream.name),
                });
            }
            endpoints.push(MediaStreamEndpoint {
                id_internal: nth_endpoint(first, index),
                id_external: external_id(index as u16, stream),
                direction,
                user_label: stream.name.clone(),
                network_assignment_ids: vec![1],
                stream_mode_capability_ids: vec![capability as ID16 + 1],
                channel_map,
                current_stream_mode: stream.mode.clone(),
                stream_cast_mode: MediaStreamCastMode::Multicast,
                adaptation_data: adaptation_data.into(),
                ..Default::default()
            });
        }
    }

    application
        .network_interface_assignments
        .set(vec![NetworkInterfaceAssignment {
            id: 1,
            network_interface_ono: interface_ono,
            ..Default::default()
        }]);
    application.max_input_endpoints.set(inputs.len() as u16);
    application.max_output_endpoints.set(outputs.len() as u16);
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
                // a CRF stream has none
                encoding_type_list: Vec::from_iter(
                    Some(mode.encoding_type).filter(|encoding| !encoding.is_empty()),
                ),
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
    application.ports.set(ports);
    application.endpoints.set(endpoints);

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
