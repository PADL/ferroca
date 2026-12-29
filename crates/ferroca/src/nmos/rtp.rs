//! What a stream's IS-05 settings are to CM4, and back.

use super::connection::{Failure, Parameters, Settings};
use super::{Kind, Shared};
use crate::aes67::{IPParameters, MediaIDType, endpoint_data};
use crate::cm4::Endpoint;
use crate::local::LocalController;
use crate::sdp::{self, Address};
use crate::types::*;
use crate::wire::{Decode, Encode};
use crate::{Clock, Object};
use alloc::string::{String, ToString};
use alloc::{format, vec::Vec};
use core::net::{IpAddr, Ipv4Addr};
use serde_json::Value;

pub(super) const TRANSPORT: &str = "urn:x-nmos:transport:rtp";
pub(super) const SDP_TYPE: &str = "application/sdp";

const APPLY_ENDPOINT_COMMAND: MethodID = MethodID::new(3, 27);
const CONFIGURE_ENDPOINT_FROM_SDP: MethodID = MethodID::new(4, 5);

/// What ConfigureEndpointFromSDP takes: an SDP, and which of the streams in it is meant.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Selection {
    sdp: String,
    kind: MediaIDType,
    media: String,
}

/// Whether a sender or receiver may have this value for a parameter, whatever the device allows.
fn is_valid(name: &str, value: &Value, kind: Kind) -> bool {
    let is_auto = value == "auto";
    let is_address = value
        .as_str()
        .is_some_and(|text| text.parse::<IpAddr>().is_ok());
    let is_port = |least: u64| {
        let port = value.as_u64();
        is_auto || port.is_some_and(|port| (least..=0xffff).contains(&port))
    };
    match name {
        "source_ip" if kind == Kind::Sender => is_auto || is_address,
        "source_ip" | "multicast_ip" => value.is_null() || is_address,
        "destination_ip" | "interface_ip" => is_auto || is_address,
        "source_port" => is_port(0),
        "destination_port" => is_port(1),
        "rtp_enabled" => value.is_boolean(),
        _ => false,
    }
}

/// Refuses a value that a parameter may not have: `allowed` is the only one that the device lets
/// it have, if there is only one.
pub(super) fn check(
    name: &str,
    value: &Value,
    allowed: Option<&Value>,
    kind: Kind,
) -> Result<(), Failure> {
    if !is_valid(name, value, kind) {
        let what = kind.name();
        return Err(Failure::invalid(format!(
            "`{name}` cannot be {value} for an RTP {what}"
        )));
    }
    // the device then chooses for itself
    if value == "auto" || allowed.is_none_or(|allowed| allowed == value) {
        return Ok(());
    }
    Err(Failure::invalid(format!(
        "The constraints do not allow `{name}` to be {value}"
    )))
}

fn address_json(address: Option<Ipv4Addr>) -> Value {
    address.map_or(Value::Null, |address| address.to_string().into())
}

/// The address that a parameter has, if it has one that AES67 could use.
fn read_address(parameters: &Parameters, name: &str) -> Result<Option<Ipv4Addr>, Failure> {
    match parameters.get(name).and_then(Value::as_str) {
        None | Some("auto") => Ok(None),
        Some(text) => (text.parse().map(Some))
            .map_err(|_| Failure::invalid(format!("`{name}` has to be an IPv4 address"))),
    }
}

fn find_stream(sdp: &str) -> Result<sdp::Stream, Failure> {
    let error = "The transport file is not an SDP of linear PCM audio";
    sdp::find_audio(sdp).ok_or_else(|| Failure::invalid(error))
}

