//! Asks linuxptp's `ptp4l` which clock it follows. It answers PTP's management messages on a
//! socket that anyone may use, and that only reads.

use ferroca::aes67::Ptp;
use ferroca::types::TimeSourceSyncStatus;
use std::io;
use std::path::Path;
use std::time::Duration;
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
const PORT_DATA_SET: u16 = 0x2004;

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
