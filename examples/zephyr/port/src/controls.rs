//! What controllers can do with the board itself, whatever the device does: its headphones, and
//! have it say which device it is, by an LED. A button does that too, and tells controllers.
//!
//! What the board does not have is left out, but for the identifying, as other protocols may have
//! that too. See `controls.c`.

use crate::{Error, Reactor, println};
use alloc::rc::Rc;
use core::cell::Cell;
use core::time::Duration;
use ferroca::classes::{
    AudioLevelSensor, Block, Float32Sensor, Gain, IdentificationActuator, IdentificationSensor,
    Mute, Uint32Sensor,
};
use ferroca::types::{EmptyEventData, LevelMeterLaw, MuteState, ONo, SensorReadingState};
use ferroca::{AddError, Clock, Device, Status};

/// The headphones' block and what is in it, then the board's.
const FIRST_ONO: ONo = 8192;
/// Where the meters end.
const SILENCE: f32 = -120.0;
/// How long it identifies itself for, whoever asked it to.
const IDENTIFYING: Duration = Duration::from_secs(5);

#[repr(C)]
#[derive(Default)]
struct Sound {
    peaks: [f32; 2],
    clock_ppm: f32,
    interruptions: u32,
}

unsafe extern "C" {
    /// The least, the most and the first, in half decibels.
    safe static controls_gains: [i32; 3];
    safe fn controls_open_led() -> i32;
    safe fn controls_set_led(is_lit: bool);
    safe fn controls_open_button() -> i32;
    safe fn controls_is_pressed() -> bool;
    safe fn controls_open_sound() -> i32;
    safe fn controls_set_gain(half_decibels: i32) -> i32;
    safe fn controls_set_mute(is_muted: bool) -> i32;
    safe fn controls_get_sound(sound: &mut Sound, least_db: f32);
}

struct Headphones {
    levels: [Rc<AudioLevelSensor>; 2],
    clock: Rc<Float32Sensor>,
    interruptions: Rc<Uint32Sensor>,
}

/// What the board has.
pub struct Board {
    has_codec: bool,
    has_led: bool,
    has_button: bool,
}

impl Board {
    /// This waits for nearly half a second if there is a codec, so do it before there is anything
    /// that should not wait.
    pub fn open() -> Self {
        Self {
            has_codec: has("codec", controls_open_sound()),
            has_led: has("LED", controls_open_led()),
            has_button: has("button", controls_open_button()),
        }
    }
}

pub struct Controls {
    headphones: Option<Headphones>,
    has_led: bool,
    identify: Rc<IdentificationActuator>,
    /// When to stop identifying, once that is known.
    until: Rc<Cell<Option<Duration>>>,
    button: Option<Rc<IdentificationSensor>>,
    was_pressed: Cell<bool>,
}

fn has(what: &str, opened: i32) -> bool {
    if opened < 0 {
        println!("the {what} cannot be used: errno {}", -opened);
    }
    opened > 0
}

fn done(result: i32) -> Result<(), Status> {
    if result < 0 {
        println!("the codec does not answer: errno {}", -result);
        return Err(Status::DeviceError);
    }
    Ok(())
}

/// Sets the codec, which has steps of half a decibel, and returns what it is then set to.
fn set_gain(db: f32) -> Result<f32, Status> {
    let half = if db < 0.0 { -0.5 } else { 0.5 };
    let steps = (db * 2.0 + half) as i32;
    done(controls_set_gain(steps))?;
    Ok(steps as f32 / 2.0)
}

