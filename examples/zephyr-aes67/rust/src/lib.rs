//! An AES67 device on Zephyr, controlled over OCA.

#![no_std]

extern crate alloc;

// what the Linux example, which shares some of this, has from `std`
macro_rules! println {
    ($($arg:tt)*) => { zephyr_port::println!($($arg)*) };
}
macro_rules! eprintln {
    ($($arg:tt)*) => { zephyr_port::println!($($arg)*) };
}

#[path = "../../../aes67/src/device.rs"]
mod device;
#[allow(dead_code)] // some of it is for Linux
#[path = "../../../aes67/src/engine.rs"]
mod engine;
mod ptp;
#[path = "../../../aes67/src/sources.rs"]
mod sources;

use alloc::{boxed::Box, format, rc::Rc};
use core::time::Duration;
use engine::Engine;
use ferroca::aes67::{Clock, Endpoints};
use ferroca::types::{Manufacturer, ModelGUID, Product, TimeSourceSyncStatus};
use ferroca::{Clock as _, Device};
use futures_util::future::{Either, select};
use sources::Sources;
use zephyr_port::{Board, Controls, Reactor, Socket};

const PORT: u16 = 65000;
const CHANNELS: u16 = 2;

type Error = Box<dyn core::error::Error>;

async fn serve(device: &Device, reactor: &Reactor) -> Result<(), zephyr_port::Error> {
    let listener = Socket::listen(reactor, PORT)?;
    let datagrams = Socket::datagram(reactor, PORT)?;
    println!("listening on port {PORT}");
    if let Err(error) = zephyr_port::advertise(device, PORT) {
        println!("controllers will not find this by themselves: {error}");
    }
    let tcp = ferroca::net::serve_accepted(
        async || listener.accept().await,
        async |socket: Socket<'_>| {
            let result = device.serve(&socket, &socket, reactor).await;
            println!("a controller went: {result:?}");
        },
    );
    ferroca::net::try_both(tcp, device.serve_datagrams(&datagrams, reactor)).await
}

/// Passes on how the clock keeps to PTP and, while it does, what time it is. When it no longer
/// does, the time goes on from what it was.
async fn follow(engine: &Engine, clock: &Clock, endpoints: &Endpoints, reactor: &Reactor) {
    let mut last = None;
    loop {
        reactor.sleep(Duration::from_millis(250)).await;
        let now = ptp::status(last);
        let followed = now.filter(|ptp| ptp.sync_status == TimeSourceSyncStatus::Synchronized);
        if followed.is_some()
            && let Some(ahead) = engine::read_clock(c"")
        {
            engine.set_time(ahead);
        }
        if now == last {
            continue;
        }
        last = now;
        clock.set(now);
        match now {
            Some(ptp) => println!("PTP: {}, {:?}", ptp.reference(), ptp.sync_status),
            None => println!("PTP: no grandmaster"),
        }
        // an SDP does not name a clock that the samples do not go by
        engine.set_grandmaster(followed.map(|ptp| (ptp.grandmaster, ptp.domain)));
        if let Some(sdp) = engine.sdp() {
            endpoints.set_sdp(0, sdp);
        }
    }
}

/// Passes on whether the input's stream still comes, and which streams there are.
async fn watch(engine: &Engine, endpoints: &Endpoints, mut sources: Sources, reactor: &Reactor) {
    loop {
        reactor.sleep(Duration::from_millis(100)).await;
        for heard in engine.poll() {
            sources.hear(heard);
        }
        device::check_input(engine, endpoints);
    }
}

async fn run(reactor: &Reactor) -> Result<(), Error> {
    let [a, b, c, d, e, f] = zephyr_port::mac_address();
    let name = zephyr_port::given_name().unwrap_or_else(|| format!("ferroca-aes67-{f:02x}"));
    println!("{name}");
    ptp::start_address();
    let board = Board::open();
    while !ptp::has_address() {
        reactor.sleep(Duration::from_millis(100)).await;
    }
    let (link_offset_us, most_link_offset_us) = ptp::link_offsets_us();
    let config = engine::Config {
        interface: "Ethernet".into(),
        recording: Some(format!("{name}.raw")),
        name,
        // so that no two have the same, until a controller says
        destination: format!("239.69.{e}.{f}"),
        port: 5004,
        rate: device::RATES[0],
        link_offset_us,
        most_link_offset_us,
        launch_lead_us: ptp::launch_lead_us(),
        channels: CHANNELS,
        // a board may have headphones, and a test looks at which samples they are
        is_tone: cfg!(target_os = "none"),
        // the headphones have a gain and meters of their own
        has_levels: false,
    };
    let engine = Rc::new(Engine::open(&config)?);

    let device = Device::with_config(ferroca::Config::small());
    let manager = device.device_manager();
    // whose begins with PADL's code, so a device of your own needs another
    manager.model_guid.set(ModelGUID {
        reserved: [0],
        mfr_code: [0x0a, 0xe9, 0x1b],
        model_code: [0xfe, 0, 0, 4],
    });
    let serial_number = format!("{a:02x}{b:02x}{c:02x}{d:02x}{e:02x}{f:02x}");
    manager.serial_number.set(serial_number);
    manager.manufacturer.set(Manufacturer {
        name: "Example".into(),
        ..Default::default()
    });
    manager.product.set(Product {
        name: "AES67 endpoint".into(),
        ..Default::default()
    });
    let (endpoints, registry, clock) =
        device::build(&device, &engine, &config).expect("the numbers are all different");
    let controls = Controls::add(&device, &board).expect("and so are these");

    let following = follow(&engine, &clock, &endpoints, reactor);
    let watching = watch(&engine, &endpoints, Sources::new(registry), reactor);
    let serving = ferroca::net::try_both(serve(&device, reactor), controls.run(reactor));
    futures_util::pin_mut!(following, watching, serving);
    let others = select(following, watching);
    match select(serving, others).await {
        Either::Left((served, _)) => Ok(served?),
        Either::Right(_) => Ok(()),
    }
}

#[unsafe(no_mangle)]
extern "C" fn ferroca_main() {
    let reactor: &'static Reactor = Box::leak(Box::default());
    if let Err(error) = reactor.block_on(run(reactor)) {
        println!("stopped: {error}");
    }
}
