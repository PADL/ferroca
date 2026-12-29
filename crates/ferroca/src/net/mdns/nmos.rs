//! IS-04's use of mDNS: to find a registry, or to be found where there is none.

use super::super::service_name;
use super::{Error, host_name, start, stop};
use crate::Clock;
use crate::nmos::{NODE_API, Node, Registries, Registry};
use core::convert::Infallible;
use core::pin::pin;
use futures_util::future::{Either, select};
use mdns_sd::{IfKind, ResolvedService, ServiceDaemon, ServiceEvent, ServiceInfo};
use std::collections::BTreeMap;
use std::format;
use std::string::{String, ToString};
use std::time::Duration;
use std::vec::Vec;

const REGISTRY: &str = "_nmos-register._tcp.local.";
const NODE: &str = "_nmos-node._tcp.local.";
/// How long to look for a registry before the node is advertised instead.
const SEARCH: Duration = Duration::from_secs(5);
/// How often to see whether what is advertised is still so.
const LOOK: Duration = Duration::from_secs(1);

/// The registry that a service is, if this can speak to it.
fn registry(service: &ResolvedService) -> Option<Registry> {
    let record = |name| service.get_property_val_str(name);
    let mut versions = record("api_ver")?.split(',');
    let is_usable = versions.any(|version| version.trim() == NODE_API)
        && record("api_proto").unwrap_or("http") == "http"
        && record("api_auth").unwrap_or("false") != "true";
    if !is_usable {
        return None;
    }
    // any would do, but it is to be the same each time
    let address = service.get_addresses_v4().into_iter().min()?;
    Some(Registry {
        // a registry that is not to be used yet has 100 or more
        priority: record("pri")
            .and_then(|pri| pri.parse().ok())
            .unwrap_or(100),
        ..Registry::new(address.to_string(), service.get_port())
    })
}

/// Which stops when it is dropped.
struct Daemon(ServiceDaemon);

impl Drop for Daemon {
    fn drop(&mut self) {
        stop(&self.0);
    }
}

/// What the node is advertised with: its name, and its TXT record.
type Service = (String, Vec<(&'static str, String)>);

/// Keeps `registries` those that there are, for as long as this runs. While there are none, the
/// node is advertised, for controllers to find it by itself.
///
/// This is not for a node that has been told which registry to use.
pub async fn discover_nmos(
    node: &Node,
    registries: &Registries,
    clock: &impl Clock,
) -> Result<Infallible, Error> {
    let address = node.address();
    let interface = IfKind::Addr(address.ip());
    let daemon = Daemon(start(&interface)?);
    let events = daemon.0.browse(REGISTRY)?;
    let mut found = BTreeMap::new();
    let mut advertised: Option<Service> = None;
    let info = |(name, records): &Service| -> Result<ServiceInfo, Error> {
        let host = format!("{}.local.", host_name("nmos", name));
        let port = address.port();
        ServiceInfo::new(NODE, name, &host, address.ip(), port, &records[..])
    };
    let start = clock.now();
    loop {
        match select(pin!(events.recv_async()), pin!(clock.sleep(LOOK))).await {
            Either::Left((event, _)) => match event.map_err(|_| Error::Msg("it stopped".into()))? {
                ServiceEvent::ServiceResolved(service) => {
                    match registry(&service) {
                        Some(registry) => found.insert(service.fullname, registry),
                        None => found.remove(&service.fullname),
                    };
                    registries.set(found.values().cloned());
                }
                ServiceEvent::ServiceRemoved(_, name) => {
                    found.remove(&name);
                    registries.set(found.values().cloned());
                }
                _ => {}
            },
            Either::Right(_) => {
                let is_alone = found.is_empty() && !node.is_registered();
                let is_wanted = is_alone && clock.now().saturating_sub(start) >= SEARCH;
                let service = (service_name(node.device()), node.service_records());
                let wanted = is_wanted.then_some(service);
                if wanted == advertised {
                    continue;
                }
                let name = |service: &Option<Service>| service.as_ref().map(|one| one.0.clone());
                if let Some(old) = &advertised
                    && name(&wanted) != name(&advertised)
                {
                    daemon.0.unregister(info(old)?.get_fullname())?;
                }
                if let Some(new) = &wanted {
                    daemon.0.register(info(new)?)?;
                }
                advertised = wanted;
            }
        }
    }
}
