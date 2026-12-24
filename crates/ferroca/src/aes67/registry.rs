use super::{EndpointData, Flow, MediaIDType};
use crate::classes::{Agent, Block};
use crate::cm4::blob;
use crate::types::*;
use crate::{AddError, Device, EventSource, Object, Operation, Property, Status};
use alloc::rc::{Rc, Weak};
use alloc::string::{String, ToString};
use alloc::{vec, vec::Vec};
use futures_util::future::ready;

oca_class! {
    /// Has what is known of the network's streams.
    pub struct StreamEndpointRegistry: Agent {
        class "Aes67StreamEndpointRegistry", 1, [1, 2, 0xffff, 0x00, 0x0b5e, 2102];
        property registry: Property<Vec<StreamEndpointDescriptor>> = 1, get 1;
        /// Takes `id_external`; returns `entry`.
        read get_registry_entry: Operation<Vec<u8>, StreamEndpointDescriptor, 1, 1> = 2;
        /// Takes `entry`; returns nothing.
        write add_registry_entry: Operation<StreamEndpointDescriptor, (), 1, 0> = 3;
        /// Takes `entry`; returns nothing.
        write set_registry_entry: Operation<StreamEndpointDescriptor, (), 1, 0> = 4;
        /// Takes `id_external`; returns nothing.
        write delete_registry_entry: Operation<Vec<u8>, (), 1, 0> = 5;
        /// Takes `sdp_string`; returns nothing.
        write add_registry_entries_from_sdp: Operation<String, (), 1, 0> = 6;
        event registry_changed: EventSource<RegistryChange> = 1;
        event registry_rebuilt: EventSource<Vec<StreamEndpointDescriptor>> = 2;
    }
}

enumeration! {
    pub enum IPVersion: u8 {
        #[default]
        IP4 = 0,
        /// Which AES67 does not use.
        IP6 = 1,
    }
}

record! {
    /// AES70-3 does not say how the kind of an address goes over the network: this is as
    /// SwiftOCA has it.
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct StreamTransportAddress {
        pub version: IPVersion,
        pub address: String,
        pub port: u16,
    }
}

record! {
    /// What a registry has for a stream.
    #[derive(Debug, Clone, Default, PartialEq)]
    pub struct StreamEndpointDescriptor {
        pub id_external: Vec<u8>,
        pub addresses: Vec<StreamTransportAddress>,
        pub direction: IODirection,
        pub alignment_level: DBFS,
        pub stream_mode: MediaStreamMode,
        pub security_type: SecurityType,
        pub stream_cast_mode: MediaStreamCastMode,
        pub adaptation_data: Vec<u8>,
        pub sdp_string: String,
        pub media_id_type: MediaIDType,
        pub media_id: String,
        pub sip_string: String,
        pub info_source: Vec<u8>,
        pub timestamp: Time,
    }
}

record! {
    #[derive(Debug, Clone, Default, PartialEq)]
    pub struct RegistryChange {
        pub change_type: PropertyChangeType,
        pub entry: StreamEndpointDescriptor,
    }
}

/// A stream that some device on the network sends.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    /// What controllers ask for it by. No two have the same.
    pub name: String,
    pub flow: Flow,
    /// Of this stream alone, for a controller to give to an endpoint.
    pub sdp: String,
    /// Where the device has this from.
    pub info: String,
    /// When it last heard anything new of it.
    pub timestamp: Time,
}

/// The streams that a device knows it could receive, for controllers to choose from. The
/// device finds them, by SAP for one, and controllers can add others, or change and delete any.
#[derive(Debug, Clone)]
pub struct Registry {
    pub object: Rc<StreamEndpointRegistry>,
}

impl Registry {
    /// Adds an empty one to a block. [`Endpoints::set_registry`](super::Endpoints::set_registry)
    /// is what has controllers find it.
    pub fn add(device: &Device, block: &Block, ono: ONo) -> Result<Self, AddError> {
        let object = device.add_numbered(
            block,
            ono,
            StreamEndpointRegistry::new("AES67 Stream Sources"),
        )?;
        let registry: Weak<StreamEndpointRegistry> = Rc::downgrade(&object);
        object.get_registry_entry.on_call(move |id| {
            let entry = registry.upgrade().and_then(|registry| {
                let entries = registry.registry.borrow();
                entries
                    .iter()
                    .find(|entry| entry.id_external == id)
                    .cloned()
            });
            ready(entry.ok_or(Status::ParameterOutOfRange))
        });
        let this = Self { object };
        this.edit_on_request();
        Ok(this)
    }

