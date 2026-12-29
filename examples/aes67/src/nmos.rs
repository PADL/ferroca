//! The device as NMOS controllers have it. It is only here with the feature `nmos`.

use ferroca::Device;
use ferroca::aes67::Endpoints;
use ferroca::net::mdns::discover_nmos;
use ferroca::net::tokio::{TokioClock, TokioConnector, serve_nmos};
use ferroca::nmos::{Config, Node, Registries, Registry, Timestamp};
use std::future::pending;
use std::net::Ipv4Addr;
use std::time::Duration;
use std::{fs, io};
use tokio::net::TcpListener;
use tokio::time::timeout;

pub const USAGE: &str = "
  --nmos-port <port>           where NMOS controllers connect, over HTTP (8080)
  --registry <host[:port]>     the NMOS registry to use, rather than find one by mDNS";

pub struct Options {
    pub port: u16,
    pub registry: Option<Registry>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            port: 8080,
            registry: None,
        }
    }
}

pub fn parse_registry(text: &str) -> Result<Registry, std::num::ParseIntError> {
    let (host, port) = text.split_once(':').unwrap_or((text, "80"));
    Ok(Registry::new(host, port.parse()?))
}

pub struct Nmos {
    node: Node,
    listener: TcpListener,
    registries: Registries,
    /// Whether there may be other registries than those.
    is_searching: bool,
}

impl Nmos {
    /// `seed` is what no other device has, whose NMOS IDs are made of it.
    pub async fn open(
        device: &Device,
        endpoints: &Endpoints,
        address: Ipv4Addr,
        seed: String,
        mac_address: [u8; 6],
        options: Options,
    ) -> io::Result<Self> {
        let hostname = fs::read_to_string("/proc/sys/kernel/hostname").ok();
        let config = Config {
            seed,
            address: (address, options.port).into(),
            hostname: hostname.map(|name| name.trim().into()),
            mac_address,
        };
        Ok(Self {
            listener: TcpListener::bind(config.address).await?,
            node: Node::new(device, endpoints, config, Timestamp::from_system_clock),
            is_searching: options.registry.is_none(),
            registries: Registries::new(options.registry),
        })
    }

    pub async fn run(&self) -> io::Result<()> {
        let clock = TokioClock::default();
        let discover = async {
            if self.is_searching {
                let Err(error) = discover_nmos(&self.node, &self.registries, &clock).await;
                eprintln!("NMOS controllers will not find this by themselves: {error}");
            }
            pending().await
        };
        tokio::select! {
            served = serve_nmos(&self.node, &self.listener) => served,
            never = self.node.run(&clock) => match never {},
            never = self.node.register(&self.registries, &TokioConnector, &clock) => match never {},
            () = discover => Ok(()),
        }
    }

    /// Tells the registry that this is going, unless it takes too long to answer.
    pub async fn close(&self) {
        let clock = TokioClock::default();
        let unregister = self.node.unregister(&TokioConnector, &clock);
        let _ = timeout(Duration::from_secs(1), unregister).await;
    }
}
