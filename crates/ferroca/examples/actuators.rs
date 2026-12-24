//! A mixer channel over TCP, UDP and a Unix socket: a gain, a mute, a polarity, a delay and
//! a source switch, where setting the gain or mute waits for (pretend) slow hardware.
//!
//! ```text
//! cargo run --features tokio --example actuators -- [port] [unix socket path]
//! ocacli -h localhost -p 65000
//! ```

use ferroca::classes::{Block, Delay, Gain, Mute, Polarity, Switch};
use ferroca::net::tokio::{serve_tcp, serve_udp, serve_unix};
use ferroca::types::{Manufacturer, MuteState, PolarityState, Product};
use ferroca::{Device, Status};
use std::rc::Rc;
use std::time::Duration;
use tokio::net::{TcpListener, UdpSocket, UnixListener};
use tokio::sync::Mutex;

/// Stands in for a UART: one request at a time, each taking a while.
#[derive(Default)]
struct Hardware(Mutex<()>);

impl Hardware {
    async fn request(&self, what: String) -> Result<(), Status> {
        let _port = self.0.lock().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        println!("hardware: {what}");
        Ok(())
    }
}

fn build(device: &Device) -> Result<(), ferroca::AddError> {
    let manager = device.device_manager();
    manager.device_name.set("ferroca actuators".into());
    manager.serial_number.set("1".into());
    manager.manufacturer.set(Manufacturer {
        name: "Example".into(),
        ..Default::default()
    });
    manager.product.set(Product {
        name: "Channel strip".into(),
        ..Default::default()
    });

    let hardware = Rc::new(Hardware::default());
    let channel = device.add_numbered(&device.root(), 4096, Block::new("Channel 1"))?;

    let gain = Gain::new("Gain");
    gain.gain.set_range(-80.0, 10.0);
    let port = hardware.clone();
    gain.gain.on_set(move |db| {
        let port = port.clone();
        async move {
            // this hardware has half-decibel steps, so say what it was really set to
            let db = (db * 2.0).round() / 2.0;
            port.request(format!("gain {db} dB")).await.map(|()| db)
        }
    });
    device.add_numbered(&channel, 4097, gain)?;

    let mute = Mute::new("Mute");
    mute.state.set(MuteState::Unmuted);
    mute.state.on_set(move |state| {
        let port = hardware.clone();
        async move { port.request(format!("{state:?}")).await.map(|()| state) }
    });
    device.add_numbered(&channel, 4098, mute)?;

    let polarity = Polarity::new("Polarity");
    polarity.state.set(PolarityState::NonInverted);
    device.add_numbered(&channel, 4099, polarity)?;

    let delay = Delay::new("Delay");
    delay.delay_time.set_range(0.0, 1.0);
    device.add_numbered(&channel, 4100, delay)?;

    let source = Switch::new("Source");
    source.position.set_range(0, 2);
    source
        .position_names
        .set(["Mic", "Line", "Network"].map(String::from).into());
    source.position_enable_flags.set(vec![true; 3]);
    device.add_numbered(&channel, 4101, source)?;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut arguments = std::env::args().skip(1);
    let port: u16 = arguments.next().map_or(Ok(65000), |port| port.parse())?;
    let path = arguments.next();

    let device = Device::new();
    build(&device)?;

    let tcp = TcpListener::bind(("0.0.0.0", port)).await?;
    let udp = UdpSocket::bind(("0.0.0.0", port)).await?;
    println!("listening on port {port}");
    let unix = async {
        match path {
            Some(path) => serve_unix(&device, &UnixListener::bind(path)?).await,
            None => std::future::pending().await,
        }
    };
    tokio::try_join!(serve_tcp(&device, &tcp), serve_udp(&device, &udp), unix)?;
    Ok(())
}
