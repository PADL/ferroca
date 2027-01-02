//! Advertising by mDNS, so that controllers find the device by themselves.

#[cfg(feature = "nmos")]
mod nmos;

#[cfg(feature = "nmos")]
pub use nmos::discover_nmos;

use super::{SERVICE, service_name, service_records};
use crate::Device;
use mdns_sd::{IfKind, IfPredicate, ServiceDaemon, ServiceInfo};
use std::net::SocketAddr;
use std::string::{String, ToString};
use std::time::Duration;
use std::{fmt, format};

pub use mdns_sd::Error;

/// The device's service, which is there until this is dropped.
///
/// It is answered for on a thread of its own, beside whatever else answers mDNS on this machine.
pub struct Advertisement {
    daemon: Daemon,
    address: SocketAddr,
    interface: IfKind,
    /// What is advertised: its name, and its TXT record.
    service: (String, [(&'static str, String); 4]),
}

impl fmt::Debug for Advertisement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Advertisement")
            .field("address", &self.address)
            .field("service", &self.service)
            .finish_non_exhaustive()
    }
}

impl Advertisement {
    /// Advertises that `device` is served at `address`, which is what its listener is bound to.
    ///
    /// If that is any address, it is advertised with each that this machine has, or that the
    /// network interface called `interface` has. The device should have its name, its model's
    /// GUID and its serial number by now.
    pub fn new(
        device: &Device,
        address: SocketAddr,
        interface: Option<&str>,
    ) -> Result<Self, Error> {
        let name = interface.map(String::from);
        let interface = IfKind::Predicate(IfPredicate::new(move |interface| {
            let ip = interface.ip();
            let is_served = match address.ip() {
                any if any.is_unspecified() => {
                    // a socket of IPv6's is taken to serve IPv4 too, as it does unless told not to
                    (ip.is_ipv4() || address.is_ipv6()) && !ip.is_loopback()
                }
                one => ip == one,
            };
            is_served && name.as_ref().is_none_or(|name| *name == interface.name)
        }));
        let advertisement = Self {
            daemon: Daemon::start(&interface)?,
            address,
            interface,
            service: (service_name(device), service_records(device)),
        };
        advertisement.register()?;
        Ok(advertisement)
    }

    /// Advertises what the device is called now, if a controller has renamed it, say.
    pub fn refresh(&mut self, device: &Device) -> Result<(), Error> {
        let service = (service_name(device), service_records(device));
        if service == self.service {
            return Ok(());
        }
        let info = self.info()?;
        self.daemon.0.unregister(info.get_fullname())?;
        self.service = service;
        self.register()
    }

    fn register(&self) -> Result<(), Error> {
        self.daemon.0.register(self.info()?)
    }

    fn info(&self) -> Result<ServiceInfo, Error> {
        let (name, records) = &self.service;
        let service = format!("{SERVICE}.local.");
        let host = format!("{}.local.", host_name("oca", name));
        let port = self.address.port();
        let mut info = ServiceInfo::new(&service, name, &host, "", port, &records[..])?;
        info.set_interfaces([self.interface.clone()].into());
        Ok(info.enable_addr_auto())
    }
}

/// A daemon that stops when it is dropped.
struct Daemon(ServiceDaemon);

impl Daemon {
    /// Starts to speak mDNS, neither heard nor answered on any other interface.
    fn start(interface: &IfKind) -> Result<Self, Error> {
        let daemon = Self(ServiceDaemon::new()?);
        daemon.0.disable_interface(IfKind::All)?;
        daemon.0.enable_interface(interface.clone())?;
        Ok(daemon)
    }
}

impl Drop for Daemon {
    /// Says that its services have gone, which takes a moment.
    fn drop(&mut self) {
        if let Ok(stopped) = self.0.shutdown() {
            let _ = stopped.recv_timeout(Duration::from_secs(1));
        }
    }
}

/// A host's name may have only letters, digits and hyphens. This is not the machine's own
/// name, for which something else may answer.
fn host_name(kind: &str, name: &str) -> String {
    let is_plain = |c: char| c.is_ascii_alphanumeric();
    let words = name.split(|c| !is_plain(c)).filter(|word| !word.is_empty());
    let mut host = kind.to_string();
    for word in words {
        host.push('-');
        host.push_str(&word.to_ascii_lowercase());
    }
    host.truncate(63);
    host.trim_end_matches('-').into()
}
