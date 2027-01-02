//! An AES67 device with one stream input and one output, connected with OCA.

extern crate alloc;

mod device;
mod engine;
mod levels;
#[cfg(feature = "nmos")]
mod nmos;
mod ptp;
mod sources;

use engine::{Config, Engine};
use ferroca::Device;
use ferroca::aes67::{Clock, Endpoints};
use ferroca::net::mdns::{self, Advertisement};
use ferroca::net::tokio::serve_tcp;
use ferroca::types::{ModelGUID, TimeSourceSyncStatus};
use levels::Levels;
#[cfg(feature = "nmos")]
use nmos::Nmos;
use sources::Sources;
use std::error::Error;
use std::ffi::CString;
use std::future::pending;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use std::{env, process};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::time::{Interval, MissedTickBehavior, interval};

const USAGE: &str = "\
usage: ferroca-aes67 [options] <interface>

  --name <name>                what it is called (ferroca)
  --port <port>                where controllers connect, over TCP (65000)
  --send-to <address[:port]>   where the output goes, until a controller says (239.69.70.1:5004)
  --channels <n>               in each stream (2)
  --rate <hz>                  of their samples, until a controller says: 48000 or 96000 (48000)
  --link-offset <ms>           how long after a sample's time it is played (5)
  --launch-lead <us>           make packets this long before they go, for the system to keep: see README.md
  --record <file>              write what the input plays, as raw 32-bit samples
  --tone                       send 1 kHz, rather than samples that say which they are
  --ptp4l <socket>             where ptp4l says which clock it follows (/var/run/ptp4lro)
  --ptp-domain <n>             the PTP domain that ptp4l is in (0)
  --ptp-offset                 go by the time that ptp4l measures, not by the system's TAI clock
  --ptp-clock <device>         or by a network card's clock that ptp4l keeps, such as /dev/ptp0";

#[cfg(feature = "nmos")]
use nmos::USAGE as NMOS_USAGE;
#[cfg(not(feature = "nmos"))]
const NMOS_USAGE: &str = "";

/// Beginning with whose model it is: PADL's, so a device of your own needs another.
const MODEL: ModelGUID = ModelGUID {
    reserved: [0],
    mfr_code: [0x0a, 0xe9, 0x1b],
    model_code: [0xfe, 0, 0, 1],
};

fn every(milliseconds: u64) -> Interval {
    let mut ticks = interval(Duration::from_millis(milliseconds));
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    ticks
}

/// Passes on what `ptp4l` says of the clock, and what time it is, if not the system's. When it no
/// longer says, the time goes on from what it was.
async fn follow(
    ptp: &mut ptp::Client,
    path: PathBuf,
    time: Time,
    engine: &Engine,
    clock: &Clock,
    endpoints: &Endpoints,
) {
    let mut ticks = every(1000);
    let mut last = None;
    let mut steady = ptp::Steady::default();
    loop {
        ticks.tick().await;
        let mut now = ptp.ask(&path).await;
        if let Some(now) = &mut now {
            let is_synchronized = now.sync_status == TimeSourceSyncStatus::Synchronized;
            let ahead = match &time {
                Time::System => None,
                Time::Offset => ptp.ask_time(&path).await,
                Time::Clock(clock) if is_synchronized => engine::read_clock(clock),
                Time::Clock(_) => None,
            };
            if let Some(ahead) = ahead {
                engine.set_time(steady.add(now.grandmaster, ahead));
                // only observing, ptp4l never says so itself
                now.sync_status = TimeSourceSyncStatus::Synchronized;
            } else if time == Time::Offset || is_synchronized && time != Time::System {
                now.sync_status = TimeSourceSyncStatus::Unsynchronized;
            }
        }
        if now == last {
            continue;
        }
        last = now;
        clock.set(now);
        match now {
            Some(ptp) => println!("PTP: {}, {:?}", ptp.reference(), ptp.sync_status),
            None => println!("PTP: ptp4l no longer answers"),
        }
        // an SDP does not name a clock that the samples do not go by
        let followed = now.filter(|ptp| ptp.sync_status == TimeSourceSyncStatus::Synchronized);
        engine.set_grandmaster(followed.map(|ptp| (ptp.grandmaster, ptp.domain)));
        if let Some(sdp) = engine.sdp() {
            endpoints.set_sdp(0, sdp);
        }
    }
}

/// Passes on whether the input's stream still comes, which streams there are, and how loud.
async fn watch(engine: &Engine, endpoints: &Endpoints, levels: &Levels, mut sources: Sources) {
    let mut ticks = every(100);
    let mut unrecorded = 0;
    loop {
        ticks.tick().await;
        for heard in engine.poll() {
            sources.hear(heard);
        }
        levels.update();
        let input = device::check_input(engine, endpoints);
        if input.unrecorded != unrecorded {
            unrecorded = input.unrecorded;
            eprintln!("{unrecorded} samples could not be recorded in time");
        }
    }
}

/// Keeps the name by which controllers find the device the same as its own.
async fn advertise(device: &Device, mut advertisement: Result<Advertisement, mdns::Error>) {
    let mut ticks = every(1000);
    while let Ok(advertised) = &mut advertisement {
        ticks.tick().await;
        if let Err(error) = advertised.refresh(device) {
            advertisement = Err(error);
        }
    }
    if let Err(error) = advertisement {
        eprintln!("controllers will not find this by themselves: {error}");
    }
    pending().await
}

struct Options {
    config: Config,
    control_port: u16,
    ptp4l: PathBuf,
    ptp_domain: u8,
    time: Time,
    #[cfg(feature = "nmos")]
    nmos: nmos::Options,
}

