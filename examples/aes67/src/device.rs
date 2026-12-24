//! The device that controllers see. This and `zephyr-aes67` share it, so it does without `std`.

use crate::engine::{self, Config, End, Engine};
use alloc::{format, rc::Rc, string::String, vec};
use ferroca::aes67::*;
use ferroca::classes::CounterNotifier;
use ferroca::types::{IP4NetworkSettings, ONo};
use ferroca::{AddError, Device, Status};

pub const RATE: u32 = 48_000;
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
}

/// Adds the endpoints and what goes with them, to a device that has been given its model and serial
/// number.
pub fn build(
    device: &Device,
    engine: &Rc<Engine>,
    config: &Config,
) -> Result<(Endpoints, Registry, Clock), AddError> {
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
    endpoints.set_flow(OUTPUT, engine.flow(End::Output));
    let registry = Registry::add(device, &device.root(), REGISTRY)?;
    endpoints.set_registry(&registry);
    let clock = Clock::add(device, &device.root(), CLOCK, RATE as f32)?;
    endpoints.set_clock(&clock);
    // for controllers to attach to whichever counters they like
    device.add_numbered(
        &device.root(),
        NOTIFIER,
        CounterNotifier::new("Counter Notifier"),
    )?;
    Ok((endpoints, registry, clock))
}

/// Passes on what the engine has counted, and whether the input's stream still comes. Returns the
/// input's.
pub fn count(engine: &Engine, endpoints: &Endpoints) -> engine::Status {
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
    input
}
