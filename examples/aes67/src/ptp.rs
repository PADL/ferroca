//! Asks linuxptp's `ptp4l` which clock it follows. It answers PTP's management messages on a
//! socket that anyone may use, and that only reads.

use ferroca::aes67::Ptp;
use ferroca::types::TimeSourceSyncStatus;
use std::collections::VecDeque;
use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::UnixDatagram;
use tokio::time::timeout;

pub const SOCKET: &str = "/var/run/ptp4lro";

const HEADER: usize = 34;
/// Where a message's data starts: past whom it is for, and what it is of.
const DATA: usize = HEADER + 14 + 6;
const GET: u8 = 0;
const RESPONSE: u8 = 2;

const DEFAULT_DATA_SET: u16 = 0x2000;
const PARENT_DATA_SET: u16 = 0x2002;
const TIME_PROPERTIES_DATA_SET: u16 = 0x2003;
const PORT_DATA_SET: u16 = 0x2004;
// linuxptp's own
const TIME_STATUS: u16 = 0xc000;
const GRANDMASTER_SETTINGS: u16 = 0xc001;

/// How old, in nanoseconds, what it last measured may be.
const FRESH: i64 = 5_000_000_000;

const MASTER: u8 = 6;
const UNCALIBRATED: u8 = 8;
const SLAVE: u8 = 9;

pub struct Client {
    socket: UnixDatagram,
    domain: u8,
    sequence: u16,
}

impl Client {
    /// `ptp4l` only answers those who know its domain.
    pub fn open(domain: u8) -> io::Result<Self> {
        Ok(Self {
            // with no path, Linux finds it a name, to which the answers come
            socket: UnixDatagram::bind("")?,
            domain,
            sequence: 0,
        })
    }

    /// What `ptp4l` says, or `None` if it does not.
    pub async fn ask(&mut self, path: &Path) -> Option<Ptp> {
        let default = self.get(path, DEFAULT_DATA_SET, 1).await?;
        let port_count = u16::from_be_bytes(*default.first()?.get(2..)?.first_chunk()?);
        let parent = self.get(path, PARENT_DATA_SET, 1).await?;
        let ports = self.get(path, PORT_DATA_SET, port_count).await?;
        read(self.domain, default.first()?, parent.first()?, &ports)
    }

    /// How far PTP's time is ahead of the system's UTC clock, in nanoseconds, as `ptp4l` has
    /// measured by it, or `None` if it has not lately.
    pub async fn ask_time(&mut self, path: &Path) -> Option<i64> {
        let settings = self.get(path, GRANDMASTER_SETTINGS, 1).await?;
        let properties = self.get(path, TIME_PROPERTIES_DATA_SET, 1).await?;
        let status = self.get(path, TIME_STATUS, 1).await?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
        let now = now.as_nanos().try_into().ok()?;
        read_time(status.first()?, settings.first()?, properties.first()?, now)
    }

    /// The data of as many answers as there are to be.
    async fn get(&mut self, path: &Path, id: u16, count: u16) -> Option<Vec<Vec<u8>>> {
        self.sequence = self.sequence.wrapping_add(1);
        let request = request(self.domain, self.sequence, id);
        self.socket.send_to(&request, path).await.ok()?;
        let answers = async {
            let mut answers = Vec::new();
            let mut buffer = [0; 1500];
            while answers.len() < usize::from(count) {
                let length = self.socket.recv(&mut buffer).await.ok()?;
                answers.extend(answer(&buffer[..length], self.sequence, id).map(Vec::from));
            }
            Some(answers)
        };
        timeout(Duration::from_millis(300), answers).await.ok()?
    }
}

