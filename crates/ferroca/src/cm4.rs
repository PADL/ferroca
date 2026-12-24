//! What the adaptations of CM4 have in common: how a device whose streams are fixed is
//! described, and how what becomes of them is told.

use crate::classes::MediaTransportApplication;
use crate::types::*;
use crate::wire::{Decode, Encode};
use crate::{Property, Status};
use alloc::{collections::BTreeMap, string::String, vec, vec::Vec};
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

pub(crate) fn index_of(first: MediaStreamEndpointID, index: usize) -> MediaStreamEndpointID {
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
                id_internal: index_of(first, index),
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
                encoding_type_list: vec![mode.encoding_type],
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