/// What PTP's time is taken from.
#[derive(PartialEq)]
enum Time {
    /// The system's TAI clock.
    System,
    /// What `ptp4l` measures of the system's clock.
    Offset,
    /// A network card's clock.
    Clock(CString),
}

fn options(mut args: impl Iterator<Item = String>) -> Result<Options, Box<dyn Error>> {
    let mut config = Config {
        interface: String::new(),
        name: "ferroca".into(),
        destination: "239.69.70.1".into(),
        port: 5004,
        recording: None,
        rate: device::RATES[0],
        link_offset_us: 5000,
        most_link_offset_us: 50_000,
        launch_lead_us: 0,
        channels: 2,
        is_tone: false,
        has_levels: true,
    };
    let mut control_port = 65000;
    let mut ptp4l = PathBuf::from(ptp::SOCKET);
    let mut ptp_domain = 0;
    let mut time = Time::System;
    #[cfg(feature = "nmos")]
    let mut nmos = nmos::Options::default();
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} what?"));
        match arg.as_str() {
            "--name" => config.name = value()?,
            "--port" => control_port = value()?.parse()?,
            "--send-to" => {
                let value = value()?;
                let (address, port) = value.split_once(':').unwrap_or((&value, "5004"));
                config.destination = address.into();
                config.port = port.parse()?;
            }
            "--channels" => config.channels = value()?.parse()?,
            "--rate" => config.rate = value()?.parse()?,
            "--link-offset" => {
                let ms: u32 = value()?.parse()?;
                if !(3..=1000).contains(&ms) {
                    return Err("the link offset can be 3 to 1000 ms".into());
                }
                config.link_offset_us = ms * 1000;
            }
            "--launch-lead" => {
                let us: u32 = value()?.parse()?;
                // a tick is 1 ms, and what sends them does not keep them for long
                if !(1500..=10_000).contains(&us) {
                    return Err("packets can be made 1500 to 10000 us before they go".into());
                }
                config.launch_lead_us = us;
            }
            "--record" => config.recording = Some(value()?),
            "--tone" => config.is_tone = true,
            "--ptp4l" => ptp4l = value()?.into(),
            "--ptp-domain" => ptp_domain = value()?.parse()?,
            "--ptp-offset" => time = Time::Offset,
            "--ptp-clock" => time = Time::Clock(CString::new(value()?)?),
            #[cfg(feature = "nmos")]
            "--nmos-port" => nmos.port = value()?.parse()?,
            #[cfg(feature = "nmos")]
            "--registry" => nmos.registry = Some(nmos::parse_registry(&value()?)?),
            _ if arg.starts_with('-') || !config.interface.is_empty() => {
                return Err(format!("what is {arg}?").into());
            }
            _ => config.interface = arg,
        }
    }
    if config.interface.is_empty() {
        return Err("which interface?".into());
    }
    if config.launch_lead_us != 0 && time != Time::System {
        return Err("--launch-lead needs the time to be the system's".into());
    }
    Ok(Options {
        config,
        control_port,
        ptp4l,
        ptp_domain,
        time,
        #[cfg(feature = "nmos")]
        nmos,
    })
}

async fn run(options: Options) -> Result<(), Box<dyn Error>> {
    let Options { config, .. } = options;
    let port = options.control_port;
    let listener = TcpListener::bind(("0.0.0.0", port)).await?;
    let mut ptp = ptp::Client::open(options.ptp_domain)?;
    let engine = Rc::new(Engine::open(&config)?);
    if !engine.is_realtime() {
        eprintln!("without realtime priority: audio may break up when the machine is busy");
    }
    if options.time == Time::System && !engine::knows_tai() {
        eprintln!("the system's time is not PTP's: it does not know how far TAI is from UTC");
    }
    let device = Device::new();
    let manager = device.device_manager();
    manager.model_guid.set(MODEL);
    // there may be several of this on one interface
    let mac_address = engine.mac_address();
    let address = mac_address.map(|byte| format!("{byte:02x}")).concat();
    manager.serial_number.set(format!("{address}-{port}"));
    let (endpoints, registry, clock) = device::build(&device, &engine, &config)?;
    let levels = Levels::add(&device, &engine)?;
    let advertisement =
        Advertisement::new(&device, listener.local_addr()?, Some(&config.interface));
    if config.recording.is_some() {
        println!("recording from sample {}", engine.recording_start());
    }
    if let Time::Clock(path) = &options.time
        && engine::read_clock(path).is_none()
    {
        let path = path.to_string_lossy();
        return Err(format!("{path} cannot be read as a clock").into());
    }
    #[cfg(feature = "nmos")]
    let nmos = {
        let seed = manager.serial_number.get();
        let address = engine.address().0;
        Nmos::open(
            &device,
            &endpoints,
            address,
            seed,
            mac_address,
            options.nmos,
        )
        .await?
    };
    #[cfg(feature = "nmos")]
    let run_nmos = nmos.run();
    #[cfg(not(feature = "nmos"))]
    let run_nmos = pending::<Result<(), std::io::Error>>();
    println!("listening on port {port}");
    // so that the end of the recording is written
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        served = serve_tcp(&device, &listener) => served?,
        served = run_nmos => served?,
        () = advertise(&device, advertisement) => {}
        () = watch(&engine, &endpoints, &levels, Sources::new(registry)) => {}
        () = follow(&mut ptp, options.ptp4l, options.time, &engine, &clock, &endpoints) => {}
        _ = interrupt.recv() => {}
        _ = terminate.recv() => {}
    }
    #[cfg(feature = "nmos")]
    nmos.close().await;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let options = options(env::args().skip(1)).unwrap_or_else(|error| {
        eprintln!("{error}\n\n{USAGE}{NMOS_USAGE}");
        process::exit(2);
    });
    if let Err(error) = run(options).await {
        eprintln!("{error}");
        process::exit(1);
    }
}
