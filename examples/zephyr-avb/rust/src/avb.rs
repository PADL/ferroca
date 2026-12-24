//! The AVB stack, as `src/avb.h` has it.

use core::fmt;
use core::pin::pin;
use core::time::Duration;
use ferroca::Clock;
use ferroca::milan::{Binding, Progress, StreamID, Transport};
use futures_util::future::{Either, select};
use zephyr_port::{Error, Reactor, Socket};

#[repr(C)]
#[derive(Clone, Copy)]
struct Stream {
    id: u64,
    mac: [u8; 6],
    vlan: u16,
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

unsafe extern "C" {
    fn packet_open(mac: *mut u8) -> i32;
    fn packet_is_link_up() -> bool;
    fn packet_receive(frame: *mut u8, size: usize, received: *mut i64) -> i32;
    fn avb_start(mac: *const u8, now: i64) -> u64;
    fn avb_set_link(is_up: bool, now: i64);
    fn avb_receive(frame: *const u8, len: usize, received: i64, now: i64);
    fn avb_tick(now: i64);
    fn avb_bind(talker: u64, talker_output: u16, now: i64) -> u8;
    fn avb_unbind(now: i64) -> u8;
    fn avb_set_started(started: bool);
    fn avb_get_input() -> Input;
    fn avb_get_output() -> Stream;
    fn avb_is_output_wanted() -> bool;
    fn avb_get_time() -> Time;
}

impl From<Stream> for Transport {
    fn from(stream: Stream) -> Self {
        Self {
            stream_id: stream.id,
            mac_address: stream.mac,
            vlan_id: stream.vlan,
            ..Default::default()
        }
    }
}

/// Says why, by its number, a command of Milan's was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refused(pub u8);

fn check(status: u8) -> Result<(), Refused> {
    match status {
        0 => Ok(()),
        status => Err(Refused(status)),
    }
}

/// The stack, there being one. C++ has it, and it is only ever called from this thread.
pub struct Avb {
    reactor: &'static Reactor,
    packets: Socket<'static>,
    pub mac: [u8; 6],
    pub entity: u64,
}

// SAFETY, of each call here: `new` has started the stack, pointers are to what is said and
// are not kept, and `Avb` cannot leave the one thread there is
impl Avb {
    pub fn new(reactor: &'static Reactor) -> Result<Self, Error> {
        let mut mac = [0; 6];
        let packets = Socket::from_fd(reactor, unsafe { packet_open(mac.as_mut_ptr()) })?;
        let entity = unsafe { avb_start(mac.as_ptr(), now(reactor)) };
        Ok(Self {
            reactor,
            packets,
            mac,
            entity,
        })
    }

    /// Runs the stack, calling `changed` whenever anything may have.
    pub async fn run(&self, mut changed: impl FnMut()) -> Result<(), Error> {
        let mut frame = [0; 1514];
        let mut was_up = false;
        loop {
            let (mut len, mut received) = (0, 0);
            {
                let tick = pin!(self.reactor.sleep(Duration::from_millis(10)));
                let packet = pin!(self.packets.read_with(|| unsafe {
                    packet_receive(frame.as_mut_ptr(), frame.len(), &mut received)
                }));
                if let Either::Left((result, _)) = select(packet, tick).await {
                    len = result?;
                }
            }
            let now = now(self.reactor);
            let is_up = unsafe { packet_is_link_up() };
            if is_up != was_up {
                was_up = is_up;
                unsafe { avb_set_link(is_up, now) };
            }
            if len > 0 {
                unsafe { avb_receive(frame.as_ptr(), len, received, now) };
            }
            unsafe { avb_tick(now) };
            changed();
        }
    }

    pub fn bind(&self, talker: StreamID) -> Result<(), Refused> {
        check(unsafe { avb_bind(talker.entity, talker.index, now(self.reactor)) })
    }

    pub fn unbind(&self) -> Result<(), Refused> {
        check(unsafe { avb_unbind(now(self.reactor)) })
    }

    pub fn set_started(&self, started: bool) {
        unsafe { avb_set_started(started) }
    }

    pub fn input(&self) -> Option<Binding> {
        let input = unsafe { avb_get_input() };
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
            // nothing here listens to the stream itself
            is_locked: false,
            progress,
        })
    }

    pub fn output(&self) -> Transport {
        unsafe { avb_get_output() }.into()
    }

    pub fn is_output_wanted(&self) -> bool {
        unsafe { avb_is_output_wanted() }
    }

    pub fn time(&self) -> Time {
        unsafe { avb_get_time() }
    }
}

fn now(reactor: &Reactor) -> i64 {
    reactor.now().as_millis() as i64
}