impl Headphones {
    fn add(device: &Device, first: ONo) -> Result<Self, AddError> {
        let block = device.add_numbered(&device.root(), first, Block::new("Headphones"))?;

        let gain = Gain::new("Gain");
        let [least, most, first_gain] = controls_gains.map(|gain| gain as f32 / 2.0);
        gain.gain.set_range(least, most);
        gain.gain.set(first_gain);
        gain.gain.on_set(async |db| set_gain(db));
        device.add_numbered(&block, first + 1, gain)?;

        let mute = Mute::new("Mute");
        mute.state.set(MuteState::Unmuted);
        mute.state.on_set(async |state| {
            done(controls_set_mute(state == MuteState::Muted))?;
            Ok(state)
        });
        device.add_numbered(&block, first + 2, mute)?;

        let level = |ono, role| {
            let level = AudioLevelSensor::new(role);
            level.law.set(LevelMeterLaw::Peak);
            level.law.on_set(async |_| Err(Status::NotImplemented));
            level.reading.set_range(SILENCE, 0.0);
            level.reading.set(SILENCE);
            level.reading_state.set(SensorReadingState::Valid);
            device.add_numbered(&block, ono, level)
        };
        let levels = [
            level(first + 3, "Left Level")?,
            level(first + 4, "Right Level")?,
        ];

        // how much faster than by itself the codec has to be, to keep up with the media clock
        let clock = Float32Sensor::new("Clock Adjustment (ppm)");
        clock.reading.set_range(-300.0, 300.0);
        clock.reading_state.set(SensorReadingState::Valid);
        let clock = device.add_numbered(&block, first + 5, clock)?;

        let interruptions = Uint32Sensor::new("Interruptions");
        interruptions.reading.set_range(0, u32::MAX);
        interruptions.reading_state.set(SensorReadingState::Valid);
        let interruptions = device.add_numbered(&block, first + 6, interruptions)?;
        Ok(Self {
            levels,
            clock,
            interruptions,
        })
    }

    fn update(&self) {
        let mut sound = Sound::default();
        controls_get_sound(&mut sound, SILENCE);
        for (level, peak) in self.levels.iter().zip(sound.peaks) {
            level.reading.set(peak);
        }
        self.clock.reading.set(sound.clock_ppm);
        self.interruptions.reading.set(sound.interruptions);
    }
}

impl Controls {
    /// Adds what the board has, with numbers from 8192 on.
    pub fn add(device: &Device, board: &Board) -> Result<Self, AddError> {
        let headphones = board
            .has_codec
            .then(|| Headphones::add(device, FIRST_ONO))
            .transpose()?;

        let first = FIRST_ONO + 16;
        let block = device.add_numbered(&device.root(), first, Block::new("Board"))?;
        let identify = IdentificationActuator::new("Identify");
        let identify = device.add_numbered(&block, first + 1, identify)?;
        let button = || {
            let button = IdentificationSensor::new("Button");
            button.reading_state.set(SensorReadingState::Valid);
            device.add_numbered(&block, first + 2, button)
        };
        let controls = Self {
            headphones,
            has_led: board.has_led,
            identify,
            until: Rc::default(),
            button: board.has_button.then(button).transpose()?,
            was_pressed: Cell::new(false),
        };
        controls.on_identify(|| Ok(()));
        Ok(controls)
    }

    /// Has OCA's controllers only have it identify itself, or stop, if `may` says so.
    pub fn on_identify(&self, may: impl Fn() -> Result<(), Status> + 'static) {
        let until = self.until.clone();
        self.identify.active.on_set(move |active| {
            let allowed = may().map(|()| {
                until.set(None);
                active
            });
            core::future::ready(allowed)
        });
    }

    /// Whether it is identifying itself, for which its LED is lit.
    pub fn is_identifying(&self) -> bool {
        self.identify.active.get()
    }

    /// Has it identify itself, for another 5 s if it already does, or stop.
    pub fn identify(&self, active: bool) {
        self.until.set(None);
        self.identify.active.set(active);
    }

    /// Whether the button has been pressed since this was last asked.
    pub fn take_press(&self) -> bool {
        self.was_pressed.take()
    }

    /// Keeps the meters going, the LED lit while it is to be, and the button heard. Run this as
    /// long as the device is served.
    pub async fn run(&self, reactor: &Reactor) -> Result<(), Error> {
        let mut was_pressed = false;
        let mut is_even = false;
        loop {
            is_even = !is_even;
            reactor.sleep(Duration::from_millis(50)).await;
            if let Some(button) = &self.button {
                let is_pressed = controls_is_pressed();
                if is_pressed && !was_pressed {
                    self.identify(true);
                    self.was_pressed.set(true);
                    button.identify.emit(&EmptyEventData::default());
                }
                was_pressed = is_pressed;
            }
            if self.is_identifying() {
                let until = self.until.get().unwrap_or(reactor.now() + IDENTIFYING);
                self.until.set(Some(until));
                if reactor.now() >= until {
                    self.identify(false);
                }
            }
            if self.has_led {
                controls_set_led(self.is_identifying());
            }
            if let Some(headphones) = &self.headphones
                && is_even
            {
                headphones.update();
            }
        }
    }
}
