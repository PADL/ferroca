//! A Milan device on Zephyr, whose streams are connected over OCA.

#![no_std]

extern crate alloc;

mod avb;

use alloc::{boxed::Box, ffi::CString, format, vec, vec::Vec};
use avb::{Avb, RATES, Rates, Refused, SOUND, STREAMS, Time};
use core::cell::Cell;
use core::future::ready;
use core::time::Duration;
use ferroca::classes::CounterNotifier;
use ferroca::milan::{self, Binding, Description, Endpoint, Entity, Listener};
use ferroca::milan::{Ptp, Stream, StreamID, aaf, crf};
use ferroca::types::PropertyChangeType;
use ferroca::types::{IODirection, Manufacturer, MediaStreamMode, ModelGUID, ONo, PortID, Product};
use ferroca::types::{TimeDeliveryMechanism, TimeSourceSyncStatus};
use ferroca::{Clock, Config, Device, Status};
use zephyr_port::{Board, Controls, Reactor, Socket, println};

const PORT: u16 = 65000;
/// Where the network interface is, and next the application and the session agent.
const FIRST_ONO: ONo = 4096;
const NOTIFIER: ONo = 4099;
/// The time source, and next the media clock.
const CLOCK: ONo = 4100;

/// Answers what controllers ask, by asking it of the AVB stack.
struct Streams {
    avb: &'static Avb,
    entity: Entity,
    clock: milan::Clock,
}

fn refused(refused: Refused) -> Status {
    println!("refused: {refused:?}");
    match refused {
        // CONTROLLER_NOT_AUTHORIZED, ENTITY_LOCKED: an AVDECC controller has it to itself
        Refused::Connection(16) | Refused::Change(3) => Status::Locked,
        // BAD_ARGUMENTS, as the input's rate is the clock's while it has channels that are played,
        // and STREAM_IS_RUNNING
        Refused::Change(7 | 12) => Status::InvalidRequest,
        _ => Status::DeviceError,
    }
}

/// Has the device identify itself if an AVDECC controller asks, and has them all see whether it does.
fn identify(avb: &Avb, controls: &Controls) {
    if let Some(is_active) = avb.take_identify() {
        controls.identify(is_active);
    }
    avb.set_identifying(controls.is_identifying());
    if controls.take_press() {
        avb.report_press();
    }
}

/// A stream of sound.
fn sound(rate: f32) -> MediaStreamMode {
    aaf(rate, 2)
}

impl Streams {
    /// Tells OCA's controllers what has changed, whoever changed it.
    fn report(&self) {
        let rates = self.avb.rates();
        self.clock.set_sampling_rate(rates.clock);
        let input = aaf(rates.input, self.avb.input_channels());
        self.entity.set_mode(Endpoint::Input(SOUND), input);
        self.map_channels();
        let output = sound(rates.output);
        self.entity.set_mode(Endpoint::Output(SOUND), output);
        for index in 0..STREAMS {
            self.entity.set_input(index, self.avb.input(index));
            let is_sent = self.avb.is_output_running(index);
            let stream = self.avb.output(index);
            self.entity.set_output(index, Some(stream), is_sent);
        }
    }

    /// Says which of the input's channels goes to each port, one being what is played as a channel.
    fn map_channels(&self) {
        let played = (1..).zip(self.avb.sources());
        let map: Vec<_> = played
            .filter_map(|(index, source)| {
                let direction = IODirection::Output; // out of the network
                Some((source? + 1, PortID { direction, index }))
            })
            .collect();
        // the input of sound is the first
        let endpoints = &self.entity.application.endpoints;
        if endpoints.borrow()[0].channel_map != map {
            endpoints.update(PropertyChangeType::ItemChanged, |all| {
                all[0].channel_map = map;
            });
        }
    }
}

/// How gPTP is doing, as the clock's object has it.
fn describe(time: Time) -> Option<Ptp> {
    (time.grandmaster != 0).then(|| Ptp {
        grandmaster: time.grandmaster.to_be_bytes(),
        domain: 0,
        sync_status: match time.is_synchronized {
            true => TimeSourceSyncStatus::Synchronized,
            false => TimeSourceSyncStatus::Synchronizing,
        },
    })
}

impl Listener for Streams {
    async fn bind(&self, input: u16, talker: StreamID) -> Result<(), Status> {
        self.avb.bind(input, talker).map_err(refused)?;
        self.report();
        Ok(())
    }

    async fn unbind(&self, input: u16) -> Result<(), Status> {
        self.avb.unbind(input).map_err(refused)?;
        self.report();
        Ok(())
    }

    async fn set_started(&self, input: u16, started: bool) -> Result<(), Status> {
        self.avb.set_started(input, started).map_err(refused)?;
        self.report();
        Ok(())
    }

    async fn set_mode(&self, endpoint: Endpoint, mode: MediaStreamMode) -> Result<(), Status> {
        // which is the only thing that any of them can change
        let changed = self.avb.set_stream_rate(endpoint, mode.sampling_rate);
        changed.map_err(refused)?;
        self.report();
        Ok(())
    }
}

