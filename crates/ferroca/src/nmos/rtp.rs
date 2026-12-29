//! What a stream's IS-05 settings are to CM4, and back.

use super::connection::{Failure, Parameters, Settings};
use super::sdp::{self, Address};
use super::{Kind, Shared};
use crate::aes67::{MediaIDType, endpoint_data, select_media};
use crate::cm4::Endpoint;
use crate::local::LocalController;
use crate::types::*;
use crate::wire::Decode;
use crate::{Clock, Object, Status};
use alloc::string::{String, ToString};
use alloc::{format, vec, vec::Vec};
use core::net::{IpAddr, Ipv4Addr};
use serde_json::Value;

pub(super) const TRANSPORT: &str = "urn:x-nmos:transport:rtp";
pub(super) const SDP_TYPE: &str = "application/sdp";

const APPLY_ENDPOINT_COMMAND: MethodID = MethodID::new(3, 27);
const CONFIGURE_ENDPOINT_FROM_SDP: MethodID = MethodID::new(4, 5);

/// What ConfigureEndpointFromSDP takes: an SDP, and which of the streams in it is meant.
#[derive(Debug, Clone, Default)]
pub(super) struct Selection {
    sdp: String,
    kind: MediaIDType,
    media: String,
}

/// What a parameter of a sender or receiver may be, whatever the device allows.
fn is_valid(name: &str, value: &Value, kind: Kind) -> bool {
    let is_sender = kind == Kind::Sender;
    let is_auto = value == "auto";
    let address = |auto: bool, null: bool| {
        let is_address = |text: &str| text.parse::<IpAddr>().is_ok();
        (auto && is_auto) || (null && value.is_null()) || value.as_str().is_some_and(is_address)
    };
    let port = |least: u64| {
        let is_port = |port| (least..=0xffff).contains(&port);
        is_auto || value.as_u64().is_some_and(is_port)
    };
    match name {
        "source_ip" => address(is_sender, !is_sender),
        "multicast_ip" => address(false, true),
        "destination_ip" | "interface_ip" => address(true, false),
        "source_port" => port(0),
        "destination_port" => port(1),
        "rtp_enabled" => value.is_boolean(),
        _ => false,
    }
}

/// Refuses a value that a parameter may not have: `allowed` is what the device lets it be, if
/// that is limited.
pub(super) fn check(
    name: &str,
    value: &Value,
    allowed: &Option<Vec<Value>>,
    kind: Kind,
) -> Result<(), Failure> {
    if !is_valid(name, value, kind) {
        let what = kind.name();
        return Err(Failure::invalid(format!(
            "`{name}` cannot be {value} for an RTP {what}"
        )));
    }
    // the device then chooses for itself
    if value == "auto" || allowed.as_ref().is_none_or(|all| all.contains(value)) {
        return Ok(());
    }
    Err(Failure::invalid(format!(
        "The constraints do not allow `{name}` to be {value}"
    )))
}

fn text_of(address: Option<Ipv4Addr>) -> Value {
    address.map_or(Value::Null, |address| address.to_string().into())
}

/// The address that a parameter has, if it has one that AES67 could use.
fn address_of(parameters: &Parameters, name: &str) -> Result<Option<Ipv4Addr>, Failure> {
    match parameters.get(name).and_then(Value::as_str) {
        None | Some("auto") => Ok(None),
        Some(text) => (text.parse().map(Some))
            .map_err(|_| Failure::invalid(format!("`{name}` has to be an IPv4 address"))),
    }
}

/// The first stream in an SDP that could be received: which of them it is, its own SDP, and its
/// address.
fn stream_of(sdp: &str) -> Result<(Selection, String, Address), Failure> {
    let streams = sdp::split(sdp);
    let known = (1usize..)
        .zip(&streams)
        .find_map(|(place, one)| Some((place, one.clone(), sdp::read(one)?)));
    let Some((place, one, address)) = known else {
        return Err(Failure::invalid(
            "The transport file is not an SDP of linear PCM audio",
        ));
    };
    let mut selection = Selection {
        sdp: sdp.into(),
        ..Default::default()
    };
    if streams.len() > 1 {
        selection.kind = MediaIDType::Ordinal;
        selection.media = place.to_string();
    }
    Ok((selection, one, address))
}

impl Shared {
    /// The address of the interface that the streams use.
    fn interface_address(&self) -> Ipv4Addr {
        let settings = self.endpoints.interface.active_network_settings.borrow();
        let settings = IP4NetworkSettings::from_bytes(&settings).unwrap_or_default();
        let address = settings.address_and_prefix.split('/').next();
        let address = address.and_then(|address| address.parse::<Ipv4Addr>().ok());
        address
            .filter(|address| !address.is_unspecified())
            .unwrap_or(match self.config.address.ip() {
                IpAddr::V4(address) => address,
                IpAddr::V6(_) => Ipv4Addr::UNSPECIFIED,
            })
    }

