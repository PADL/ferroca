//! What the device's objects are to IS-04.

use super::Shared;
use super::connection::Connection;
use super::resource::Kind;
use super::rtp;
use crate::Object;
use crate::classes::{MediaClock3, TimeSource};
use crate::cm4::Endpoint;
use crate::types::*;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::{String, ToString};
use alloc::{format, vec::Vec};
use serde_json::{Value, json};

/// Where NMOS's APIs are on an HTTP server.
pub(super) const ROOT: &str = "x-nmos";

/// The version of IS-04's Node API and Registration API.
pub(crate) const NODE_API: &str = "v1.3";

const AUDIO: &str = "urn:x-nmos:format:audio";

/// The device's clocks, named, and what each media clock's is called.
#[derive(Default)]
struct Clocks {
    all: Vec<Value>,
    names: BTreeMap<ONo, String>,
    /// All that they were read from.
    objects: BTreeSet<ONo>,
}

/// `00-1D-C1-FF-FE-12-34-56:0`, as a time source has it: which clock that is, as IS-04 has it.
fn grandmaster(reference_id: &str) -> Option<String> {
    let id = reference_id.split(':').next()?.to_ascii_lowercase();
    (id.len() == 23).then_some(id)
}

/// The bits in a sample, if `encoding` is linear PCM.
fn bit_depth(encoding: &str) -> Option<u8> {
    encoding.strip_prefix("audio/L")?.parse().ok()
}

/// The first that is not empty, or nothing.
fn first_known(texts: [&str; 2]) -> String {
    let known = texts.into_iter().find(|text| !text.is_empty());
    known.unwrap_or_default().into()
}

impl Shared {
    /// The root of the HTTP server.
    fn url(&self) -> String {
        format!("http://{}", self.config.address)
    }

    /// Keeps a resource, with what every one of them has.
    fn put(&self, kind: Kind, id: &str, names: [&str; 2], is_new: bool, mut body: Value) {
        let [label, description] = names;
        body["id"] = id.into();
        body["label"] = label.into();
        body["description"] = description.into();
        body["tags"] = json!({});
        let now = (self.now)();
        let key = (kind, id.into());
        if self.store.borrow_mut().put(key, &body, is_new, now) {
            self.stored.set();
        }
    }

    /// Has the resources, and what is known of each connection, be as the device is now.
    pub(super) fn refresh(&self) {
        for connection in &self.connections {
            self.observe(connection);
        }
        let clocks = self.clocks();
        self.describe_node(&clocks);
        for connection in &self.connections {
            if !connection.is_activating() {
                self.describe_connection(connection, &clocks);
            }
        }
        let mut watched = clocks.objects;
        watched.extend([
            self.device.device_manager().root().ono(),
            self.endpoints.interface.root().ono(),
            self.endpoints.application.root().ono(),
        ]);
        self.changes.watch(watched);
    }

    /// One for each time source that the streams go by, or for a media clock that has none.
    fn clocks(&self) -> Clocks {
        let mut clocks = Clocks::default();
        let mut known = BTreeMap::new();
        let endpoints = self.endpoints.application.endpoints.borrow();
        for ono in BTreeSet::from_iter(endpoints.iter().map(|endpoint| endpoint.clock_ono)) {
            let Some(object) = self.device.object(ono) else {
                continue;
            };
            let Some(media_clock) = object.cast::<MediaClock3>() else {
                continue;
            };
            let source = self.device.object(media_clock.time_source_ono.get());
            let source = source.as_ref().and_then(|one| one.cast::<TimeSource>());
            let source_ono = source.map_or(ono, |source| source.root().ono());
            clocks.objects.extend([ono, source_ono]);
            let name = known.entry(source_ono).or_insert_with(|| {
                let name = format!("clk{}", clocks.all.len());
                let ptp = source.and_then(|source| {
                    let id = grandmaster(&source.reference_id.borrow())?;
                    let status = source.sync_status.get();
                    let is_locked = status == TimeSourceSyncStatus::Synchronized;
                    Some(json!({
                        "name": &name, "ref_type": "ptp", "traceable": false,
                        "version": "IEEE1588-2008", "gmid": id, "locked": is_locked,
                    }))
                });
                let internal = || json!({ "name": &name, "ref_type": "internal" });
                clocks.all.push(ptp.unwrap_or_else(internal));
                name
            });
            clocks.names.insert(ono, name.clone());
        }
        clocks
    }

    fn describe_node(&self, clocks: &Clocks) {
        let manager = self.device.device_manager();
        let model = manager.model_description.borrow();
        let description = format!("{} {}", model.manufacturer, model.name);
        let description = description.trim();
        let label = first_known([&manager.device_name.borrow(), description]);
        let mut node = json!({
            "href": self.url() + "/",
            "api": {
                "versions": [NODE_API],
                "endpoints": [{
                    "host": self.config.address.ip().to_string(),
                    "port": self.config.address.port(),
                    "protocol": "http",
                }],
            },
            "caps": {},
            "services": [],
            "clocks": clocks.all,
            "interfaces": [{
                "name": self.interface_name(),
                "chassis_id": null,
                "port_id": self.config.mac_address.map(|byte| format!("{byte:02x}")).join("-"),
            }],
        });
        if let Some(name) = &self.config.hostname {
            node["hostname"] = name.as_str().into();
        }
        let names = [&label[..], description];
        self.put(Kind::Node, &self.ids.node, names, false, node);

        // the latest version first, for clients that take whichever is
        let controls = ["v1.2", "v1.1"].map(|version| {
            json!({
                "href": format!("{}/{ROOT}/connection/{version}/", self.url()),
                "type": format!("urn:x-nmos:control:sr-ctrl/{version}"),
            })
        });
        let ids = |kind| {
            let all = self.connections.iter().filter(|one| one.kind == kind);
            Vec::from_iter(all.map(|one| one.id.as_str()))
        };
        let device = json!({
            "type": "urn:x-nmos:device:generic",
            "node_id": self.ids.node,
            "senders": ids(Kind::Sender),
            "receivers": ids(Kind::Receiver),
            "controls": controls,
        });
        self.put(Kind::Device, &self.ids.device, names, false, device);
    }

