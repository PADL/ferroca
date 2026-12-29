//! The device that controllers see. This and `zephyr-aes67` share it, so it does without `std`.

use crate::engine::{self, Config, End, Engine};
use alloc::{format, rc::Rc, string::String, vec, vec::Vec};
use core::{fmt::Debug, future::ready};
use ferroca::aes67::*;
use ferroca::classes::CounterNotifier;
use ferroca::types::{Frequency, IP4NetworkSettings, ONo, TimeDeliveryMechanism, TimeInterval};
use ferroca::{AddError, Device, Status};

/// How many samples there can be in a second.
pub const RATES: [u32; 2] = [48_000, 96_000];
/// Of samples, that a packet has room for in AES67.
const MOST_BYTES: u32 = 1440;
/// How many channels every input's stream may have, whatever is played of them.
const MOST_RECEIVED: u16 = 8;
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

fn which_end(endpoint: Endpoint) -> End {
    match endpoint {
        Endpoint::Input(_) => End::Input,
        Endpoint::Output(_) => End::Output,
    }
}

/// OCA has only a status to say why with, so the rest goes to the console.
fn refuse(what: impl Debug) -> impl Fn(engine::Error) -> Status {
    move |error| {
        eprintln!("{what:?}: {error}");
        match error {
            engine::Error::BadSdp(_) => Status::BadFormat,
            engine::Error::Unsupported(_) => Status::ParameterError,
            engine::Error::NotReady | engine::Error::Connected => Status::InvalidRequest,
            engine::Error::Failed(_) => Status::ProcessingFailed,
        }
    }
}

// none of these waits for anything, but for a moment for the audio thread
impl Streams for Audio {
    async fn configure(&self, endpoint: Endpoint, sdp: &str) -> Result<Flow, Status> {
        let configured = self.0.configure(which_end(endpoint), sdp);
        configured.map_err(refuse(endpoint))?;
        self.0
            .flow(which_end(endpoint))
            .ok_or(Status::ProcessingFailed)
    }

    async fn clear(&self, endpoint: Endpoint) -> Result<(), Status> {
        self.0.clear(which_end(endpoint));
        Ok(())
    }

    async fn connect(&self, endpoint: Endpoint) -> Result<Option<String>, Status> {
        let connected = self.0.connect(which_end(endpoint));
        connected.map_err(refuse(endpoint))?;
        let sdp = (endpoint == OUTPUT).then(|| self.0.sdp()).flatten();
        if let Some(sdp) = &sdp {
            // controllers are given it too, but not all of them show it
            println!("{sdp}");
        }
        Ok(sdp)
    }

    async fn set_started(&self, endpoint: Endpoint, started: bool) -> Result<(), Status> {
        let set = self.0.set_started(which_end(endpoint), started);
        set.map_err(refuse(endpoint))
    }

    async fn disconnect(&self, endpoint: Endpoint) -> Result<(), Status> {
        self.0.disconnect(which_end(endpoint));
        Ok(())
    }

    async fn set_presentation_time_offset(
        &self,
        _: u16,
        offset: TimeInterval,
    ) -> Result<(), Status> {
        let set = self.0.set_link_offset((offset * 1e6 + 0.5) as u32);
        set.map_err(refuse(INPUT))
    }

    async fn map_channels(&self, _: u16, sources: &[Option<u16>]) -> Result<(), Status> {
        self.0.set_sources(sources);
        Ok(())
    }
}

/// Those that 1 ms packets of 24-bit samples have room for: more than 5 channels have only 48 kHz.
fn possible_rates(channels: u16) -> impl Iterator<Item = u32> {
    let bytes = move |rate| rate / 1000 * u32::from(channels) * 3;
    RATES
        .into_iter()
        .filter(move |&rate| bytes(rate) <= MOST_BYTES)
}

