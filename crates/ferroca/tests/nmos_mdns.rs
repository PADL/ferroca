//! Whether a registry is found by mDNS, and a node where there is none, on this machine alone.

use ferroca::net::mdns::discover_nmos;
use ferroca::nmos::{Config, Connect, Node, Registries, Timestamp};
use ferroca::{Clock, Device, aes67::Description, aes67::Endpoints};
use mdns_sd::{IfKind, ServiceDaemon, ServiceEvent, ServiceInfo};
use std::cell::RefCell;
use std::io;
use std::time::{Duration, Instant};

/// Has everything take a tenth of the time, but for mDNS.
struct Hasty(Instant);

impl Clock for Hasty {
    fn now(&self) -> Duration {
        self.0.elapsed() * 10
    }

    async fn sleep(&self, duration: Duration) {
        tokio::time::sleep(duration / 10).await;
    }
}

/// Only takes note of where it is asked to connect.
#[derive(Default)]
struct Asked(RefCell<Vec<(String, u16)>>);

impl Connect for Asked {
    type Stream = embedded_io_adapters::tokio_1::FromTokio<tokio::io::DuplexStream>;
    type Error = io::Error;

    async fn connect(&self, host: &str, port: u16) -> io::Result<Self::Stream> {
        self.0.borrow_mut().push((host.into(), port));
        Err(io::ErrorKind::ConnectionRefused.into())
    }
}

fn registry(name: &str, port: u16, records: &[(&str, &str)]) -> ServiceInfo {
    let host = format!("{name}.local.");
    let service = "_nmos-register._tcp.local.";
    // the node cannot know which of these it can reach
    let addresses = "127.0.0.1,127.0.0.2";
    ServiceInfo::new(service, name, &host, addresses, port, records).unwrap()
}

#[tokio::test]
async fn a_node_is_found_until_a_registry_is() {
    let device = Device::new();
    let name = format!("Desk {}", std::process::id());
    device.device_manager().device_name.set(name.clone());
    let endpoints = Endpoints::add(&device, &device.root(), 4096, Description::default()).unwrap();
    let config = Config {
        seed: "desk".into(),
        address: "127.0.0.1:65124".parse().unwrap(),
        hostname: None,
        mac_address: [0; 6],
    };
    let node = Node::new(&device, &endpoints, config, Timestamp::from_system_clock);
    let registries = Registries::default();
    let (clock, asked) = (Hasty(Instant::now()), Asked::default());

    let other = ServiceDaemon::new().unwrap();
    other.disable_interface(IfKind::All).unwrap();
    other.enable_interface(IfKind::LoopbackV4).unwrap();
    let events = other.browse("_nmos-node._tcp.local.").unwrap();
    let fullname = format!("{name}._nmos-node._tcp.local.");

    let test = async {
        loop {
            match events.recv_async().await.unwrap() {
                ServiceEvent::ServiceResolved(node) if node.fullname == fullname => {
                    assert_eq!(node.port, 65_124);
                    let record = |name| node.get_property_val_str(name).unwrap();
                    assert_eq!((record("api_ver"), record("api_proto")), ("v1.3", "http"));
                    assert_eq!((record("ver_slf"), record("ver_rcv")), ("1", "0"));
                    break;
                }
                _ => {}
            }
        }
        // those that this cannot speak to, and then one that it can
        let usable = ("api_ver", "v1.2,v1.3");
        let old = [("api_ver", "v1.2"), ("api_proto", "http")];
        let secure = [usable, ("api_proto", "https")];
        let guarded = [usable, ("api_proto", "http"), ("api_auth", "true")];
        let good = [
            usable,
            ("api_proto", "http"),
            ("api_auth", "false"),
            ("pri", "10"),
        ];
        for (port, records) in [(1, &old[..]), (2, &secure), (3, &guarded), (4, &good)] {
            let name = format!("registry-{}-{port}", std::process::id());
            other.register(registry(&name, port, records)).unwrap();
        }
        loop {
            match events.recv_async().await.unwrap() {
                ServiceEvent::ServiceRemoved(_, gone) if gone == fullname => break,
                _ => {}
            }
        }
    };
    tokio::select! {
        result = discover_nmos(&node, &registries, &clock) => panic!("{:?}", result.unwrap_err()),
        never = node.register(&registries, &asked, &clock) => match never {},
        () = test => {}
        () = tokio::time::sleep(Duration::from_secs(20)) => panic!("it takes too long"),
    }
    let asked = asked.0.take();
    for address in ["127.0.0.1", "127.0.0.2"] {
        assert!(asked.contains(&(address.into(), 4)), "{asked:?}");
    }
    assert!(asked.iter().all(|(_, port)| *port == 4), "{asked:?}");
    let _ = other.shutdown();
}