    fn state(&self, endpoint: Endpoint) -> MediaStreamEndpointState {
        let status = self.endpoints.status(endpoint);
        status.map_or(MediaStreamEndpointState::Unknown, |status| status.state)
    }

    /// What an input that is for the stream at `address` has for its parameters.
    fn receiver_parameters(&self, address: Option<Address>, interface: Value) -> Parameters {
        let group = address.map(|address| address.destination);
        let group = group.filter(Ipv4Addr::is_multicast);
        let port = address.map_or(sdp::DEFAULT_PORT, |address| address.port);
        Parameters::from_iter([
            (
                "source_ip".into(),
                text_of(address.and_then(|address| address.source)),
            ),
            ("multicast_ip".into(), text_of(group)),
            ("interface_ip".into(), interface),
            ("destination_port".into(), port.into()),
            ("rtp_enabled".into(), true.into()),
        ])
    }

    /// The SDP that an endpoint has, and which of the streams in it is its own.
    fn selection(&self, endpoint: Endpoint) -> Option<Selection> {
        let data = endpoint_data(&self.endpoints.application, endpoint.id());
        (!data.active_sdp.is_empty()).then_some(Selection {
            sdp: data.active_sdp,
            kind: data.media_id_type,
            media: data.media_id,
        })
    }

    /// What an endpoint is doing. It does not know which NMOS resource it does that with.
    pub(super) fn active(&self, endpoint: Endpoint) -> Settings {
        use MediaStreamEndpointState::{Connected, Running};
        let state = self.state(endpoint);
        let interface = self.interface_address();
        let (is_enabled, parameters) = match endpoint {
            Endpoint::Input(_) => {
                let selection = self.selection(endpoint);
                let is_enabled = selection.is_some() && state == Running;
                let sdp =
                    selection.and_then(|one| select_media(&one.sdp, one.kind, &one.media).ok());
                let address = sdp.and_then(|sdp| sdp::read(&sdp));
                let interface = interface.to_string().into();
                (is_enabled, self.receiver_parameters(address, interface))
            }
            Endpoint::Output(_) => {
                // which it has whether or not it is connected
                let data = endpoint_data(&self.endpoints.application, endpoint.id());
                let known = data.ip_parameters.first().cloned().unwrap_or_default();
                let or = |text: String, other: Ipv4Addr| match text.is_empty() {
                    true => other.to_string(),
                    false => text,
                };
                let or_default = |port| match port {
                    0 => sdp::DEFAULT_PORT,
                    port => port,
                };
                let parameters = Parameters::from_iter([
                    (
                        "source_ip".into(),
                        or(known.source_address, interface).into(),
                    ),
                    (
                        "destination_ip".into(),
                        or(known.destination_address, Ipv4Addr::UNSPECIFIED).into(),
                    ),
                    ("source_port".into(), or_default(known.source_port).into()),
                    (
                        "destination_port".into(),
                        or_default(known.destination_port).into(),
                    ),
                    ("rtp_enabled".into(), true.into()),
                ]);
                (matches!(state, Connected | Running), parameters)
            }
        };
        Settings {
            is_enabled,
            peer: None,
            parameters,
            file: Default::default(),
        }
    }

    /// What each parameter can be, if not everything. An output's are what they are.
    pub(super) fn constraints(&self, endpoint: Endpoint) -> Vec<(String, Option<Vec<Value>>)> {
        let parameters = self.active(endpoint).parameters;
        let is_fixed = |name: &str| match endpoint {
            Endpoint::Input(_) => matches!(name, "interface_ip" | "rtp_enabled"),
            Endpoint::Output(_) => true,
        };
        let constrain = |(name, value): (String, Value)| {
            let allowed = is_fixed(&name).then(|| vec![value]);
            (name, allowed)
        };
        parameters.into_iter().map(constrain).collect()
    }

    /// The SDP of an output that is connected.
    pub(super) fn transport_file(&self, endpoint: Endpoint) -> Option<String> {
        let selection = self.selection(endpoint)?;
        Some(sdp::with_media_address(&selection.sdp))
    }

    /// The parameters that a receiver has for the stream in an SDP.
    pub(super) fn parameters_in(&self, sdp: &str) -> Result<Parameters, Failure> {
        let (_, _, address) = stream_of(sdp)?;
        // it does not say which interface is to receive it
        Ok(self.receiver_parameters(Some(address), "auto".into()))
    }

    async fn configure(
        &self,
        endpoint: Endpoint,
        selection: &Selection,
        controller: &LocalController,
        clock: &impl Clock,
    ) -> Result<(), Status> {
        let Selection { sdp, kind, media } = selection;
        let parameters = (endpoint.id(), sdp.as_str(), *kind, media.as_str());
        let application = self.endpoints.application.root().ono();
        controller
            .call(
                application,
                CONFIGURE_ENDPOINT_FROM_SDP,
                4,
                &parameters,
                clock,
            )
            .await
    }

