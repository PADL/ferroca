//! The audio engine, as `cpp/engine.h` has it. This and `zephyr-aes67` share it, so it does without
//! `std`. It is the only unsafe code.

use alloc::{ffi::CString, format, string::String, vec, vec::Vec};
use core::ffi::{CStr, c_char};
use core::fmt;
use core::mem::MaybeUninit;
use core::net::Ipv4Addr;
use core::ptr::{self, NonNull};
use core::time::Duration;
use ferroca::aes67::{Flow, l24};

const TEXT: usize = 256;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Input,
    Output,
}

#[repr(C)]
struct RawEngine {
    _private: [u8; 0],
}

#[repr(C)]
struct RawConfig {
    interface: *const c_char,
    name: *const c_char,
    destination: *const c_char,
    recording: *const c_char,
    rate: u32,
    link_offset_us: u32,
    most_link_offset_us: u32,
    launch_lead_us: u32,
    port: u16,
    channels: u16,
    is_tone: bool,
    has_levels: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RawFlow {
    encoding: *const c_char,
    source: [u8; 4],
    destination: [u8; 4],
    sample_rate: u32,
    frames_per_packet: u32,
    timestamp_offset: u32,
    destination_port: u16,
    channels: u16,
    time_to_live: u8,
    payload_type: u8,
}

#[repr(C)]
struct RawSource {
    session: *const c_char,
    name: *const c_char,
    sdp: *const c_char,
    heard_at: u64,
    flow: RawFlow,
    origin: [u8; 4],
    index: u16,
    count: u16,
}

/// What has happened to a stream: see `cpp/engine.h`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub packets: u64,
    pub starts: u64,
    pub stops: u64,
    pub interruptions: u64,
    pub gaps: u64,
    pub unsupported: u64,
    pub late: u64,
    pub early: u64,
    pub unrecorded: u64,
    pub is_interrupted: bool,
}

unsafe extern "C" {
    fn engine_open(config: *const RawConfig, engine: *mut *mut RawEngine, text: *mut c_char)
    -> i32;
    fn engine_close(engine: *mut RawEngine);
    fn engine_is_realtime(engine: *const RawEngine) -> bool;
    fn engine_recording_start(engine: *const RawEngine) -> u64;
    fn engine_knows_tai() -> bool;
    fn engine_read_clock(path: *const c_char, ahead_of_utc: *mut i64) -> bool;
    fn engine_set_rate(engine: *mut RawEngine, rate: u32, text: *mut c_char) -> i32;
    fn engine_least_link_offset_us(engine: *const RawEngine) -> u32;
    fn engine_set_link_offset(engine: *mut RawEngine, us: u32, text: *mut c_char) -> i32;
    fn engine_set_grandmaster(engine: *mut RawEngine, identity: *const u8, domain: u8);
    fn engine_set_time(engine: *mut RawEngine, ahead_of_utc: i64);
    fn engine_poll(engine: *mut RawEngine);
    fn engine_next_source(engine: *mut RawEngine, source: *mut RawSource) -> bool;
    fn engine_get_address(engine: *const RawEngine, address: *mut u8, prefix: *mut u8);
    fn engine_get_mac_address(engine: *const RawEngine, address: *mut u8);
    fn engine_configure(
        engine: *mut RawEngine,
        end: End,
        sdp: *const c_char,
        length: usize,
        text: *mut c_char,
    ) -> i32;
    fn engine_get_flow(engine: *const RawEngine, end: End, flow: *mut RawFlow) -> bool;
    fn engine_clear(engine: *mut RawEngine, end: End);
    fn engine_connect(engine: *mut RawEngine, end: End, text: *mut c_char) -> i32;
    fn engine_set_started(engine: *mut RawEngine, end: End, is_started: bool) -> i32;
    fn engine_disconnect(engine: *mut RawEngine, end: End);
    fn engine_set_sources(engine: *mut RawEngine, sources: *const u16);
    fn engine_get_status(engine: *mut RawEngine, end: End) -> Status;
    fn engine_set_gain(engine: *mut RawEngine, end: End, channel: u16, db: f32);
    fn engine_set_mute(engine: *mut RawEngine, end: End, channel: u16, is_muted: bool);
    fn engine_take_peaks(engine: *mut RawEngine, end: End, peaks: *mut f32, least_db: f32);
    fn engine_get_sdp(engine: *const RawEngine, sdp: *mut c_char, size: usize) -> usize;
}

