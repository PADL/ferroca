//! The AVB stack and its streams, as `src/avb.h`, `src/packet.h` and `src/audio.h` have them.

use alloc::{ffi::CString, format, string::String};
use core::ffi::{CStr, c_char};
use core::fmt;
use core::pin::pin;
use core::time::Duration;
use ferroca::Clock;
use ferroca::milan::{Binding, CounterKind, Endpoint, Progress, StreamID, Transport};
use ferroca::milan::{input_counter, output_counter};
use futures_util::future::{Either, select};
use zephyr_port::{Error, Reactor, Socket};

#[repr(C)]
#[derive(Clone, Copy)]
struct Stream {
    id: u64,
    mac: [u8; 6],
    vlan: u16,
    offset: u32,
}

#[repr(C)]
struct Input {
    talker: u64,
    failure_bridge: u64,
    stream: Stream,
    latency: u32,
    talker_output: u16,
    progress: u8,
    acmp_status: u8,
    failure_code: u8,
    started: bool,
}

/// How gPTP is doing, in nanoseconds. All zero where there is no PTP clock.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Time {
    pub grandmaster: u64,
    pub offset: i64,
    pub link_delay: i64,
    pub is_capable: bool,
    pub is_synchronized: bool,
}

impl fmt::Display for Time {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (grandmaster, offset, delay) = (self.grandmaster, self.offset, self.link_delay);
        let state = match (self.is_capable, self.is_synchronized) {
            (_, true) => "synchronized",
            (true, false) => "not synchronized",
            (false, false) => "no gPTP neighbour",
        };
        write!(
            f,
            "{state}, grandmaster {grandmaster:016x}, offset {offset} ns, link delay {delay} ns"
        )
    }
}

/// What a stream has counted since the device started, and whether it is sent or arrives.
#[repr(C)]
struct State {
    is_running: bool,
    starts: u64,
    stops: u64,
    interruptions: u64,
    gaps: u64,
    resets: u64,
    uncertain: u64,
    unsupported: u64,
    late: u64,
    early: u64,
    frames: u64,
}

unsafe extern "C" {
    fn packet_open(mac: *mut u8) -> i32;
    fn packet_receive() -> i32;
    fn packet_tick();
    fn audio_start(recording: *const c_char);
    fn audio_get_input(input: u16) -> State;
    fn audio_get_output(output: u16) -> State;
    fn avb_start(mac: *const u8, name: *const c_char, now: i64) -> u64;
    fn avb_bind(input: u16, talker: u64, talker_output: u16, now: i64) -> u8;
    fn avb_unbind(input: u16, now: i64) -> u8;
    fn avb_set_started(input: u16, started: bool) -> u8;
    fn avb_set_rate(rate: u32, now: i64) -> u8;
    fn avb_set_stream_rate(is_output: bool, index: u16, rate: u32, now: i64) -> u8;
    fn avb_get_lock() -> u8;
    fn avb_take_identify(is_active: *mut bool) -> bool;
    fn avb_set_identifying(is_active: bool, now: i64);
    fn avb_report_press(now: i64);
    fn avb_get_rate() -> u32;
    fn avb_get_stream_rate(is_output: bool, index: u16) -> u32;
    fn avb_get_stream_channels(is_output: bool, index: u16) -> u16;
    fn avb_get_sources(sources: *mut u16);
    fn avb_get_clock_source() -> u16;
    fn avb_get_input(input: u16) -> Input;
    fn avb_get_output(output: u16) -> Stream;
    fn avb_is_output_wanted(output: u16) -> bool;
    fn avb_get_time() -> Time;
}

impl From<Stream> for Transport {
    fn from(stream: Stream) -> Self {
        Self {
            stream_id: stream.id,
            mac_address: stream.mac,
            vlan_id: stream.vlan,
            presentation_time_offset: stream.offset,
            ..Default::default()
        }
    }
}

/// Says why, by its number, a command of Milan's was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// To connect or disconnect a stream: an ACMP status.
    Connection(u8),
    /// To change how something is: an AECP status.
    Change(u8),
}

fn check(status: u8, refused: fn(u8) -> Refused) -> Result<(), Refused> {
    match status {
        0 => Ok(()),
        status => Err(refused(status)),
    }
}

/// The stack, there being one. C++ has it, and it is only ever called from this thread. It has
/// [`STREAMS`] inputs and as many outputs.
pub struct Avb {
    reactor: &'static Reactor,
    /// What can be read when there is a message for the stack.
    packets: Socket<'static>,
    pub mac: [u8; 6],
    pub name: String,
    pub entity: u64,
}