fn request(domain: u8, sequence: u16, id: u16) -> [u8; DATA] {
    let mut message = [0; DATA];
    message[0] = 0x0d; // management
    message[1] = 2; // PTP version
    message[2..4].copy_from_slice(&(DATA as u16).to_be_bytes());
    message[4] = domain;
    message[30..32].copy_from_slice(&sequence.to_be_bytes());
    message[32] = 4; // management again
    message[33] = 0x7f; // not sent at intervals
    message[34..44].fill(0xff); // for any clock, and any of its ports
    message[46] = GET;
    message[48..50].copy_from_slice(&1_u16.to_be_bytes()); // management, once more
    message[50..52].copy_from_slice(&2_u16.to_be_bytes()); // the length from here
    message[52..54].copy_from_slice(&id.to_be_bytes());
    message
}

/// Its data, if it is the answer to that request.
fn answer(message: &[u8], sequence: u16, id: u16) -> Option<&[u8]> {
    let is_answer = message.len() >= DATA
        && message[30..32] == sequence.to_be_bytes()
        && message[46] & 0xf == RESPONSE
        && message[48..50] == [0, 1]
        && message[52..54] == id.to_be_bytes();
    is_answer.then(|| &message[DATA..])
}

fn read(domain: u8, default: &[u8], parent: &[u8], ports: &[Vec<u8>]) -> Option<Ptp> {
    let own: [u8; 8] = *default.get(10..)?.first_chunk()?;
    let grandmaster: [u8; 8] = *parent.get(24..)?.first_chunk()?;
    let is_any = |state| ports.iter().any(|port| port.get(10) == Some(&state));
    let is_own = grandmaster == own;
    let sync_status = if is_any(SLAVE) || is_own && is_any(MASTER) {
        TimeSourceSyncStatus::Synchronized
    } else if is_any(UNCALIBRATED) {
        TimeSourceSyncStatus::Synchronizing
    } else {
        TimeSourceSyncStatus::Unsynchronized
    };
    Some(Ptp {
        grandmaster,
        domain,
        sync_status,
    })
}

fn read_time(status: &[u8], settings: &[u8], properties: &[u8], now: i64) -> Option<i64> {
    const PTP_TIMESCALE: u8 = 8;
    let system_ahead = i64::from_be_bytes(*status.first_chunk()?);
    let measured_at = i64::from_be_bytes(*status.get(8..)?.first_chunk()?);
    let has_grandmaster = status.get(38..42)? != [0; 4];
    // it is none at all until there is a measurement, and one by a network card's clock is not
    // of the system's
    let is_fresh = (0..FRESH).contains(&now.checked_sub(measured_at)?);
    if system_ahead == 0 || !has_grandmaster || !is_fresh {
        return None;
    }
    // from a grandmaster that says its time is TAI, ptp4l takes the difference from UTC off
    let tai_ahead = match properties.get(2)? & PTP_TIMESCALE {
        0 => 0,
        _ => i16::from_be_bytes(*settings.get(4..)?.first_chunk()?),
    };
    (i64::from(tai_ahead) * 1_000_000_000).checked_sub(system_ahead)
}

/// The middle one of the last few measurements, as any may be late by however long this machine
/// was busy.
#[derive(Default)]
pub struct Steady {
    grandmaster: [u8; 8],
    last: VecDeque<i64>,
}