/// What has been heard by SAP of another device's session, or this one's.
#[derive(Debug, Clone, PartialEq)]
pub enum Heard {
    /// One of its streams, new or changed.
    Stream(Stream),
    /// The session is no longer there.
    Gone { session: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stream {
    /// The same for as long as the session is there, whatever changes in it.
    pub session: String,
    /// Its name, which others may have too.
    pub name: String,
    /// Which of the session's streams this is, and how many it has now.
    pub index: u16,
    pub count: u16,
    pub flow: Flow,
    /// Of this stream alone.
    pub sdp: String,
    /// Who said so.
    pub origin: Ipv4Addr,
    /// By TAI, since 1970.
    pub heard_at: Duration,
}

/// Whether the system knows how far TAI is from UTC, without which its time is not PTP's.
pub fn knows_tai() -> bool {
    unsafe { engine_knows_tai() }
}

/// How far a PTP hardware clock is ahead of the system's UTC clock, in nanoseconds, or `None` if it
/// cannot be read.
pub fn read_clock(path: &CStr) -> Option<i64> {
    let mut ahead = 0;
    unsafe { engine_read_clock(path.as_ptr(), &mut ahead) }.then_some(ahead)
}

/// SAFETY: `s` is a string that ends with NUL.
unsafe fn text(s: *const c_char) -> String {
    let s = unsafe { CStr::from_ptr(s) };
    s.to_string_lossy().into_owned()
}

impl RawFlow {
    /// SAFETY: this is as the engine filled it in, whose encoding is a constant.
    unsafe fn read(&self) -> Flow {
        let mut mode = l24(
            self.sample_rate as f32,
            self.channels,
            self.frames_per_packet as f32 / self.sample_rate as f32,
        );
        mode.encoding_type = format!("audio/{}", unsafe { text(self.encoding) });
        Flow {
            mode,
            source: self.source.into(),
            source_port: 0,
            destination: self.destination.into(),
            destination_port: self.destination_port,
            time_to_live: self.time_to_live,
            payload_type: self.payload_type,
            timestamp_offset: self.timestamp_offset,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Not SDP, or no media in it.
    BadSdp(String),
    /// A stream this cannot carry.
    Unsupported(String),
    /// Not configured, or not connected.
    NotReady,
    /// Not while a stream is connected.
    Connected,
    Failed(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadSdp(why) => write!(f, "bad SDP: {why}"),
            Self::Unsupported(why) => write!(f, "unsupported: {why}"),
            Self::NotReady => write!(f, "not ready"),
            Self::Connected => write!(f, "a stream is connected"),
            Self::Failed(why) => write!(f, "failed: {why}"),
        }
    }
}

impl core::error::Error for Error {}

/// Calls something that returns an `engine_result` and says why in the text it is given.
fn check(call: impl FnOnce(*mut c_char) -> i32) -> Result<(), Error> {
    let mut text = [0_u8; TEXT];
    let result = call(text.as_mut_ptr().cast());
    let why = || {
        let text = CStr::from_bytes_until_nul(&text).unwrap_or_default();
        text.to_string_lossy().into_owned()
    };
    match result {
        0 => Ok(()),
        1 => Err(Error::BadSdp(why())),
        2 => Err(Error::Unsupported(why())),
        3 => Err(Error::NotReady),
        4 => Err(Error::Connected),
        _ => Err(Error::Failed(why())),
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    /// Has an IPv4 address.
    pub interface: String,
    /// What the output's SDP calls it.
    pub name: String,
    /// Where the output goes until it is given an SDP.
    pub destination: String,
    pub port: u16,
    /// Where what the input plays is written.
    pub recording: Option<String>,
    /// Samples in a second, to begin with: one of `device::RATES`.
    pub rate: u32,
    /// How long after a sample's own time it is played, in microseconds.
    pub link_offset_us: u32,
    /// How long that can be made: samples are kept for twice this.
    pub most_link_offset_us: u32,
    /// How long before a packet is to go it is made, in microseconds, for what sends it to keep
    /// until then. If this is zero, it is sent when it is to go.
    pub launch_lead_us: u32,
    /// Of the output, and of what the input plays.
    pub channels: u16,
    /// Send a tone, rather than samples that say which they are.
    pub is_tone: bool,
    /// Whether the streams' channels have gains and meters, which take a little time.
    pub has_levels: bool,
}

/// It has a thread for the audio, but is itself used on one: a pointer is neither `Send` nor
/// `Sync`.
#[derive(Debug)]
pub struct Engine {
    raw: NonNull<RawEngine>,
    channels: u16,
    /// How many of each stream's channels have a gain and a meter: all, or none.
    levels: u16,
}

// SAFETY, of each call here: the engine is open until it is dropped, and is only used by the
// thread that opened it. What else is pointed to outlives the call, which keeps none of it.
impl Engine {
    pub fn open(config: &Config) -> Result<Self, Error> {
        let string = |s: &str| {
            CString::new(s).map_err(|_| Error::Unsupported("there is a NUL in a name".into()))
        };
        let interface = string(&config.interface)?;
        let name = string(&config.name)?;
        let destination = string(&config.destination)?;
        let recording = config.recording.as_deref().map(string).transpose()?;
        let raw = RawConfig {
            interface: interface.as_ptr(),
            name: name.as_ptr(),
            destination: destination.as_ptr(),
            recording: recording.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            rate: config.rate,
            link_offset_us: config.link_offset_us,
            most_link_offset_us: config.most_link_offset_us,
            launch_lead_us: config.launch_lead_us,
            port: config.port,
            channels: config.channels,
            is_tone: config.is_tone,
            has_levels: config.has_levels,
        };
        let mut engine = ptr::null_mut();
        check(|text| unsafe { engine_open(&raw, &mut engine, text) })?;
        let raw = NonNull::new(engine).ok_or_else(|| Error::Failed("no engine".into()))?;
        let levels = if config.has_levels {
            config.channels
        } else {
            0
        };
        Ok(Self {
            raw,
            channels: config.channels,
            levels,
        })
    }

    /// Whether the audio thread was given realtime priority.
    pub fn is_realtime(&self) -> bool {
        unsafe { engine_is_realtime(self.raw.as_ptr()) }
    }

    /// Which sample the recording starts with, counting from the PTP epoch.
    pub fn recording_start(&self) -> u64 {
        unsafe { engine_recording_start(self.raw.as_ptr()) }
    }

    /// The interface's address, and how many bits of it are the network's.
    pub fn address(&self) -> (Ipv4Addr, u8) {
        let (mut address, mut prefix) = ([0; 4], 0);
        unsafe { engine_get_address(self.raw.as_ptr(), address.as_mut_ptr(), &mut prefix) }
        (address.into(), prefix)
    }

    /// The interface's MAC address, which is all zeros if it has none.
    pub fn mac_address(&self) -> [u8; 6] {
        let mut address = [0; 6];
        unsafe { engine_get_mac_address(self.raw.as_ptr(), address.as_mut_ptr()) }
        address
    }

    /// Has every stream be of this many samples in a second, unless one is connected. An output
    /// still goes to where it did, and an input forgets its SDP, which was of another rate.
    pub fn set_rate(&self, rate: u32) -> Result<(), Error> {
        check(|text| unsafe { engine_set_rate(self.raw.as_ptr(), rate, text) })
    }

    /// The least that the link offset can be, in microseconds, for packets of 1 ms.
    pub fn least_link_offset_us(&self) -> u32 {
        unsafe { engine_least_link_offset_us(self.raw.as_ptr()) }
    }

    /// Has samples be played this long after their own time, unless it is too long, or too short for
    /// the input's packets. If the input is playing, some of it is left out, or heard again.
    pub fn set_link_offset(&self, us: u32) -> Result<(), Error> {
        check(|text| unsafe { engine_set_link_offset(self.raw.as_ptr(), us, text) })
    }

    /// Has the output's SDP name the PTP clock that this follows, and its domain.
    pub fn set_grandmaster(&self, grandmaster: Option<([u8; 8], u8)>) {
        let identity = grandmaster.as_ref();
        let identity = identity.map_or(ptr::null(), |(identity, _)| identity.as_ptr());
        let domain = grandmaster.map_or(0, |(_, domain)| domain);
        unsafe { engine_set_grandmaster(self.raw.as_ptr(), identity, domain) }
    }

    /// Has PTP's time be the system's UTC clock's and this many nanoseconds, rather than its TAI
    /// clock's.
    pub fn set_time(&self, ahead_of_utc: i64) {
        unsafe { engine_set_time(self.raw.as_ptr(), ahead_of_utc) }
    }

    /// Announces the connected output by SAP when that is due, and returns what has been heard
    /// of others. To be called several times a second.
    pub fn poll(&self) -> Vec<Heard> {
        unsafe { engine_poll(self.raw.as_ptr()) }
        let mut heard = Vec::new();
        loop {
            let mut source = MaybeUninit::<RawSource>::uninit();
            // it is filled in if there is one, with strings that are there until the next
            heard.push(unsafe {
                if !engine_next_source(self.raw.as_ptr(), source.as_mut_ptr()) {
                    return heard;
                }
                let source = source.assume_init();
                let session = text(source.session);
                if source.count == 0 {
                    Heard::Gone { session }
                } else {
                    Heard::Stream(Stream {
                        session,
                        name: text(source.name),
                        index: source.index,
                        count: source.count,
                        flow: source.flow.read(),
                        sdp: text(source.sdp),
                        origin: source.origin.into(),
                        heard_at: Duration::from_nanos(source.heard_at),
                    })
                }
            });
        }
    }

    /// Checks and remembers an SDP, whose first stream is the one meant, opening nothing. If
    /// it is refused, nothing changes; otherwise a connected stream is disconnected.
    pub fn configure(&self, end: End, sdp: &str) -> Result<(), Error> {
        check(|text| unsafe {
            engine_configure(self.raw.as_ptr(), end, sdp.as_ptr().cast(), sdp.len(), text)
        })
    }

    /// What it was configured with: the output is, to begin with.
    pub fn flow(&self, end: End) -> Option<Flow> {
        let mut flow = MaybeUninit::<RawFlow>::uninit();
        // it is filled in if there is one
        unsafe {
            engine_get_flow(self.raw.as_ptr(), end, flow.as_mut_ptr())
                .then(|| flow.assume_init().read())
        }
    }

    /// Disconnects, and forgets the SDP.
    pub fn clear(&self, end: End) {
        unsafe { engine_clear(self.raw.as_ptr(), end) }
    }

    /// Opens the socket and joins the group.
    pub fn connect(&self, end: End) -> Result<(), Error> {
        check(|text| unsafe { engine_connect(self.raw.as_ptr(), end, text) })
    }

    pub fn set_started(&self, end: End, is_started: bool) -> Result<(), Error> {
        check(|_| unsafe { engine_set_started(self.raw.as_ptr(), end, is_started) })
    }

    pub fn disconnect(&self, end: End) {
        unsafe { engine_disconnect(self.raw.as_ptr(), end) }
    }

    /// Which of its stream's channels, from zero, the input has each channel that it plays be, or none. The
    /// stream may have 1 to 8 channels, or as many as are played.
    pub fn set_sources(&self, sources: &[Option<u16>]) {
        let mut all = vec![u16::MAX; self.channels.into()];
        for (one, source) in all.iter_mut().zip(sources) {
            *one = source.unwrap_or(u16::MAX);
        }
        unsafe { engine_set_sources(self.raw.as_ptr(), all.as_ptr()) }
    }

    pub fn status(&self, end: End) -> Status {
        unsafe { engine_get_status(self.raw.as_ptr(), end) }
    }

    /// How many of each stream's channels, counted from zero, have a gain and a meter.
    pub fn levels(&self) -> u16 {
        self.levels
    }

    /// This is 0 dB to begin with. With more than that, what is too loud is clipped.
    pub fn set_gain(&self, end: End, channel: u16, db: f32) {
        assert!(channel < self.levels);
        unsafe { engine_set_gain(self.raw.as_ptr(), end, channel, db) }
    }

    pub fn set_mute(&self, end: End, channel: u16, is_muted: bool) {
        assert!(channel < self.levels);
        unsafe { engine_set_mute(self.raw.as_ptr(), end, channel, is_muted) }
    }

    /// The highest that each channel has been on the network since this was last asked, in dBFS:
    /// before an input's gain, and after an output's. It is `least_db` if that is less, or if
    /// nothing came or went.
    pub fn take_peaks(&self, end: End, least_db: f32) -> Vec<f32> {
        let mut peaks = vec![least_db; self.levels.into()];
        if !peaks.is_empty() {
            unsafe { engine_take_peaks(self.raw.as_ptr(), end, peaks.as_mut_ptr(), least_db) }
        }
        peaks
    }

    /// The output's, while it is connected.
    pub fn sdp(&self) -> Option<String> {
        let get = |sdp: &mut [u8]| unsafe {
            engine_get_sdp(self.raw.as_ptr(), sdp.as_mut_ptr().cast(), sdp.len())
        };
        let mut sdp = vec![0; get(&mut [])];
        get(&mut sdp);
        String::from_utf8(sdp).ok().filter(|sdp| !sdp.is_empty())
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        unsafe { engine_close(self.raw.as_ptr()) }
    }
}
