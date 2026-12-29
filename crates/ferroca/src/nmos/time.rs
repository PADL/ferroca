//! TAI, which NMOS dates everything by.

use alloc::string::{String, ToString};
use core::fmt;
use core::time::Duration;
use serde_json::Value;

const NANOSECONDS: u32 = 1_000_000_000;

/// A time since TAI's 1970, written `<seconds>:<nanoseconds>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Timestamp(pub Duration);

impl Timestamp {
    /// The time by the system's clock, which is UTC's. TAI has been 37 seconds ahead of that since
    /// the leap second at the end of 2016.
    #[cfg(feature = "tokio")]
    pub fn from_system_clock() -> Self {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        Self(now.unwrap_or_default() + Duration::from_secs(37))
    }

    pub(super) fn parse(text: &str) -> Option<Self> {
        let (seconds, nanoseconds) = text.split_once(':')?;
        let is_number = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
        if !is_number(seconds) || !is_number(nanoseconds) {
            return None;
        }
        let nanoseconds = nanoseconds.parse().ok().filter(|n| *n < NANOSECONDS)?;
        Some(Self(Duration::new(seconds.parse().ok()?, nanoseconds)))
    }

    /// The first time after this one.
    pub(super) fn next(self) -> Self {
        Self(self.0.saturating_add(Duration::from_nanos(1)))
    }

    pub(super) fn json(time: Option<Self>) -> Value {
        time.map_or(Value::Null, |time| Value::String(time.to_string()))
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.0.as_secs(), self.0.subsec_nanos())
    }
}

impl From<Timestamp> for String {
    fn from(time: Timestamp) -> Self {
        time.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_is_read_as_it_is_written() {
        let time = Timestamp(Duration::new(1_439_299_836, 10));
        assert_eq!(time.to_string(), "1439299836:10");
        assert_eq!(Timestamp::parse("1439299836:10"), Some(time));
        for bad in ["", "1", ":", "1:", "-1:0", "+1:0", "1:1000000000", "1:2:3"] {
            assert_eq!(Timestamp::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_later_time_is_greater() {
        let last = Timestamp(Duration::new(1, 999_999_999));
        assert_eq!(last.next(), Timestamp(Duration::new(2, 0)));
        assert!(last.next() > last);
    }
}
