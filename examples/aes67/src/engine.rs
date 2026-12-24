//! The audio engine, as `cpp/engine.h` has it. This is the only unsafe code.

use std::ffi::{CStr, CString, c_char};
use std::fmt;
use std::mem::MaybeUninit;
use std::net::Ipv4Addr;
use std::ptr::{self, NonNull};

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
    link_offset: u32,
    port: u16,
    channels: u16,
    is_tone: bool,
}

/// How a stream goes over the network: see `cpp/engine.h`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flow {
    pub source: [u8; 4],
    pub destination: [u8; 4],
    pub sample_rate: u32,
    pub frames_per_packet: u32,
    pub timestamp_offset: u32,
    pub destination_port: u16,
    pub channels: u16,
    pub time_to_live: u8,
    pub payload_type: u8,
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
    fn engine_recorded_from(engine: *const RawEngine) -> u64;
    fn engine_get_address(engine: *const RawEngine, address: *mut u8, prefix: *mut u8);
    fn engine_configure(
        engine: *mut RawEngine,
        end: End,
        sdp: *const c_char,
        length: usize,
        text: *mut c_char,
    ) -> i32;
    fn engine_get_flow(engine: *const RawEngine, end: End, flow: *mut Flow) -> bool;
    fn engine_clear(engine: *mut RawEngine, end: End);
    fn engine_connect(engine: *mut RawEngine, end: End, text: *mut c_char) -> i32;
    fn engine_set_started(engine: *mut RawEngine, end: End, is_started: bool) -> i32;
    fn engine_disconnect(engine: *mut RawEngine, end: End);
    fn engine_get_status(engine: *mut RawEngine, end: End) -> Status;
    fn engine_get_sdp(engine: *const RawEngine, sdp: *mut c_char, size: usize) -> usize;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Not SDP, or no media in it.
    BadSdp(String),
    /// A stream this cannot carry.
    Unsupported(String),
    /// Not configured, or not connected.
    NotReady,
    Failed(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadSdp(why) => write!(f, "bad SDP: {why}"),
            Self::Unsupported(why) => write!(f, "unsupported: {why}"),
            Self::NotReady => write!(f, "not ready"),
            Self::Failed(why) => write!(f, "failed: {why}"),
        }
    }
}

impl std::error::Error for Error {}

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
    /// How long after a sample's own time it is played, in samples.
    pub link_offset: u32,
    pub channels: u16,
    /// Send a tone, rather than samples that say which they are.
    pub is_tone: bool,
}

/// It has a thread for the audio, but is itself used on one: a pointer is neither `Send` nor
/// `Sync`.
#[derive(Debug)]
pub struct Engine(NonNull<RawEngine>);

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
            link_offset: config.link_offset,
            port: config.port,
            channels: config.channels,
            is_tone: config.is_tone,
        };
        let mut engine = ptr::null_mut();
        check(|text| unsafe { engine_open(&raw, &mut engine, text) })?;
        NonNull::new(engine)
            .map(Self)
            .ok_or_else(|| Error::Failed("no engine".into()))
    }

    /// Whether the audio thread was given realtime priority.
    pub fn is_realtime(&self) -> bool {
        unsafe { engine_is_realtime(self.0.as_ptr()) }
    }

    /// Which sample the recording starts with, counting from the PTP epoch.
    pub fn recorded_from(&self) -> u64 {
        unsafe { engine_recorded_from(self.0.as_ptr()) }
    }

    /// The interface's address, and how many bits of it are the network's.
    pub fn address(&self) -> (Ipv4Addr, u8) {
        let (mut address, mut prefix) = ([0; 4], 0);
        unsafe { engine_get_address(self.0.as_ptr(), address.as_mut_ptr(), &mut prefix) }
        (address.into(), prefix)
    }

    /// Checks and remembers an SDP, whose first stream is the one meant, opening nothing. If it is refused, nothing changes;
    /// otherwise a connected stream is disconnected.
    pub fn configure(&self, end: End, sdp: &str) -> Result<(), Error> {
        check(|text| unsafe {
            engine_configure(self.0.as_ptr(), end, sdp.as_ptr().cast(), sdp.len(), text)
        })
    }

    /// What it was configured with: the output is, to begin with.
    pub fn flow(&self, end: End) -> Option<Flow> {
        let mut flow = MaybeUninit::uninit();
        // it is filled in if there is one
        unsafe {
            engine_get_flow(self.0.as_ptr(), end, flow.as_mut_ptr()).then(|| flow.assume_init())
        }
    }

    /// Disconnects, and forgets the SDP.
    pub fn clear(&self, end: End) {
        unsafe { engine_clear(self.0.as_ptr(), end) }
    }

    /// Opens the socket and joins the group.
    pub fn connect(&self, end: End) -> Result<(), Error> {
        check(|text| unsafe { engine_connect(self.0.as_ptr(), end, text) })
    }

    pub fn set_started(&self, end: End, is_started: bool) -> Result<(), Error> {
        check(|_| unsafe { engine_set_started(self.0.as_ptr(), end, is_started) })
    }

    pub fn disconnect(&self, end: End) {
        unsafe { engine_disconnect(self.0.as_ptr(), end) }
    }

    pub fn status(&self, end: End) -> Status {
        unsafe { engine_get_status(self.0.as_ptr(), end) }
    }

    /// The output's, while it is connected.
    pub fn sdp(&self) -> Option<String> {
        let get = |sdp: &mut [u8]| unsafe {
            engine_get_sdp(self.0.as_ptr(), sdp.as_mut_ptr().cast(), sdp.len())
        };
        let mut sdp = vec![0; get(&mut [])];
        get(&mut sdp);
        String::from_utf8(sdp).ok().filter(|sdp| !sdp.is_empty())
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        unsafe { engine_close(self.0.as_ptr()) }
    }
}