    /// Changes what is here as controllers ask. What they add is not saved.
    fn edit_on_request(&self) {
        let object = Rc::downgrade(&self.object);
        let registry = move || {
            let object = object.upgrade().ok_or(Status::ProcessingFailed)?;
            Ok::<_, Status>(Self { object })
        };
        let add = registry.clone();
        self.object.add_registry_entry.on_call(move |entry| {
            ready(add().and_then(|this| {
                check(&entry)?;
                if this.position(&entry.id_external).is_some() {
                    return Err(Status::InvalidRequest);
                }
                this.put(entry);
                Ok(())
            }))
        });
        let set = registry.clone();
        self.object.set_registry_entry.on_call(move |entry| {
            ready(set().and_then(|this| {
                check(&entry)?;
                let known = this.position(&entry.id_external);
                known.ok_or(Status::ParameterOutOfRange)?;
                this.put(entry);
                Ok(())
            }))
        });
        self.object.delete_registry_entry.on_call(move |id| {
            ready(registry().and_then(|this| {
                let index = this.position(&id).ok_or(Status::ParameterOutOfRange)?;
                this.delete(index);
                Ok(())
            }))
        });
    }

    /// Whether there is a stream of that name.
    pub fn contains(&self, name: &str) -> bool {
        self.position(name.as_bytes()).is_some()
    }

    /// What controllers know it by.
    pub fn ono(&self) -> ONo {
        self.object.root().ono()
    }

    /// Adds a stream, or changes what there is with its name.
    pub fn insert(&self, source: Source) {
        self.put(StreamEndpointDescriptor {
            id_external: source.name.into_bytes(),
            addresses: vec![StreamTransportAddress {
                version: IPVersion::IP4,
                address: source.flow.destination.to_string(),
                port: source.flow.destination_port,
            }],
            direction: IODirection::Output,
            alignment_level: DBFS::NAN,
            stream_cast_mode: source.flow.cast_mode(),
            adaptation_data: blob(&EndpointData {
                payload_type: source.flow.payload_type,
                rtp_timestamp_offset: source.flow.timestamp_offset,
                ..Default::default()
            }),
            stream_mode: source.flow.mode,
            sdp_string: source.sdp,
            info_source: source.info.into_bytes(),
            timestamp: source.timestamp,
            ..Default::default()
        });
    }

    fn put(&self, entry: StreamEndpointDescriptor) {
        let known = self.position(&entry.id_external);
        let change_type = match known {
            Some(_) => PropertyChangeType::ItemChanged,
            None => PropertyChangeType::ItemAdded,
        };
        self.object.registry.update(change_type, |all| match known {
            Some(index) => all[index] = entry.clone(),
            None => all.push(entry.clone()),
        });
        let change = RegistryChange { change_type, entry };
        self.object.registry_changed.emit(&change);
    }

    /// Takes a stream away, if there is one of that name.
    pub fn remove(&self, name: &str) {
        if let Some(index) = self.position(name.as_bytes()) {
            self.delete(index);
        }
    }

    fn delete(&self, index: usize) {
        let change_type = PropertyChangeType::ItemDeleted;
        let registry = &self.object.registry;
        let entry = registry.update(change_type, |all| all.remove(index));
        let change = RegistryChange { change_type, entry };
        self.object.registry_changed.emit(&change);
    }

    fn position(&self, id: &[u8]) -> Option<usize> {
        let entries = self.object.registry.borrow();
        entries.iter().position(|entry| entry.id_external == id)
    }
}

/// An entry's SDP may be of several streams only if it says which it is for.
fn check(entry: &StreamEndpointDescriptor) -> Result<(), Status> {
    let lines = entry.sdp_string.lines();
    let count = lines.filter(|line| line.starts_with("m=")).count();
    let is_clear = entry.media_id_type != MediaIDType::None || count <= 1;
    is_clear.then_some(()).ok_or(Status::ParameterError)
}
