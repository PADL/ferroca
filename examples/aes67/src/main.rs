//! An AES67 device with one stream input and one output, connected with OCA.

mod engine;
mod ptp;
mod sources;

use engine::{Config, End, Engine};
use ferroca::aes67::*;
use ferroca::classes::CounterNotifier;
use ferroca::net::mdns::{self, Advertisement};
use ferroca::net::tokio::serve_tcp;
use ferroca::types::{IP4NetworkSettings, ModelGUID, ONo, TimeSourceSyncStatus};
use ferroca::{AddError, Device, Status};
use sources::Sources;
use std::error::Error;
use std::future::pending;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use std::{env, fs, process};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::time::{Interval, MissedTickBehavior, interval};

const USAGE: &str = "\
usage: ferroca-aes67 [options] <interface>

  --name <name>                what it is called (ferroca)
  --port <port>                where controllers connect, over TCP (65000)
  --send-to <address[:port]>   where the output goes, until a controller says (239.69.70.1:5004)
  --channels <n>               in each stream (2)
  --link-offset <ms>           how long after a sample's time it is played (5)
  --record <file>              write what the input plays, as raw 32-bit samples
  --tone                       send 1 kHz, rather than samples that say which they are
  --ptp4l <socket>             where ptp4l says which clock it follows (/var/run/ptp4lro)
  --ptp-domain <n>             the PTP domain that ptp4l is in (0)";

/// Beginning with whose model it is: PADL's, so a device of your own needs another.
const MODEL: ModelGUID = ModelGUID {
    reserved: [0],
    mfr_code: [0x0a, 0xe9, 0x1b],
    model_code: [0xfe, 0, 0, 1],
};

const RATE: u32 = 48_000;
const FIRST_ONO: ONo = 4096;
const REGISTRY: ONo = 4098;
/// And the one after it.
const CLOCK: ONo = 4099;
const NOTIFIER: ONo = 4101;
/// The one thing that an endpoint has an error code for: its stream has stopped coming.
const INTERRUPTED: u16 = 1;

const INPUT: Endpoint = Endpoint::Input(0);
const OUTPUT: Endpoint = Endpoint::Output(0);

/// The engine, as `ferroca::aes67` has it do what controllers ask.
struct Audio(Rc<Engine>);

fn end_of(endpoint: Endpoint) -> End {
    match endpoint {
        Endpoint::Input(_) => End::Input,
        Endpoint::Output(_) => End::Output,
    }
}

/// OCA has only a status to say why with, so the rest goes to the console.
fn refuse(endpoint: Endpoint) -> impl Fn(engine::Error) -> Status {
    move |error| {
        eprintln!("{endpoint:?}: {error}");
        match error {
            engine::Error::BadSdp(_) => Status::BadFormat,
            engine::Error::Unsupported(_) => Status::ParameterError,
            engine::Error::NotReady => Status::InvalidRequest,
            engine::Error::Failed(_) => Status::ProcessingFailed,
        }
    }
}

// none of these waits for anything, but for a moment for the audio thread
impl Streams for Audio {
    async fn configure(&self, endpoint: Endpoint, sdp: &str) -> Result<Flow, Status> {
        let configured = self.0.configure(end_of(endpoint), sdp);
        configured.map_err(refuse(endpoint))?;
        self.0
            .flow(end_of(endpoint))
            .ok_or(Status::ProcessingFailed)
    }

    async fn clear(&self, endpoint: Endpoint) -> Result<(), Status> {
        self.0.clear(end_of(endpoint));
        Ok(())
    }

    async fn connect(&self, endpoint: Endpoint) -> Result<Option<String>, Status> {
        let connected = self.0.connect(end_of(endpoint));
        connected.map_err(refuse(endpoint))?;
        let sdp = (endpoint == OUTPUT).then(|| self.0.sdp()).flatten();
        if let Some(sdp) = &sdp {
            // controllers are given it too, but not all of them show it
            println!("{sdp}");
        }
        Ok(sdp)
    }

    async fn set_started(&self, endpoint: Endpoint, started: bool) -> Result<(), Status> {
        let set = self.0.set_started(end_of(endpoint), started);
        set.map_err(refuse(endpoint))
    }

    async fn disconnect(&self, endpoint: Endpoint) -> Result<(), Status> {
        self.0.disconnect(end_of(endpoint));
        Ok(())
    }
}

fn build(
    device: &Device,
    engine: &Rc<Engine>,
    config: &Config,
    port: u16,
) -> Result<(Endpoints, Registry, Clock), AddError> {
    let manager = device.device_manager();
    manager.device_name.set(config.name.clone());
    manager.model_guid.set(MODEL);
    // there may be several of this on one interface
    let address = format!("/sys/class/net/{}/address", config.interface);
    let address = fs::read_to_string(address).unwrap_or_default();
    let address = address.trim().replace(':', "");
    manager.serial_number.set(format!("{address}-{port}"));
    let mode = l24(RATE as f32, config.channels, 1e-3);
    let stream = |name: &str| Stream {
        name: name.into(),
        mode: mode.clone(),
    };
    let (address, prefix) = engine.address();
    let description = Description {
        name: config.name.clone(),
        interface: config.interface.clone(),
        settings: IP4NetworkSettings {
            address_and_prefix: format!("{address}/{prefix}"),
            ..Default::default()
        },
        inputs: vec![stream("Input")],
        outputs: vec![stream("Output")],
        transmission_capabilities: TransmissionCapabilities::UNICAST
            | TransmissionCapabilities::MULTICAST
            | TransmissionCapabilities::INSECURE,
        presentation_time_offset: config.link_offset as f32 / RATE as f32,
    };
    let endpoints = Endpoints::add(device, &device.root(), FIRST_ONO, description)?;
    endpoints.control(Audio(engine.clone()));
    endpoints.set_flow(OUTPUT, engine.flow(End::Output));
    let registry = Registry::add(device, &device.root(), REGISTRY)?;
    endpoints.set_registry(&registry);
    let clock = Clock::add(device, &device.root(), CLOCK, RATE as f32)?;
    endpoints.set_clock(&clock);
    // for controllers to attach to whichever counters they like
    device.add_at(
        &device.root(),
        NOTIFIER,
        CounterNotifier::new("Counter Notifier"),
    )?;
    Ok((endpoints, registry, clock))
}

