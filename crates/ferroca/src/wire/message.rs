//! OCP.1 messages and the protocol data units that carry them (AES70-3 Clause 6.2).

use super::{Decode, Encode, Reader, Result, WireError};
use crate::types::{Event, Method, MethodID, ONo, Status};
use alloc::vec::Vec;
use core::time::Duration;

const SYNC: u8 = 0x3b;
const PROTOCOL_VERSION: u16 = 1;
/// The sync byte, then the header: version, size, type and message count.
pub const HEADER_LEN: usize = 10;

const COMMAND: u8 = 0;
const COMMAND_RESPONSE_REQUIRED: u8 = 1;
const RESPONSE: u8 = 3;
const KEEP_ALIVE: u8 = 4;

/// The kinds of message a device sends many of to a PDU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Outgoing {
    /// The deprecated notification of AES70-3 Annex C.
    Notification1 = 2,
    Response = RESPONSE,
    Notification2 = 5,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Command<'a> {
    pub handle: u32,
    pub target: ONo,
    pub method: MethodID,
    pub parameters: Parameters<'a>,
}

/// A command's parameters: how many, and their encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Parameters<'a> {
    pub count: u8,
    pub data: &'a [u8],
}

/// What a controller may send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incoming<'a> {
    Commands {
        commands: Vec<Command<'a>>,
        response_required: bool,
    },
    KeepAlive(Duration),
    /// A response or notification, which a device has no use for.
    Other,
}

/// The size of the PDU that `data` starts with, sync byte included, once enough of it has
/// arrived to tell.
pub fn pdu_len(data: &[u8]) -> Result<Option<usize>> {
    if data.first().is_some_and(|sync| *sync != SYNC) {
        return Err(WireError::Invalid);
    }
    let Some(header) = data.get(..HEADER_LEN) else {
        return Ok(None);
    };
    let mut reader = Reader::new(&header[1..]);
    let (version, size) = <(u16, u32)>::decode(&mut reader)?;
    let size = usize::try_from(size)
        .ok()
        .and_then(|size| size.checked_add(1))
        .ok_or(WireError::TooLong)?;
    if version < PROTOCOL_VERSION || size < HEADER_LEN {
        return Err(WireError::Invalid);
    }
    Ok(Some(size))
}

impl<'a> Incoming<'a> {
    /// Reads one PDU, which must be all of `data`.
    pub fn decode(data: &'a [u8]) -> Result<Self> {
        if pdu_len(data)? != Some(data.len()) {
            return Err(WireError::Truncated);
        }
        let mut reader = Reader::new(&data[HEADER_LEN - 3..]);
        let (kind, count) = (u8::decode(&mut reader)?, u16::decode(&mut reader)?);
        match kind {
            COMMAND | COMMAND_RESPONSE_REQUIRED => {
                let commands = (0..count)
                    .map(|_| Command::decode(&mut reader))
                    .collect::<Result<_>>()?;
                if !reader.is_empty() {
                    return Err(WireError::Invalid);
                }
                Ok(Self::Commands {
                    commands,
                    response_required: kind == COMMAND_RESPONSE_REQUIRED,
                })
            }
            KEEP_ALIVE => match reader.remaining() {
                2 => Ok(Self::KeepAlive(Duration::from_secs(
                    u16::decode(&mut reader)?.into(),
                ))),
                4 => Ok(Self::KeepAlive(Duration::from_millis(
                    u32::decode(&mut reader)?.into(),
                ))),
                _ => Err(WireError::Invalid),
            },
            2 | RESPONSE | 5 => Ok(Self::Other),
            _ => Err(WireError::Invalid),
        }
    }
}

impl<'a> Command<'a> {
    fn decode(reader: &mut Reader<'a>) -> Result<Self> {
        // the size counts itself
        let size = usize::try_from(u32::decode(reader)?).map_err(|_| WireError::Truncated)?;
        let mut reader = Reader::new(reader.take(size.checked_sub(4).ok_or(WireError::Invalid)?)?);
        Ok(Self {
            handle: u32::decode(&mut reader)?,
            target: ONo::decode(&mut reader)?,
            method: MethodID::decode(&mut reader)?,
            parameters: Parameters {
                count: u8::decode(&mut reader)?,
                data: reader.rest(),
            },
        })
    }

    /// A PDU of this command alone, as a controller sends it.
    pub fn to_pdu(&self, response_required: bool) -> Result<Vec<u8>> {
        let message = sized(|out| {
            (self.handle, self.target, self.method, self.parameters.count).encode(out)?;
            out.extend_from_slice(self.parameters.data);
            Ok(())
        })?;
        pdu(
            if response_required {
                COMMAND_RESPONSE_REQUIRED
            } else {
                COMMAND
            },
            1,
            &message,
        )
    }
}

/// Writes a message after its size, which counts itself.
fn sized(write: impl FnOnce(&mut Vec<u8>) -> Result<()>) -> Result<Vec<u8>> {
    let mut out = alloc::vec![0; 4];
    write(&mut out)?;
    let size = u32::try_from(out.len()).map_err(|_| WireError::TooLong)?;
    out[..4].copy_from_slice(&size.to_be_bytes());
    Ok(out)
}

fn pdu(kind: u8, count: u16, messages: &[u8]) -> Result<Vec<u8>> {
    let size = u32::try_from(HEADER_LEN - 1 + messages.len()).map_err(|_| WireError::TooLong)?;
    let mut out = Vec::with_capacity(HEADER_LEN + messages.len());
    (SYNC, PROTOCOL_VERSION, size, kind, count).encode(&mut out)?;
    out.extend_from_slice(messages);
    Ok(out)
}

/// A PDU of `messages`, each already encoded.
pub fn encode_pdu(kind: Outgoing, messages: &[Vec<u8>]) -> Result<Vec<u8>> {
    pdu(
        kind as u8,
        u16::try_from(messages.len()).map_err(|_| WireError::TooLong)?,
        &messages.concat(),
    )
}

/// A keep-alive, in seconds where they are whole.
pub fn encode_keep_alive(heartbeat: Duration) -> Result<Vec<u8>> {
    match u16::try_from(heartbeat.as_secs()) {
        Ok(seconds) if heartbeat.subsec_nanos() == 0 => pdu(KEEP_ALIVE, 1, &seconds.to_be_bytes()),
        _ => {
            let millis = u32::try_from(heartbeat.as_millis()).map_err(|_| WireError::TooLong)?;
            pdu(KEEP_ALIVE, 1, &millis.to_be_bytes())
        }
    }
}

pub fn encode_response(handle: u32, status: Status, parameters: Parameters<'_>) -> Result<Vec<u8>> {
    sized(|out| {
        (handle, status, parameters.count).encode(out)?;
        out.extend_from_slice(parameters.data);
        Ok(())
    })
}

/// An EV1 notification, which calls `subscriber` in the controller.
pub fn encode_notification1(
    event: Event,
    subscriber: Method,
    context: &[u8],
    data: &[u8],
) -> Result<Vec<u8>> {
    const PARAMETER_COUNT: u8 = 2;
    sized(|out| {
        (subscriber, PARAMETER_COUNT, context, event).encode(out)?;
        out.extend_from_slice(data);
        Ok(())
    })
}

/// What an EV2 notification says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum NotificationType {
    /// The event has happened.
    Event = 0,
    /// The subscription has ended, though the controller did not ask for it to.
    Exception = 1,
}

pub fn encode_notification2(event: Event, kind: NotificationType, data: &[u8]) -> Result<Vec<u8>> {
    sized(|out| {
        (event, kind as u8).encode(out)?;
        out.extend_from_slice(data);
        Ok(())
    })
}
