//! A gain, a mute and a meter for each channel of the input and of the output.

use crate::engine::{End, Engine};
use ferroca::classes::{AudioLevelSensor, Block, Gain, Mute};
use ferroca::types::{LevelMeterLaw, MuteState, ONo, SensorReadingState};
use ferroca::{AddError, Device, Status};
use std::rc::Rc;

/// Of the input's block, and the output's. Each channel's follows, with what is in it after that.
const INPUT: ONo = 12288;
const OUTPUT: ONo = 12544;
const EACH_CHANNEL: ONo = 8;
/// Where the meters end.
const SILENCE: f32 = -120.0;

pub struct Levels {
    engine: Rc<Engine>,
    inputs: Vec<Rc<AudioLevelSensor>>,
    outputs: Vec<Rc<AudioLevelSensor>>,
}

/// Adds a block with one in it for each channel, and returns their meters.
fn add_channels(
    device: &Device,
    engine: &Rc<Engine>,
    end: End,
    first: ONo,
    role: &str,
) -> Result<Vec<Rc<AudioLevelSensor>>, AddError> {
    let channels = device.add_numbered(&device.root(), first, Block::new(role))?;
    let add = |index: u16| {
        let number = index + 1;
        let first = first + EACH_CHANNEL * ONo::from(number);
        let block = Block::new(format!("Channel {number}"));
        let block = device.add_numbered(&channels, first, block)?;

        let gain = Gain::new("Gain");
        gain.gain.set_range(-80.0, 12.0);
        let this = engine.clone();
        gain.gain.on_set(move |db| {
            this.set_gain(end, index, db);
            async move { Ok(db) }
        });
        device.add_numbered(&block, first + 1, gain)?;

        let mute = Mute::new("Mute");
        mute.state.set(MuteState::Unmuted);
        let this = engine.clone();
        mute.state.on_set(move |state| {
            this.set_mute(end, index, state == MuteState::Muted);
            async move { Ok(state) }
        });
        device.add_numbered(&block, first + 2, mute)?;

        let level = AudioLevelSensor::new("Level");
        level.law.set(LevelMeterLaw::Peak);
        level.law.on_set(async |_| Err(Status::NotImplemented));
        level.reading.set_range(SILENCE, 0.0);
        level.reading.set(SILENCE);
        level.reading_state.set(SensorReadingState::Valid);
        device.add_numbered(&block, first + 3, level)
    };
    (0..engine.levels()).map(add).collect()
}

impl Levels {
    pub fn add(device: &Device, engine: &Rc<Engine>) -> Result<Self, AddError> {
        Ok(Self {
            engine: engine.clone(),
            inputs: add_channels(device, engine, End::Input, INPUT, "Input Channels")?,
            outputs: add_channels(device, engine, End::Output, OUTPUT, "Output Channels")?,
        })
    }

    /// Has the meters read the highest that there has been since they last did.
    pub fn update(&self) {
        for (end, meters) in [(End::Input, &self.inputs), (End::Output, &self.outputs)] {
            for (meter, peak) in meters.iter().zip(self.engine.take_peaks(end, SILENCE)) {
                meter.reading.set(peak);
            }
        }
    }
}