fn every(milliseconds: u64) -> Interval {
    let mut ticks = interval(Duration::from_millis(milliseconds));
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    ticks
}

/// Passes on what `ptp4l` says of the clock, for as long as it is there.
async fn follow(
    ptp: &mut ptp::Client,
    path: PathBuf,
    engine: &Engine,
    clock: &Clock,
    endpoints: &Endpoints,
) {
    let mut ticks = every(1000);
    let mut last = None;
    loop {
        ticks.tick().await;
        let now = ptp.ask(&path).await;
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

/// Passes on what the engine has counted, whether the input's stream still comes, and which
/// streams there are.
async fn watch(engine: &Engine, endpoints: &Endpoints, mut sources: Sources) {
    let mut ticks = every(100);
    let mut unrecorded = 0;
    loop {
        ticks.tick().await;
        for heard in engine.poll() {
            sources.hear(heard);
        }
        let input = engine.status(End::Input);
        endpoints.set_counters(
            INPUT,
            &[
                (input_counter::MEDIA_LOCKED, input.starts),
                (input_counter::MEDIA_UNLOCKED, input.stops),
                (input_counter::STREAM_INTERRUPTED, input.interruptions),
                (input_counter::SEQ_NUM_MISMATCH, input.gaps),
                (input_counter::UNSUPPORTED_FORMAT, input.unsupported),
                (input_counter::LATE_TIMESTAMP, input.late),
                (input_counter::EARLY_TIMESTAMP, input.early),
                (input_counter::FRAMES_RX, input.packets),
            ],
        );
        endpoints.set_error(INPUT, if input.is_interrupted { INTERRUPTED } else { 0 });
        let output = engine.status(End::Output);
        endpoints.set_counters(
            OUTPUT,
            &[
                (output_counter::STREAM_START, output.starts),
                (output_counter::STREAM_STOP, output.stops),
                (output_counter::FRAMES_TX, output.packets),
            ],
        );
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
}

fn options(mut args: impl Iterator<Item = String>) -> Result<Options, Box<dyn Error>> {
    let mut config = Config {
        interface: String::new(),
        name: "ferroca".into(),
        destination: "239.69.70.1".into(),
        port: 5004,
        recording: None,
        link_offset: 5 * RATE / 1000,
        channels: 2,
        is_tone: false,
    };
    let mut control_port = 65000;
    let mut ptp4l = PathBuf::from(ptp::SOCKET);
    let mut ptp_domain = 0;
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
            "--link-offset" => {
                let ms: u32 = value()?.parse()?;
                if !(3..=1000).contains(&ms) {
                    return Err("the link offset can be 3 to 1000 ms".into());
                }
                config.link_offset = ms * RATE / 1000;
            }
            "--record" => config.recording = Some(value()?),
            "--tone" => config.is_tone = true,
            "--ptp4l" => ptp4l = value()?.into(),
            "--ptp-domain" => ptp_domain = value()?.parse()?,
            _ if arg.starts_with('-') || !config.interface.is_empty() => {
                return Err(format!("what is {arg}?").into());
            }
            _ => config.interface = arg,
        }
    }
    if config.interface.is_empty() {
        return Err("which interface?".into());
    }
    Ok(Options {
        config,
        control_port,
        ptp4l,
        ptp_domain,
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
    if !engine::knows_tai() {
        eprintln!("the system's time is not PTP's: it does not know how far TAI is from UTC");
    }
    let device = Device::new();
    let (endpoints, registry, clock) = build(&device, &engine, &config, port)?;
    let advertisement =
        Advertisement::new(&device, listener.local_addr()?, Some(&config.interface));
    if config.recording.is_some() {
        println!("recording from sample {}", engine.recorded_from());
    }
    println!("listening on port {port}");
    // so that the end of the recording is written
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        served = serve_tcp(&device, &listener) => served?,
        () = advertise(&device, advertisement) => {}
        () = watch(&engine, &endpoints, Sources::new(registry)) => {}
        () = follow(&mut ptp, options.ptp4l, &engine, &clock, &endpoints) => {}
        _ = interrupt.recv() => {}
        _ = terminate.recv() => {}
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let options = options(env::args().skip(1)).unwrap_or_else(|error| {
        eprintln!("{error}\n\n{USAGE}");
        process::exit(2);
    });
    if let Err(error) = run(options).await {
        eprintln!("{error}");
        process::exit(1);
    }
}