/// What was last said on the console.
#[derive(Default)]
struct Said {
    inputs: [Cell<Option<Binding>>; STREAMS as usize],
    are_wanted: [Cell<bool>; STREAMS as usize],
    rates: Cell<Option<(Rates, &'static str)>>,
    time: Cell<Time>,
    /// When, for how far out the clock is.
    timed: Cell<Duration>,
}

impl Said {
    /// Says how the streams and the clock are, when that is new.
    fn say(&self, avb: &Avb, now: Duration) {
        for (index, last) in (0..).zip(&self.inputs) {
            let (input, number) = (avb.input(index), index + 1);
            if input == last.replace(input) {
                continue;
            }
            let Some(binding) = input else {
                println!("input {number}: unbound");
                continue;
            };
            let Binding {
                talker, progress, ..
            } = binding;
            let started = match (binding.started, binding.is_locked) {
                (_, true) => "receiving",
                (true, false) => "started",
                (false, false) => "stopped",
            };
            println!("input {number}: {talker}, {started}, {progress:x?}");
        }
        for (index, last) in (0..).zip(&self.are_wanted) {
            let is_wanted = avb.is_output_wanted(index);
            if is_wanted != last.replace(is_wanted) {
                let whether = if is_wanted { "a" } else { "no" };
                println!("output {}: {whether} listener is ready", index + 1);
            }
        }
        let rates = (avb.rates(), avb.clock_source());
        if self.rates.replace(Some(rates)) != Some(rates) {
            let (of, clock) = rates;
            println!(
                "samples a second: {} by {clock}, input {}, output {}",
                of.clock, of.input, of.output
            );
        }
        let time = avb.time();
        let is_news = |old: Time| {
            // the rest of it is never still
            (old.grandmaster, old.is_capable, old.is_synchronized)
                != (time.grandmaster, time.is_capable, time.is_synchronized)
        };
        let is_due = time.is_synchronized && now >= self.timed.get() + Duration::from_secs(10);
        if is_news(self.time.get()) || is_due {
            self.time.set(time);
            self.timed.set(now);
            println!("time: {time}");
        }
    }
}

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

fn run(reactor: &'static Reactor) -> Result<(), zephyr_port::Error> {
    let board = Board::open();
    let avb: &'static Avb = Box::leak(Box::new(Avb::new(reactor)?));
    let name = &avb.name;
    println!("{name}: entity {:016x}", avb.entity);

    let device = Device::with_config(Config::small());
    let manager = device.device_manager();
    manager.device_name.set(name.clone());
    // whose begins with PADL's code, so a device of your own needs another
    manager.model_guid.set(ModelGUID {
        reserved: [0],
        mfr_code: [0x0a, 0xe9, 0x1b],
        model_code: [0xfe, 0, 0, 3],
    });
    manager.serial_number.set(format!("{:016x}", avb.entity));
    manager.manufacturer.set(Manufacturer {
        name: "Example".into(),
        ..Default::default()
    });
    manager.product.set(Product {
        name: "Milan endpoint".into(),
        ..Default::default()
    });
    // in the order that `enum stream_kind` has them
    let streams = |of_sound: &str, of_clock: &str| {
        vec![
            Stream {
                name: of_sound.into(),
                mode: sound(RATES[0]),
            },
            Stream {
                name: of_clock.into(),
                // whichever sound has
                mode: crf(48000.0),
            },
        ]
    };
    let description = Description {
        entity: avb.entity,
        model_name: "Milan Streams".into(),
        entity_name: name.clone(),
        mac_address: avb.mac,
        certification_version: 0,
        inputs: streams("Input", "Clock Input"),
        outputs: streams("Output", "Clock Output"),
    };
    let entity = Entity::add(&device, &device.root(), FIRST_ONO, description)
        .expect("the numbers are all different");
    // for controllers to attach to whichever counters they like
    device
        .add_numbered(
            &device.root(),
            NOTIFIER,
            CounterNotifier::new("Counter Notifier"),
        )
        .expect("nor is this one's taken");
    let gptp = TimeDeliveryMechanism::IEEE8021AS;
    let clock =
        milan::Clock::add(&device, &device.root(), CLOCK, gptp, &RATES).expect("nor are these");
    entity.set_clock(&clock);
    entity.on_count(move |endpoint| match endpoint {
        Endpoint::Input(index) => avb.input_counts(index).into(),
        Endpoint::Output(index) => avb.output_counts(index).into(),
    });
    let controls = Controls::add(&device, &board).expect("and so are these");
    controls.on_identify(move || avb.check_lock().map_err(refused));
    let streams = || Streams {
        avb,
        entity: entity.clone(),
        clock: clock.clone(),
    };
    entity.listen(streams());
    let of_clock = streams();
    clock.on_set_rate(move |rate| {
        let changed = avb.set_rate(rate).map_err(refused);
        // the input's goes with it
        of_clock.report();
        ready(changed)
    });

    let recording = CString::new(format!("{name}.raw")).expect("a name has no zeros");
    avb.start_audio(&recording);

    // a binding may be changed by any controller of Milan's, and by the network
    let said = Said::default();
    let streams = streams();
    let time = Cell::new(None);
    let changed = || {
        streams.report();
        identify(avb, &controls);
        let now = describe(avb.time());
        if now != time.replace(now) {
            clock.set(now);
        }
        said.say(avb, reactor.now());
    };
    reactor.block_on(ferroca::net::try_both(
        ferroca::net::try_both(serve(&device, reactor), controls.run(reactor)),
        avb.run(changed),
    ))
}

#[unsafe(no_mangle)]
extern "C" fn ferroca_main() {
    let result = run(Box::leak(Box::default()));
    println!("stopped: {result:?}");
}