    fn interface_name(&self) -> String {
        let interface = &self.endpoints.interface;
        let name = interface.system_io_interface_name.borrow();
        first_known([&name, interface.root().role()])
    }

    fn describe_connection(&self, connection: &Connection, clocks: &Clocks) {
        let application = &self.endpoints.application;
        let endpoints = application.endpoints.borrow();
        let id = connection.endpoint.id();
        let Some(endpoint) = endpoints.iter().find(|one| one.id_internal == id) else {
            return;
        };
        let fallback = format!("{} {id}", connection.kind.name());
        let label = first_known([&endpoint.user_label, &fallback]);
        let name = first_known([&application.label.borrow(), application.root().role()]);
        match connection.endpoint {
            Endpoint::Input(_) => {
                let description = format!("{name} input {id}");
                self.describe_receiver(connection, endpoint, [&label, &description]);
            }
            Endpoint::Output(_) => {
                let description = format!("{name} output {id}");
                self.describe_sender(connection, endpoint, [&label, &description], clocks);
            }
        }
    }

    fn describe_receiver(
        &self,
        connection: &Connection,
        endpoint: &MediaStreamEndpoint,
        names: [&str; 2],
    ) {
        let application = &self.endpoints.application;
        let capabilities = application.media_stream_mode_capabilities.borrow();
        let own = capabilities
            .iter()
            .filter(|one| endpoint.stream_mode_capability_ids.contains(&one.id));
        let mut encodings = Vec::from_iter(own.flat_map(|one| one.encoding_type_list.iter()));
        encodings.dedup();
        let receiver = json!({
            "device_id": self.ids.device,
            "transport": rtp::TRANSPORT,
            "interface_bindings": [self.interface_name()],
            "subscription": Self::subscription(connection),
            "format": AUDIO,
            "caps": { "media_types": encodings },
        });
        let is_new = connection.is_renewed.take();
        self.put(Kind::Receiver, &connection.id, names, is_new, receiver);
    }

    /// A sender, with its source and its flow.
    fn describe_sender(
        &self,
        connection: &Connection,
        endpoint: &MediaStreamEndpoint,
        names: [&str; 2],
        clocks: &Clocks,
    ) {
        let application = &self.endpoints.application;
        let mode = &endpoint.current_stream_mode;
        let [source_id, flow_id] = [Kind::Source, Kind::Flow].map(|kind| {
            let id = endpoint.id_internal;
            self.ids.endpoint(kind, application.root().ono(), id)
        });
        let ports = application.ports.borrow();
        let channels = Vec::from_iter((1..=mode.channel_count.max(1)).map(|channel| {
            let mapped = endpoint.channel_map.iter().find(|entry| entry.0 == channel);
            let port = mapped.and_then(|entry| ports.iter().find(|port| port.id == entry.1));
            let role = port.map_or("", |port| &port.role);
            json!({ "label": first_known([role, &format!("Channel {channel}")]) })
        }));
        let source = json!({
            "caps": {},
            "device_id": self.ids.device,
            "parents": [],
            "clock_name": clocks.names.get(&endpoint.clock_ono),
            "format": AUDIO,
            "channels": channels,
        });
        self.put(Kind::Source, &source_id, names, false, source);

        let mut flow = json!({
            "source_id": source_id,
            "device_id": self.ids.device,
            "parents": [],
            "format": AUDIO,
            "sample_rate": { "numerator": (mode.sampling_rate + 0.5) as u32, "denominator": 1 },
            "media_type": mode.encoding_type,
        });
        if let Some(bits) = bit_depth(&mode.encoding_type) {
            flow["bit_depth"] = bits.into();
        }
        self.put(Kind::Flow, &flow_id, names, false, flow);

        let manifest = format!(
            "{}/{ROOT}/connection/v1.1/single/senders/{}/transportfile",
            self.url(),
            connection.id
        );
        let way = match endpoint.stream_cast_mode {
            MediaStreamCastMode::Multicast => ".mcast",
            MediaStreamCastMode::Unicast => ".ucast",
            _ => "",
        };
        let sender = json!({
            "flow_id": flow_id,
            "transport": format!("{}{way}", rtp::TRANSPORT),
            "device_id": self.ids.device,
            "manifest_href": manifest,
            "interface_bindings": [self.interface_name()],
            "subscription": Self::subscription(connection),
        });
        let is_new = connection.is_renewed.take();
        self.put(Kind::Sender, &connection.id, names, is_new, sender);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_grandmaster_is_known_by_its_identity() {
        let known = grandmaster("00-1D-C1-FF-FE-12-34-56:0");
        assert_eq!(known.as_deref(), Some("00-1d-c1-ff-fe-12-34-56"));
        assert_eq!(grandmaster(""), None);
    }
}
