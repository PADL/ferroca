//! OCP.1 marshalling (AES70-3 Clause 6): how values are written, and how messages are framed.

mod message;
mod values;

pub use message::*;
pub use values::*;

use alloc::vec::Vec;
use core::fmt;

/// Why a value could not be read or written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    /// The data ended before the value did.
    Truncated,
    /// The data holds something that is not a value of its type.
    Invalid,
    /// A collection has more items than its count can express.
    TooLong,
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Truncated => "data ended early",
            Self::Invalid => "invalid value",
            Self::TooLong => "too many items to encode",
        })
    }
}

impl core::error::Error for WireError {}

pub type Result<T, E = WireError> = core::result::Result<T, E>;

/// A value with an OCP.1 encoding.
pub trait Encode {
    fn encode(&self, out: &mut Vec<u8>) -> Result<()>;

    fn to_bytes(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        self.encode(&mut out)?;
        Ok(out)
    }
}

/// A value that can be read from its OCP.1 encoding.
pub trait Decode: Sized {
    fn decode(reader: &mut Reader<'_>) -> Result<Self>;

    /// Reads a value that must take up all of `data`.
    fn from_bytes(data: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(data);
        let value = Self::decode(&mut reader)?;
        if reader.is_empty() {
            Ok(value)
        } else {
            Err(WireError::Invalid)
        }
    }
}

/// A cursor over received data.
#[derive(Debug, Clone)]
pub struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self(data)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn remaining(&self) -> usize {
        self.0.len()
    }

    pub fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count).ok_or(WireError::Truncated)?;
        self.0 = rest;
        Ok(taken)
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let (taken, rest) = self.0.split_first_chunk().ok_or(WireError::Truncated)?;
        self.0 = rest;
        Ok(*taken)
    }

    pub fn rest(&mut self) -> &'a [u8] {
        core::mem::take(&mut self.0)
    }
}
