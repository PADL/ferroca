//! A mixer channel on Zephyr, controlled over TCP and UDP.

#![no_std]

extern crate alloc;

use alloc::{borrow::ToOwned, boxed::Box, format, vec};
use core::cell::Cell;
use core::time::Duration;
use ferroca::classes::{Block, Delay, Gain, Mute, Polarity, Switch};
use ferroca::types::{Manufacturer, ModelGUID, MuteState, PolarityState, Product};
use ferroca::{AddError, Clock, Config, Device, Status};
use zephyr_port::{Reactor, Socket, println};

const PORT: u16 = 65000;

/// Where a request would go out on a UART, or some such, and its reply be waited for.
async fn hardware_request(reactor: &Reactor) -> Result<(), Status> {
    reactor.sleep(Duration::from_millis(20)).await;
    Ok(())
}

fn build(device: &Device, reactor: &'static Reactor) -> Result<(), AddError> {
    let manager = device.device_manager();
    manager.device_name.set("ferroca on Zephyr".into());
    // whose begins with PADL's code, so a device of your own needs another
    manager.model_guid.set(ModelGUID {
        reserved: [0],
        mfr_code: [0x0a, 0xe9, 0x1b],
        model_code: [0xfe, 0, 0, 2],
    });
    let [a, b, c, d, e, f] = zephyr_port::mac_address();
    let serial_number = format!("{a:02x}{b:02x}{c:02x}{d:02x}{e:02x}{f:02x}");
    manager.serial_number.set(serial_number);
    manager.manufacturer.set(Manufacturer {
        name: "Example".into(),
        ..Default::default()
    });
    manager.product.set(Product {
        name: "Channel strip".into(),
        ..Default::default()
    });

    let channel = device.add_numbered(&device.root(), 4096, Block::new("Channel 1"))?;

    let gain = Gain::new("Gain");
    gain.gain.set_range(-80.0, 10.0);
    gain.gain.on_set(move |db| async move {
        // this hardware has half-decibel steps, so say what it was really set to
        let steps = (db * 2.0) as i32;
        hardware_request(reactor).await?;
        println!("gain set to {} dB", steps as f32 / 2.0);
        Ok(steps as f32 / 2.0)
    });
    device.add_numbered(&channel, 4097, gain)?;

    let mute = Mute::new("Mute");
    mute.state.set(MuteState::Unmuted);
    mute.state.on_set(move |state| async move {
        hardware_request(reactor).await?;
        println!("{state:?}");
        Ok(state)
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
        .set(["Mic", "Line", "Network"].map(ToOwned::to_owned).into());
    source.position_enable_flags.set(vec![true; 3]);
    device.add_numbered(&channel, 4101, source)?;
    Ok(())
}

async fn serve(device: &Device, reactor: &Reactor) -> Result<(), zephyr_port::Error> {
    let listener = Socket::listen(reactor, PORT)?;
    let datagrams = Socket::datagram(reactor, PORT)?;
    println!("listening on port {PORT}");
    if let Err(error) = zephyr_port::advertise(device, PORT) {
        println!("controllers will not find this by themselves: {error}");
    }
    let connected = Cell::new(0);
    let tcp = ferroca::net::serve_accepted(
        async || listener.accept().await,
        async |socket: Socket<'_>| {
            connected.set(connected.get() + 1);
            println!("{} connected", connected.get());
            let result = device.serve(&socket, &socket, reactor).await;
            connected.set(connected.get() - 1);
            println!("one went: {result:?}; {} connected", connected.get());
        },
    );
    let udp = device.serve_datagrams(&datagrams, reactor);
    ferroca::net::try_both(tcp, udp).await
}

#[unsafe(no_mangle)]
extern "C" fn ferroca_main() {
    // for as long as the device is on
    let reactor: &'static Reactor = Box::leak(Box::default());
    let device = Device::with_config(Config::small());
    build(&device, reactor).expect("the numbers are all different");
    let result = reactor.block_on(serve(&device, reactor));
    println!("stopped: {result:?}");
}