/// Has the streams be of another rate, if none of them is connected.
fn set_rate(engine: &Engine, endpoints: &Endpoints, rate: Frequency) -> Result<(), Status> {
    engine
        .set_rate(rate as u32)
        .map_err(refuse("Media Clock"))?;
    // what the input was for is forgotten, having had the other rate
    endpoints.set_flow(INPUT, engine.flow(End::Input));
    endpoints.set_flow(OUTPUT, engine.flow(End::Output));
    endpoints.set_sampling_rate(rate);
    println!("{rate} samples a second");
    Ok(())
}

/// Adds the endpoints and what goes with them, to a device that has been given its model and serial
/// number.
pub fn build(
    device: &Device,
    engine: &Rc<Engine>,
    config: &Config,
) -> Result<(Endpoints, Registry, Clock), AddError> {
    device.device_manager().device_name.set(config.name.clone());
    let mode = l24(config.rate as f32, config.channels, 1e-3);
    let stream = |name: &str| Stream {
        name: name.into(),
        mode: mode.clone(),
    };
    let seconds = |us: u32| us as f32 / 1e6;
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
        input_channel_counts: (1..=MOST_RECEIVED.max(config.channels))
            .filter(|&count| count <= MOST_RECEIVED || count == config.channels)
            .collect(),
        transmission_capabilities: TransmissionCapabilities::UNICAST
            | TransmissionCapabilities::MULTICAST
            | TransmissionCapabilities::INSECURE,
        presentation_time_offset: seconds(config.link_offset_us),
        input_presentation_time_offsets: Some((
            seconds(engine.least_link_offset_us().min(config.link_offset_us)),
            seconds(config.most_link_offset_us.max(config.link_offset_us)),
        )),
    };
    let endpoints = Endpoints::add(device, &device.root(), FIRST_ONO, description)?;
    endpoints.control(Audio(engine.clone()));
    endpoints.set_flow(OUTPUT, engine.flow(End::Output));
    let this = engine.clone();
    endpoints.on_count(move |endpoint| counts(&this, endpoint));
    let registry = Registry::add(device, &device.root(), REGISTRY)?;
    endpoints.set_registry(&registry);
    let others = possible_rates(config.channels).filter(|&rate| rate != config.rate);
    let rates = Vec::from_iter(
        [config.rate]
            .into_iter()
            .chain(others)
            .map(|rate| rate as f32),
    );
    let ptp = TimeDeliveryMechanism::IEEE1588_2008;
    let clock = Clock::add(device, &device.root(), CLOCK, ptp, &rates)?;
    endpoints.set_clock(&clock);
    let (this, streams) = (engine.clone(), endpoints.clone());
    clock.on_set_rate(move |rate| ready(set_rate(&this, &streams, rate)));
    // for controllers to attach to whichever counters they like
    device.add_numbered(
        &device.root(),
        NOTIFIER,
        CounterNotifier::new("Counter Notifier"),
    )?;
    Ok((endpoints, registry, clock))
}

/// What the engine has counted.
fn counts(engine: &Engine, endpoint: Endpoint) -> Vec<(CounterKind, u64)> {
    if endpoint == INPUT {
        let input = engine.status(End::Input);
        vec![
            (input_counter::MEDIA_LOCKED, input.starts),
            (input_counter::MEDIA_UNLOCKED, input.stops),
            (input_counter::STREAM_INTERRUPTED, input.interruptions),
            (input_counter::SEQ_NUM_MISMATCH, input.gaps),
            (input_counter::UNSUPPORTED_FORMAT, input.unsupported),
            (input_counter::LATE_TIMESTAMP, input.late),
            (input_counter::EARLY_TIMESTAMP, input.early),
            (input_counter::FRAMES_RX, input.packets),
        ]
    } else {
        let output = engine.status(End::Output);
        vec![
            (output_counter::STREAM_START, output.starts),
            (output_counter::STREAM_STOP, output.stops),
            (output_counter::FRAMES_TX, output.packets),
        ]
    }
}

/// Passes on whether the input's stream still comes. Returns how the input is.
pub fn check_input(engine: &Engine, endpoints: &Endpoints) -> engine::Status {
    let input = engine.status(End::Input);
    endpoints.set_error(INPUT, if input.is_interrupted { INTERRUPTED } else { 0 });
    input
}