    async fn apply(
        &self,
        endpoint: Endpoint,
        command: MediaStreamEndpointCommand,
        controller: &LocalController,
        clock: &impl Clock,
    ) -> Result<(), Status> {
        let parameters = (endpoint.id(), command);
        let application = self.endpoints.application.root().ono();
        controller
            .call(application, APPLY_ENDPOINT_COMMAND, 2, &parameters, clock)
            .await
    }

    /// Which stream a receiver is to be for. An SDP that the client gave is passed on as it is,
    /// unless the parameters say something else, which is then to be so.
    pub(super) fn wanted(
        &self,
        endpoint: Endpoint,
        staged: &Settings,
    ) -> Result<Option<Selection>, Failure> {
        let parameters = &staged.parameters;
        let group = address_of(parameters, "multicast_ip")?;
        let source = address_of(parameters, "source_ip")?;
        let file = staged.file.data.as_deref().map(stream_of).transpose()?;
        if file.is_none() && group.is_none() && source.is_none() && !staged.is_enabled {
            return Ok(None);
        }
        let interface = address_of(parameters, "interface_ip")?;
        let interface = interface.unwrap_or_else(|| self.interface_address());
        let from_file = file.as_ref().map(|(_, _, address)| *address);
        // a stream that is sent to this receiver alone goes to its interface
        let destination = match (group, from_file) {
            (Some(group), _) => group,
            (None, Some(from_file)) if !from_file.destination.is_multicast() => {
                from_file.destination
            }
            (None, _) => interface,
        };
        let port = parameters
            .get("destination_port")
            .and_then(Value::as_u64)
            .and_then(|port| u16::try_from(port).ok());
        let address = Address {
            destination,
            port: port.unwrap_or(from_file.map_or(sdp::DEFAULT_PORT, |known| known.port)),
            source,
        };
        if let Some((selection, sdp, from_file)) = file {
            return Ok(Some(match address == from_file {
                true => selection,
                false => Selection {
                    sdp: sdp::readdress(&sdp, address),
                    ..Default::default()
                },
            }));
        }
        // with no SDP, it is taken to be as what the receiver last had
        let known = self.selection(endpoint);
        let known = known.and_then(|one| select_media(&one.sdp, one.kind, &one.media).ok());
        let sdp = known.map_or_else(
            || {
                let endpoints = self.endpoints.application.endpoints.borrow();
                let this = endpoints
                    .iter()
                    .find(|one| one.id_internal == endpoint.id());
                let mode = this.map(|one| one.current_stream_mode.clone());
                sdp::describe(&mode.unwrap_or_default(), address)
            },
            |sdp| sdp::readdress(&sdp, address),
        );
        Ok(Some(Selection {
            sdp,
            ..Default::default()
        }))
    }

    /// Has an endpoint do what is staged for it. If it will not, it is left as it was.
    pub(super) async fn activate_endpoint(
        &self,
        endpoint: Endpoint,
        staged: &Settings,
        controller: &LocalController,
        clock: &impl Clock,
    ) -> Result<(), Failure> {
        use MediaStreamEndpointCommand::{ConnectAndStart, SetReady};
        let is_input = matches!(endpoint, Endpoint::Input(_));
        if !is_input && self.active(endpoint).is_enabled == staged.is_enabled {
            return Ok(()); // only that can be changed
        }
        let selection = match is_input {
            true => self.wanted(endpoint, staged)?.unwrap_or_default(),
            false => Selection::default(),
        };
        let previous = self.selection(endpoint).unwrap_or_default();
        let was_running = self.active(endpoint).is_enabled;
        let done = async {
            // SetReady disconnects it, and unlike StopAndDisconnect does so after an error too
            let is_halted = self.state(endpoint) == MediaStreamEndpointState::ErrorHalt;
            if !staged.is_enabled && was_running || is_halted {
                self.apply(endpoint, SetReady, controller, clock)
                    .await
                    .map_err(|status| Failure::from_device(status, false))?;
            }
            if is_input {
                self.configure(endpoint, &selection, controller, clock)
                    .await
                    .map_err(|status| Failure::from_device(status, true))?;
            }
            if staged.is_enabled {
                self.apply(endpoint, ConnectAndStart, controller, clock)
                    .await
                    .map_err(|status| Failure::from_device(status, false))?;
            }
            Ok(())
        };
        let done: Result<(), Failure> = done.await;
        if done.is_ok() {
            return done;
        }
        if is_input && self.selection(endpoint).unwrap_or_default().sdp != previous.sdp
            || self.active(endpoint).is_enabled != was_running
        {
            // it is why the activation failed that the client should hear, and not this
            if is_input {
                let _ = self.configure(endpoint, &previous, controller, clock).await;
            }
            if was_running {
                let _ = self
                    .apply(endpoint, ConnectAndStart, controller, clock)
                    .await;
            }
        }
        done
    }
}
