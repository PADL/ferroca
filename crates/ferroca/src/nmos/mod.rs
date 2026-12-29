//! An NMOS node for a device's AES67 streams, so that broadcast controllers can find and connect
//! them: IS-04 v1.3, and IS-05 v1.1 and v1.2.
//!
//! What NMOS says of the streams is worked out from the CM4 objects that [`Endpoints`] adds, and
//! what it asks for is done with the same commands that an AES70 controller gives. A [`Node`]
//! changes nothing that such a controller could not, and shows whatever one does.
//!
//! ```no_run
//! # use ferroca::{Device, aes67::Endpoints, nmos::*};
//! # async fn example(device: Device, endpoints: Endpoints) -> std::io::Result<()> {
//! use ferroca::net::tokio::{TokioClock, TokioConnector, serve_nmos};
//!
//! let config = Config {
//!     seed: "0004a3123456".into(),
//!     address: "192.0.2.1:8080".parse().unwrap(),
//!     hostname: None,
//!     mac_address: [0x00, 0x04, 0xa3, 0x12, 0x34, 0x56],
//! };
//! let node = Node::new(&device, &endpoints, config, Timestamp::from_system_clock);
//! let registries = Registries::new([Registry::new("192.0.2.10", 8010)]);
//! let listener = tokio::net::TcpListener::bind("0.0.0.0:8080").await?;
//! let clock = TokioClock::default();
//! tokio::select! {
//!     served = serve_nmos(&node, &listener) => served?,
//!     never = node.run(&clock) => match never {},
//!     never = node.register(&registries, &TokioConnector, &clock) => match never {},
//! }
//! # Ok(())
//! # }
//! ```
//!
//! NMOS is served over HTTP and asks nobody who they are. Whoever can reach the port can connect
//! and disconnect the streams, unless [`Device::on_access`] refuses: its
//! [`Request::controller`](crate::Request::controller) is then a [`Client`].
//!
//! Left out are more than one network path for a stream, and changing where an output sends.

mod connection;
mod describe;
mod http;
mod id;
mod registration;
mod resource;
mod rtp;
mod sdp;
mod time;

pub use http::Client;
pub use registration::{Connect, Registries, Registry};
pub use time::Timestamp;

#[cfg(feature = "mdns")]
pub(crate) use describe::NODE_API;

use crate::aes67::Endpoints;
use crate::cm4::Endpoint;
use crate::local::Changes;
use crate::sync::Signal;
use crate::{Clock, Device, Object};
#[cfg(feature = "mdns")]
use alloc::string::ToString;
use alloc::{boxed::Box, rc::Rc, string::String, vec::Vec};
use connection::Connection;
use core::cell::RefCell;
use core::convert::Infallible;
use core::fmt;
use core::net::SocketAddr;
use core::pin::pin;
use embedded_io_async::{Read, Write};
use futures_util::future::{Either, join_all, pending, select};
use id::Ids;
use registration::Registration;
use resource::{Kind, Store};

/// What NMOS has to know of a device that AES70 does not say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// What the IDs of the node and all that it has are made from. It has to be the device's
    /// alone, and never change: a serial number, say, or a MAC address.
    pub seed: String,
    /// Where others reach the node's HTTP server.
    pub address: SocketAddr,
    pub hostname: Option<String>,
    /// That of the network interface that the streams use.
    pub mac_address: [u8; 6],
}

struct Shared {
    device: Device,
    endpoints: Endpoints,
    config: Config,
    now: Box<dyn Fn() -> Timestamp>,
    ids: Ids,
    connections: Vec<Connection>,
    store: RefCell<Store>,
    changes: Changes,
    /// Set when a resource has another version.
    stored: Signal,
    registration: RefCell<Registration>,
}

/// A device as NMOS has it. Clones are the same node.
#[derive(Clone)]
pub struct Node(Rc<Shared>);

