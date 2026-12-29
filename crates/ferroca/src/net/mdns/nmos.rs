//! IS-04's use of mDNS: to find a registry, or to be found where there is none.

use super::super::service_name;
use super::{Daemon, Error, host_name};
use crate::Clock;
use crate::nmos::{NODE_API, Node, Registries, Registry};
use core::convert::Infallible;
use core::pin::pin;
use futures_util::future::{Either, select};
use mdns_sd::{IfKind, ResolvedService, ServiceEvent, ServiceInfo};
use std::collections::BTreeMap;
use std::format;
use std::net::SocketAddr;
use std::string::{String, ToString};
use std::time::Duration;
use std::vec::Vec;

const REGISTRY: &str = "_nmos-register._tcp.local.";
const NODE: &str = "_nmos-node._tcp.local.";
/// How long to look for a registry before the node is advertised instead.
const SEARCH: Duration = Duration::from_secs(5);
/// How often to see whether what is advertised is still so.
const LOOK: Duration = Duration::from_secs(1);

/// The registry that a service is, at each of its addresses, if this can speak to it. The node may
/// not be able to reach them all, and tries one after another.
fn read_registry(service: &ResolvedService) -> Vec<Registry> {
    let record = |name| service.get_property_val_str(name);
    let mut versions = record("api_ver").unwrap_or_default().split(',');
    let is_usable = versions.any(|version| version.trim() == NODE_API)
        && record("api_proto").unwrap_or("http") == "http"
        && record("api_auth").unwrap_or("false") != "true";
    if !is_usable {
        return Vec::new();
    }
    // a registry that is not to be used yet has 100 or more
    let priority = record("pri").and_then(|pri| pri.parse().ok());
    let mut addresses = Vec::from_iter(service.get_addresses_v4());
    addresses.sort();
    let registries = addresses.into_iter().map(|address| Registry {
        priority: priority.unwrap_or(100),
        ..Registry::new(address.to_string(), service.get_port())
    });
    registries.collect()
}

/// What the node is advertised with: its name, and its TXT record.
type Service = (String, Vec<(&'static str, String)>);

/// The node's service, which is only there while it is wanted.
struct NodeService<'a> {
    daemon: &'a Daemon,
    address: SocketAddr,
    advertised: Option<Service>,
}

impl NodeService<'_> {
    fn info(&self, (name, records): &Service) -> Result<ServiceInfo, Error> {
        let host = format!("{}.local.", host_name("nmos", name));
        let (ip, port) = (self.address.ip(), self.address.port());
        ServiceInfo::new(NODE, name, &host, ip, port, &records[..])
    }

    fn set(&mut self, wanted: Option<Service>) -> Result<(), Error> {
        if wanted == self.advertised {
            return Ok(());
        }
        if let Some(old) = &self.advertised
            && wanted.as_ref().map(|new| &new.0) != Some(&old.0)
        {
            let info = self.info(old)?;
            self.daemon.0.unregister(info.get_fullname())?;
        }
        if let Some(new) = &wanted {
            self.daemon.0.register(self.info(new)?)?;
        }
        self.advertised = wanted;
        Ok(())
    }
}

/// Keeps `registries` up to date with those that mDNS finds, for as long as this runs. While there
/// are none, the node is advertised, for controllers to find it by itself.
///
/// This is not for a node that has been told which registry to use.
pub async fn discover_nmos(
    node: &Node,
    registries: &Registries,
    clock: &impl Clock,
) -> Result<Infallible, Error> {
    let address = node.address();
    let daemon = Daemon::start(&IfKind::Addr(address.ip()))?;
    let events = daemon.0.browse(REGISTRY)?;
    let mut service = NodeService {
        daemon: &daemon,
        address,
        advertised: None,
    };
    let mut found = BTreeMap::new();
    let start = clock.now();
    loop {
        let event = match select(pin!(events.recv_async()), pin!(clock.sleep(LOOK))).await {
            Either::Left((event, _)) => event.map_err(|_| Error::Msg("it stopped".into()))?,
            Either::Right(_) => {
                let is_alone = found.is_empty() && !node.is_registered();
                let is_wanted = is_alone && clock.now().saturating_sub(start) >= SEARCH;
                let name = || service_name(node.device());
                service.set(is_wanted.then(|| (name(), node.service_records())))?;
                continue;
            }
        };
        match event {
            ServiceEvent::ServiceResolved(service) => match read_registry(&service) {
                usable if usable.is_empty() => found.remove(&service.fullname),
                usable => found.insert(service.fullname, usable),
            },
            ServiceEvent::ServiceRemoved(_, name) => found.remove(&name),
            _ => continue,
        };
        registries.set(found.values().flatten().cloned());
    }
}