fn or_default(port: u16) -> u16 {
    match port {
        0 => sdp::DEFAULT_PORT,
        port => port,
    }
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
                "source_ip",
                address_json(address.and_then(|address| address.source)),
            ),
            ("multicast_ip", address_json(group)),
            ("interface_ip", interface),
            ("destination_port", port.into()),
            ("rtp_enabled", true.into()),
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

    /// The SDP of just the stream that an endpoint has.
    fn own_sdp(&self, endpoint: Endpoint) -> Option<String> {
        let Selection { sdp, kind, media } = self.selection(endpoint)?;
        sdp::select(&sdp, kind, &media).ok()
    }

    fn ip_parameters(&self, endpoint: Endpoint) -> Option<IPParameters> {
        let data = endpoint_data(&self.endpoints.application, endpoint.id());
        data.ip_parameters.into_iter().next()
    }

    /// Where an input's stream goes: as its SDP says, or as the device does if there is none.
    fn input_address(&self, endpoint: Endpoint) -> Option<Address> {
        if let Some(stream) = self.own_sdp(endpoint).and_then(|sdp| sdp::find_audio(&sdp)) {
            return Some(stream.address);
        }
        let known = self.ip_parameters(endpoint)?;
        Some(Address {
            destination: known.destination_address.parse().ok()?,
            port: or_default(known.destination_port),
            source: known.source_address.parse().ok(),
        })
    }

    /// What an endpoint is doing. It does not know which NMOS resource it does that with.
    pub(super) fn active(&self, endpoint: Endpoint) -> Settings {
        use MediaStreamEndpointState::{Connected, Running};
        let state = self.state(endpoint);
        let interface = self.interface_address();
        let (is_enabled, parameters) = match endpoint {
            Endpoint::Input(_) => {
                let address = self.input_address(endpoint);
                let interface = interface.to_string().into();
                let parameters = self.receiver_parameters(address, interface);
                (state == Running, parameters)
            }
            Endpoint::Output(_) => {
                // an output has these whether or not it is connected
                let known = self.ip_parameters(endpoint).unwrap_or_default();
                let or = |text: String, other: Ipv4Addr| match text.is_empty() {
                    true => other.to_string(),
                    false => text,
                };
                let source = or(known.source_address, interface);
                let destination = or(known.destination_address, Ipv4Addr::UNSPECIFIED);
                let destination_port = or_default(known.destination_port);
                let parameters = Parameters::from_iter([
                    ("source_ip", source.into()),
                    ("destination_ip", destination.into()),
                    ("source_port", or_default(known.source_port).into()),
                    ("destination_port", destination_port.into()),
                    ("rtp_enabled", true.into()),
                ]);
                (matches!(state, Connected | Running), parameters)
            }
        };
        Settings {
            is_enabled,
            parameters,
            ..Default::default()
        }
    }

    /// The parameters of a sender or receiver, each with the only value that it can have if there
    /// is only one. All of an output's are fixed.
    pub(super) fn constraints(&self, endpoint: Endpoint) -> Vec<(&'static str, Option<Value>)> {
        let parameters = self.active(endpoint).parameters;
        let is_fixed = |name: &str| match endpoint {
            Endpoint::Input(_) => matches!(name, "interface_ip" | "rtp_enabled"),
            Endpoint::Output(_) => true,
        };
        let constrain = |(name, value)| (name, Some(value).filter(|_| is_fixed(name)));
        parameters.into_iter().map(constrain).collect()
    }

    /// The SDP of an output that is connected.
    pub(super) fn transport_file(&self, endpoint: Endpoint) -> Option<String> {
        let selection = self.selection(endpoint)?;
        Some(sdp::with_media_address(&selection.sdp))
    }

    /// The parameters that a receiver has for the stream in an SDP.
    pub(super) fn file_parameters(&self, sdp: &str) -> Result<Parameters, Failure> {
        let address = find_stream(sdp)?.address;
        // it does not say which interface is to receive it
        Ok(self.receiver_parameters(Some(address), "auto".into()))
    }

    /// Refuses a client that could not itself have an endpoint do something else.
    pub(super) fn check_access(
        &self,
        endpoint: Endpoint,
        controller: &LocalController,
    ) -> Result<(), Failure> {
        let methods = match endpoint {
            Endpoint::Input(_) => &[CONFIGURE_ENDPOINT_FROM_SDP, APPLY_ENDPOINT_COMMAND][..],
            Endpoint::Output(_) => &[APPLY_ENDPOINT_COMMAND],
        };
        let application = &*self.endpoints.application;
        let mut checks = methods
            .iter()
            .map(|method| controller.check_write(application, *method));
        checks
            .try_for_each(|check| check)
            .map_err(|status| Failure::from_device(status, false))
    }

    async fn call(
        &self,
        method: MethodID,
        count: u8,
        parameters: &impl Encode,
        controller: &LocalController,
        clock: &impl Clock,
    ) -> Result<(), Failure> {
        let application = self.endpoints.application.root().ono();
        let is_setting = method == CONFIGURE_ENDPOINT_FROM_SDP;
        controller
            .call(application, method, count, parameters, clock)
            .await
            .map_err(|status| Failure::from_device(status, is_setting))
    }

    async fn configure(
        &self,
        endpoint: Endpoint,
        selection: &Selection,
        controller: &LocalController,
        clock: &impl Clock,
    ) -> Result<(), Failure> {
        let Selection { sdp, kind, media } = selection;
        let parameters = (endpoint.id(), sdp.as_str(), *kind, media.as_str());
        let method = CONFIGURE_ENDPOINT_FROM_SDP;
        self.call(method, 4, &parameters, controller, clock).await
    }

    async fn apply(
        &self,
        endpoint: Endpoint,
        command: MediaStreamEndpointCommand,
        controller: &LocalController,
        clock: &impl Clock,
    ) -> Result<(), Failure> {
        let parameters = (endpoint.id(), command);
        let method = APPLY_ENDPOINT_COMMAND;
        self.call(method, 2, &parameters, controller, clock).await
    }

    /// Which stream a receiver is to be for, or an empty SDP if none. An SDP that the client gave
    /// is passed on as it is, unless the parameters say something else, which is then to be so.
    pub(super) fn wanted(
        &self,
        endpoint: Endpoint,
        staged: &Settings,
    ) -> Result<Selection, Failure> {
        let parameters = &staged.parameters;
        let group = read_address(parameters, "multicast_ip")?;
        let source = read_address(parameters, "source_ip")?;
        let interface = read_address(parameters, "interface_ip")?;
        let file = staged.file.data.as_deref();
        let stream = file.map(find_stream).transpose()?;
        if stream.is_none() && group.is_none() && source.is_none() && !staged.is_enabled {
            return Ok(Selection::default());
        }
        let from_file = stream.as_ref().map(|stream| stream.address);
        // a stream that is sent to this receiver alone goes to its interface
        let unicast = from_file
            .map(|address| address.destination)
            .filter(|destination| !destination.is_multicast());
        let destination = group.or(unicast).or(interface);
        let port = parameters
            .get("destination_port")
            .and_then(Value::as_u64)
            .and_then(|port| u16::try_from(port).ok());
        let address = Address {
            destination: destination.unwrap_or_else(|| self.interface_address()),
            port: port.unwrap_or(from_file.map_or(sdp::DEFAULT_PORT, |known| known.port)),
            source,
        };
        let readdressed = |sdp: &str| Selection {
            sdp: sdp::readdress(sdp, address),
            ..Default::default()
        };
        if let (Some(file), Some(stream)) = (file, stream) {
            if address != stream.address {
                return Ok(readdressed(&stream.sdp));
            }
            let kind = stream
                .place
                .map_or(MediaIDType::None, |_| MediaIDType::Ordinal);
            return Ok(Selection {
                sdp: file.into(),
                kind,
                media: stream
                    .place
                    .map(|place| place.to_string())
                    .unwrap_or_default(),
            });
        }
        // with no SDP, it is taken to be as what the receiver last had
        if self.input_address(endpoint) == Some(address) {
            return Ok(self.selection(endpoint).unwrap_or_default());
        }
        if let Some(known) = self.own_sdp(endpoint) {
            return Ok(readdressed(&known));
        }
        let endpoints = self.endpoints.application.endpoints.borrow();
        let mut endpoints = endpoints.iter();
        let this = endpoints.find(|one| one.id_internal == endpoint.id());
        let mode = this.map(|one| one.current_stream_mode.clone());
        Ok(Selection {
            sdp: sdp::describe(&mode.unwrap_or_default(), address),
            ..Default::default()
        })
    }

    /// Has an endpoint do what is staged for it. If it will not, it is left as it was. If it does
    /// so already, it is not disturbed.
    pub(super) async fn activate_endpoint(
        &self,
        endpoint: Endpoint,
        staged: &Settings,
        controller: &LocalController,
        clock: &impl Clock,
    ) -> Result<(), Failure> {
        use MediaStreamEndpointCommand::{Connect, ConnectAndStart, SetReady};
        use MediaStreamEndpointState::{Connected, ErrorHalt, Running};
        let apply = |command| self.apply(endpoint, command, controller, clock);
        let state = self.state(endpoint);
        let previous = self.selection(endpoint).unwrap_or_default();
        // an output's stream cannot be changed
        let wanted = match endpoint {
            Endpoint::Input(_) => Some(self.wanted(endpoint, staged)?),
            Endpoint::Output(_) => None,
        };
        let other = wanted.filter(|wanted| *wanted != previous);
        let done = async {
            if let Some(other) = &other {
                // which also disconnects it, unless the device refuses
                self.configure(endpoint, other, controller, clock).await?;
            } else if state == ErrorHalt
                || !staged.is_enabled && matches!(state, Connected | Running)
            {
                // unlike StopAndDisconnect, this can be done after an error
                apply(SetReady).await?;
            }
            if staged.is_enabled && self.state(endpoint) != Running {
                apply(ConnectAndStart).await?;
            }
            Ok(())
        };
        let done: Result<(), Failure> = done.await;
        if done.is_err() {
            // it is why the activation failed that the client should hear, and not of this
            if other.is_some() && self.selection(endpoint).unwrap_or_default() != previous {
                let _ = self.configure(endpoint, &previous, controller, clock).await;
            }
            let restore = match state {
                Running => Some(ConnectAndStart),
                Connected => Some(Connect),
                _ => None,
            };
            if let Some(command) = restore.filter(|_| self.state(endpoint) != state) {
                let _ = apply(command).await;
            }
        }
        done
    }
}