impl Steady {
    pub fn add(&mut self, grandmaster: [u8; 8], ahead: i64) -> i64 {
        if self.grandmaster != grandmaster {
            self.last.clear();
        }
        self.grandmaster = grandmaster;
        self.last.truncate(4);
        self.last.push_front(ahead);
        let mut sorted = Vec::from_iter(self.last.iter().copied());
        sorted.sort_unstable();
        sorted[sorted.len() / 2]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: [u8; 8] = [0x0a, 0xf8, 0xfe, 0xff, 0xfe, 0x80, 0x2e, 0xf1];
    const OTHER: [u8; 8] = [0x22, 0x20, 0xd4, 0xff, 0xfe, 0xf1, 0xf3, 0xf6];

    #[test]
    fn whether_it_is_synchronized() {
        use TimeSourceSyncStatus::*;
        let default = [&[0; 10][..], &OWN, &[3, 0]].concat();
        let check = |grandmaster: [u8; 8], states: &[u8], expected| {
            let parent = [&[0; 24][..], &grandmaster].concat();
            let port = |state: &u8| [&[0; 10][..], &[*state], &[0; 15]].concat();
            let ports: Vec<_> = states.iter().map(port).collect();
            let ptp = read(3, &default, &parent, &ports).unwrap();
            assert_eq!(ptp.grandmaster, grandmaster);
            assert_eq!((ptp.domain, ptp.sync_status), (3, expected), "{states:?}");
        };
        check(OWN, &[MASTER], Synchronized);
        check(OTHER, &[SLAVE], Synchronized);
        check(OTHER, &[MASTER, SLAVE], Synchronized);
        check(OTHER, &[MASTER, UNCALIBRATED], Synchronizing);
        check(OTHER, &[MASTER], Unsynchronized);
        let (listening, faulty) = (4, 2);
        check(OWN, &[listening], Unsynchronized);
        check(OWN, &[faulty], Unsynchronized);
        assert_eq!(read(3, &default[..12], &[0; 32], &[]), None);
        assert_eq!(read(3, &default, &[0; 31], &[]), None);
    }

    #[test]
    fn what_time_it_is() {
        const NOW: i64 = 1_800_000_000_000_000_000;
        let status = |system_ahead: i64, measured_at: i64, has_grandmaster| {
            let times = [system_ahead.to_be_bytes(), measured_at.to_be_bytes()].concat();
            // past what gPTP says of changes
            [&times[..], &[0; 22], &[0, 0, 0, has_grandmaster], &OTHER].concat()
        };
        let settings = [0, 0, 0, 0, 0, 37, 0, 0];
        let (tai, own) = ([0, 37, 0x0c, 0x20], [0, 37, 0, 0xa0]);
        let good = status(-1500, NOW - 1000, 1);
        assert_eq!(status(0, 0, 1).len(), 50);
        assert_eq!(read_time(&good, &settings, &tai, NOW), Some(37_000_001_500));
        assert_eq!(read_time(&good, &settings, &own, NOW), Some(1500));
        let read = |status: &[u8]| read_time(status, &settings, &own, NOW);
        assert_eq!(read(&status(0, NOW, 1)), None, "not measured");
        assert_eq!(read(&status(-1500, NOW, 0)), None, "no grandmaster");
        assert_eq!(read(&status(-1500, NOW - FRESH, 1)), None, "long ago");
        let by_card = status(-1500, NOW + 37_000_000_000, 1);
        assert_eq!(read(&by_card), None, "another clock's");
        assert_eq!(read(&good[..41]), None);
        assert_eq!(read_time(&good, &settings[..5], &tai, NOW), None);
        assert_eq!(read_time(&good, &settings, &tai[..2], NOW), None);
    }

    #[test]
    fn one_late_measurement_changes_little() {
        let mut steady = Steady::default();
        assert_eq!(steady.add(OWN, 10), 10);
        for (ahead, expected) in [(12, 12), (-900, 10), (11, 11), (13, 11), (14, 12)] {
            assert_eq!(steady.add(OWN, ahead), expected);
        }
        assert_eq!(steady.add(OTHER, 5000), 5000);
    }

    #[test]
    fn only_the_answer_to_that_request() {
        let mut message = request(3, 7, PARENT_DATA_SET).to_vec();
        message.push(9);
        assert_eq!(
            answer(&message, 7, PARENT_DATA_SET),
            None,
            "it is a request"
        );
        message[46] = RESPONSE;
        assert_eq!(answer(&message, 7, PARENT_DATA_SET), Some(&[9][..]));
        assert_eq!(answer(&message, 8, PARENT_DATA_SET), None);
        assert_eq!(answer(&message, 7, PORT_DATA_SET), None);
        assert_eq!(answer(&message[..DATA - 1], 7, PARENT_DATA_SET), None);
        message[49] = 2; // an error
        assert_eq!(answer(&message, 7, PARENT_DATA_SET), None);
    }
}