/// Each way: `enum stream_kind` has them.
pub const STREAMS: u16 = 2;
/// Which of them is of sound, and not of a clock's times.
pub const SOUND: u16 = 0;
/// How many samples there can be in a second, of the device's own clock and of streams of sound. The
/// first is what there is at first.
pub const RATES: [f32; 2] = [48_000.0, 96_000.0];
/// How many channels are played.
pub const CHANNELS: u16 = 2;
/// What one that is silent has for a channel of the stream.
const NO_CHANNEL: u16 = 0xffff;

/// How many samples each has in a second. A stream is only played, or sent, while it has as many as
/// the clock.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rates {
    pub clock: f32,
    pub input: f32,
    pub output: f32,
}

// SAFETY, of each call here: `new` has started the stack, pointers are to what is said and
// are not kept, there are the inputs and outputs that are asked about, as `check_index` sees to,
// and `Avb` cannot leave the one thread there is
impl Avb {
    pub fn new(reactor: &'static Reactor) -> Result<Self, Error> {
        let mut mac = [0; 6];
        let packets = Socket::from_fd(reactor, unsafe { packet_open(mac.as_mut_ptr()) })?;
        // `FERROCA_NAME`, if that was set when this was built
        let name = option_env!("FERROCA_NAME")
            .map_or_else(|| format!("ferroca-{:02x}", mac[5]), Into::into);
        let text = CString::new(name.as_str()).expect("a name has no zeros");
        let entity = unsafe { avb_start(mac.as_ptr(), text.as_ptr(), now(reactor)) };
        Ok(Self {
            reactor,
            packets,
            mac,
            name,
            entity,
        })
    }

    /// Has the streams run, and what is played recorded in a file, if this has files.
    pub fn start_audio(&self, recording: &CStr) {
        unsafe { audio_start(recording.as_ptr()) }
    }

    /// Runs the stack, calling `changed` whenever anything may have.
    pub async fn run(&self, mut changed: impl FnMut()) -> Result<(), Error> {
        loop {
            {
                let tick = pin!(self.reactor.sleep(Duration::from_millis(10)));
                let message = pin!(self.packets.retry_read(|| unsafe { packet_receive() }));
                if let Either::Left((result, _)) = select(message, tick).await {
                    result?;
                }
            }
            unsafe { packet_tick() };
            changed();
        }
    }

    pub fn bind(&self, input: u16, talker: StreamID) -> Result<(), Refused> {
        let (entity, output) = (talker.entity, talker.index);
        let status = unsafe { avb_bind(check_index(input), entity, output, now(self.reactor)) };
        check(status, Refused::Connection)
    }

    pub fn unbind(&self, input: u16) -> Result<(), Refused> {
        let status = unsafe { avb_unbind(check_index(input), now(self.reactor)) };
        check(status, Refused::Connection)
    }

    pub fn set_started(&self, input: u16, started: bool) -> Result<(), Refused> {
        let status = unsafe { avb_set_started(check_index(input), started) };
        check(status, Refused::Change)
    }

    /// Whether OCA's controllers may change anything, or an AVDECC controller has it to itself.
    pub fn check_lock(&self) -> Result<(), Refused> {
        check(unsafe { avb_get_lock() }, Refused::Change)
    }

    /// Whether the device is to identify itself, or stop, if an AVDECC controller has asked for either
    /// since the last time.
    pub fn take_identify(&self) -> Option<bool> {
        let mut is_active = false;
        unsafe { avb_take_identify(&mut is_active) }.then_some(is_active)
    }

    /// Tells AVDECC controllers whether it does, if they do not know.
    pub fn set_identifying(&self, is_active: bool) {
        unsafe { avb_set_identifying(is_active, now(self.reactor)) }
    }

    /// Tells AVDECC controllers that somebody at the device wants it found.
    pub fn report_press(&self) {
        unsafe { avb_report_press(now(self.reactor)) }
    }

    /// Has the device's own clock have another of the [`RATES`].
    pub fn set_rate(&self, rate: f32) -> Result<(), Refused> {
        let status = unsafe { avb_set_rate(rate as u32, now(self.reactor)) };
        check(status, Refused::Change)
    }

    /// Has a stream of sound that is not connected have another of them.
    pub fn set_stream_rate(&self, stream: Endpoint, rate: f32) -> Result<(), Refused> {
        let (is_output, index) = place(stream);
        let now = now(self.reactor);
        let status = unsafe { avb_set_stream_rate(is_output, index, rate as u32, now) };
        check(status, Refused::Change)
    }

