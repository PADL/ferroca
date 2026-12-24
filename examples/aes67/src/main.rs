//! An AES67 device with one stream input and one output, connected with OCA.

mod engine;

use engine::{Config, End, Engine};
use ferroca::aes67::*;
use ferroca::net::tokio::serve_tcp;
use ferroca::types::{IP4NetworkSettings, ONo};
use ferroca::{AddError, Device, Status};
use std::error::Error;
use std::rc::Rc;
use std::time::Duration;
use std::{env, process};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::time::{MissedTickBehavior, interval};

const USAGE: &str = "\
usage: ferroca-aes67 [options] <interface>

  --name <name>                what it is called (ferroca)
  --port <port>                where controllers connect, over TCP (65000)
  --send-to <address[:port]>   where the output goes, until a controller says (239.69.70.1:5004)
  --channels <n>               in each stream (2)
  --link-offset <ms>           how long after a sample's time it is played (5)
  --record <file>              write what the input plays, as raw 32-bit samples
  --tone                       send 1 kHz, rather than samples that say which they are";

const RATE: u32 = 48_000;
const FIRST_ONO: ONo = 4096;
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

fn flow_of(engine: &Engine, endpoint: Endpoint) -> Option<Flow> {
    engine.flow(end_of(endpoint)).map(|flow| Flow {
        mode: l24(
            flow.sample_rate as f32,
            flow.channels,
            flow.frames_per_packet as f32 / flow.sample_rate as f32,
        ),
        source: flow.source.into(),
        source_port: 0,
        destination: flow.destination.into(),
        destination_port: flow.destination_port,
        time_to_live: flow.time_to_live,
        payload_type: flow.payload_type,
        timestamp_offset: flow.timestamp_offset,
    })
}

// none of these waits for anything, but for a moment for the audio thread
impl Streams for Audio {
    async fn configure(&self, endpoint: Endpoint, sdp: &str) -> Result<Flow, Status> {
        let configured = self.0.configure(end_of(endpoint), sdp);
        configured.map_err(refuse(endpoint))?;
        flow_of(&self.0, endpoint).ok_or(Status::ProcessingFailed)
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

fn build(device: &Device, engine: &Rc<Engine>, config: &Config) -> Result<Endpoints, AddError> {
    device.device_manager().device_name.set(config.name.clone());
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
    endpoints.set_flow(OUTPUT, flow_of(engine, OUTPUT));
    Ok(endpoints)
}

/// Passes on what the engine has counted, and whether the input's stream still comes.
async fn watch(engine: &Engine, endpoints: &Endpoints) {
    let mut ticks = interval(Duration::from_millis(100));
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut unrecorded = 0;
    loop {
        ticks.tick().await;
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

fn options(mut args: impl Iterator<Item = String>) -> Result<(Config, u16), Box<dyn Error>> {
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
            _ if arg.starts_with('-') || !config.interface.is_empty() => {
                return Err(format!("what is {arg}?").into());
            }
            _ => config.interface = arg,
        }
    }
    if config.interface.is_empty() {
        return Err("which interface?".into());
    }
    Ok((config, control_port))
}

async fn run(config: Config, port: u16) -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind(("0.0.0.0", port)).await?;
    let engine = Rc::new(Engine::open(&config)?);
    if !engine.is_realtime() {
        eprintln!("without realtime priority: audio may break up when the machine is busy");
    }
    let device = Device::new();
    let endpoints = build(&device, &engine, &config)?;
    if config.recording.is_some() {
        println!("recording from sample {}", engine.recorded_from());
    }
    println!("listening on port {port}");
    // so that the end of the recording is written
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        served = serve_tcp(&device, &listener) => served?,
        () = watch(&engine, &endpoints) => {}
        _ = interrupt.recv() => {}
        _ = terminate.recv() => {}
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let (config, port) = options(env::args().skip(1)).unwrap_or_else(|error| {
        eprintln!("{error}\n\n{USAGE}");
        process::exit(2);
    });
    if let Err(error) = run(config, port).await {
        eprintln!("{error}");
        process::exit(1);
    }
}