impl fmt::Debug for Node {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Node")
            .field("id", &self.0.ids.node)
            .field("config", &self.0.config)
            .finish_non_exhaustive()
    }
}

impl Node {
    /// A node for `endpoints`, which are `device`'s. `now` says what time it is by TAI.
    pub fn new(
        device: &Device,
        endpoints: &Endpoints,
        config: Config,
        now: impl Fn() -> Timestamp + 'static,
    ) -> Self {
        let ids = Ids::new(&config.seed);
        let known = endpoints.application.endpoints.borrow();
        let connections = known.iter().map(|known| {
            let endpoint = Endpoint::from_id(known.id_internal);
            let kind = match endpoint {
                Endpoint::Input(_) => Kind::Receiver,
                Endpoint::Output(_) => Kind::Sender,
            };
            let id = ids.endpoint(kind, endpoints.application.root().ono(), known.id_internal);
            Connection::new(endpoint, kind, id)
        });
        let connections = connections.collect();
        drop(known);
        let node = Self(Rc::new(Shared {
            device: device.clone(),
            endpoints: endpoints.clone(),
            config,
            now: Box::new(now),
            ids,
            connections,
            store: RefCell::default(),
            changes: Changes::new(device),
            stored: Signal::default(),
            registration: RefCell::default(),
        }));
        node.0.refresh();
        node
    }

    /// The node's ID.
    pub fn id(&self) -> &str {
        &self.0.ids.node
    }

    /// Serves an HTTP client until it goes, or has asked for nothing for a while.
    ///
    /// What a client has asked for is done even if it goes before it is answered, so long as this
    /// is not dropped.
    pub async fn serve<S: Read + Write>(&self, stream: S, client: Client, clock: &impl Clock) {
        http::serve(&self.0, stream, client, clock).await;
    }

    /// Follows what becomes of the device, and carries out what clients have scheduled. This has
    /// to run for as long as the node is served.
    pub async fn run(&self, clock: &impl Clock) -> Infallible {
        let follow = pin!(async {
            loop {
                self.0.changes.wait().await;
                self.0.refresh();
            }
        });
        let schedules = self.0.connections.iter();
        let schedules = schedules.map(|connection| self.0.keep_schedule(connection, clock));
        let keep_schedules = async {
            join_all(schedules).await;
            pending().await // there are none
        };
        match select(follow, pin!(keep_schedules)).await {
            Either::Left((never, _)) | Either::Right((never, _)) => never,
        }
    }

    /// Keeps the node registered with the best of `registries` that answers, for as long as this
    /// runs. [`unregister`](Self::unregister) is then to be called, if there is time.
    pub async fn register(
        &self,
        registries: &Registries,
        connector: &impl Connect,
        clock: &impl Clock,
    ) -> Infallible {
        self.0.register(registries, connector, clock).await
    }

    /// Tells the registry that the node is going. Otherwise it takes some seconds to notice.
    pub async fn unregister(&self, connector: &impl Connect, clock: &impl Clock) {
        self.0.unregister(connector, clock).await;
    }

    /// The TXT record of the node's service, for when there is no registry.
    #[cfg(feature = "mdns")]
    pub(crate) fn service_records(&self) -> Vec<(&'static str, String)> {
        let mut records = Vec::from([
            ("api_proto", "http".into()),
            ("api_ver", describe::NODE_API.into()),
            ("api_auth", "false".into()),
        ]);
        let store = self.0.store.borrow();
        let counts = Kind::ALL.map(|kind| (kind.counter(), store.change_count(kind).to_string()));
        records.extend(counts);
        records
    }

    #[cfg(feature = "mdns")]
    pub(crate) fn device(&self) -> &Device {
        &self.0.device
    }

    #[cfg(feature = "mdns")]
    pub(crate) fn address(&self) -> SocketAddr {
        self.0.config.address
    }

    /// Whether a registry has the node.
    pub fn is_registered(&self) -> bool {
        self.0.registration.borrow().is_registered()
    }
}