    pub fn rates(&self) -> Rates {
        let of_sound = |stream| {
            let (is_output, index) = place(stream);
            unsafe { avb_get_stream_rate(is_output, index) as f32 }
        };
        Rates {
            clock: unsafe { avb_get_rate() } as f32,
            input: of_sound(Endpoint::Input(SOUND)),
            output: of_sound(Endpoint::Output(SOUND)),
        }
    }

    /// How many channels the input of sound has, which an AVDECC controller chooses.
    pub fn input_channels(&self) -> u16 {
        unsafe { avb_get_stream_channels(false, SOUND) }
    }

    /// Which of the stream's channels, from zero, each that is played is, unless that is silent. An
    /// AVDECC controller chooses.
    pub fn sources(&self) -> impl Iterator<Item = Option<u16>> {
        let mut sources = [NO_CHANNEL; CHANNELS as usize];
        unsafe { avb_get_sources(sources.as_mut_ptr()) };
        sources
            .into_iter()
            .map(|source| (source != NO_CHANNEL).then_some(source))
    }

    /// What the clock goes by, which an AVDECC controller chooses. A stream's is gPTP's while its input
    /// has none.
    pub fn clock_source(&self) -> &'static str {
        match unsafe { avb_get_clock_source() } {
            1 => "the clock input",
            2 => "the input",
            _ => "gPTP",
        }
    }

    pub fn input(&self, index: u16) -> Option<Binding> {
        let input = unsafe { avb_get_input(check_index(index)) };
        let stream = input.stream.into();
        let progress = match input.progress {
            0 => return None,
            1 => Progress::AwaitingTalker,
            2 => Progress::Probing {
                acmp_status: input.acmp_status,
            },
            3 => Progress::Unreserved {
                stream,
                bridge: input.failure_bridge,
                code: input.failure_code,
            },
            _ => Progress::Reserved {
                stream,
                latency: input.latency,
            },
        };
        Some(Binding {
            talker: StreamID {
                entity: input.talker,
                index: input.talker_output,
            },
            started: input.started,
            is_locked: unsafe { audio_get_input(index) }.is_running,
            progress,
        })
    }

    pub fn output(&self, output: u16) -> Transport {
        unsafe { avb_get_output(check_index(output)) }.into()
    }

    pub fn is_output_wanted(&self, output: u16) -> bool {
        unsafe { avb_is_output_wanted(check_index(output)) }
    }

    /// Whether it is being sent.
    pub fn is_output_running(&self, output: u16) -> bool {
        unsafe { audio_get_output(check_index(output)) }.is_running
    }

    pub fn input_counts(&self, input: u16) -> [(CounterKind, u64); 10] {
        let state = unsafe { audio_get_input(check_index(input)) };
        [
            (input_counter::MEDIA_LOCKED, state.starts),
            (input_counter::MEDIA_UNLOCKED, state.stops),
            (input_counter::STREAM_INTERRUPTED, state.interruptions),
            (input_counter::SEQ_NUM_MISMATCH, state.gaps),
            (input_counter::MEDIA_RESET, state.resets),
            (input_counter::TIMESTAMP_UNCERTAIN, state.uncertain),
            (input_counter::UNSUPPORTED_FORMAT, state.unsupported),
            (input_counter::LATE_TIMESTAMP, state.late),
            (input_counter::EARLY_TIMESTAMP, state.early),
            (input_counter::FRAMES_RX, state.frames),
        ]
    }

    pub fn output_counts(&self, output: u16) -> [(CounterKind, u64); 3] {
        let state = unsafe { audio_get_output(check_index(output)) };
        [
            (output_counter::STREAM_START, state.starts),
            (output_counter::STREAM_STOP, state.stops),
            (output_counter::FRAMES_TX, state.frames),
        ]
    }

    pub fn time(&self) -> Time {
        unsafe { avb_get_time() }
    }
}

/// Whether it is an output, and which.
fn place(stream: Endpoint) -> (bool, u16) {
    match stream {
        Endpoint::Input(index) => (false, check_index(index)),
        Endpoint::Output(index) => (true, check_index(index)),
    }
}

fn check_index(index: u16) -> u16 {
    assert!(index < STREAMS, "no such stream");
    index
}

fn now(reactor: &Reactor) -> i64 {
    reactor.now().as_millis() as i64
}
