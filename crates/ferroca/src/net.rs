//! The transports, each behind a feature. Any other needs only `embedded-io-async`'s `Read`
//! and `Write` for [`Device::serve`](crate::Device::serve), or [`Datagrams`](crate::Datagrams).

#[cfg(feature = "mdns")]
pub mod mdns;
#[cfg(feature = "tokio")]
pub mod tokio;

use crate::Device;
use alloc::string::{String, ToString};
use core::pin::pin;
use futures_util::future::{Either, select};
use futures_util::stream::{FuturesUnordered, StreamExt};

/// Serves every connection that `accept` returns, all at once, until it fails.
///
/// `accept` may be dropped before it is done, and called again.
pub async fn serve_accepted<S, E>(
    accept: impl AsyncFn() -> Result<S, E>,
    serve: impl AsyncFn(S),
) -> Result<(), E> {
    let mut sessions = FuturesUnordered::new();
    loop {
        let accepted = {
            let accepting = pin!(accept());
            match sessions.is_empty() {
                true => accepting.await,
                false => match select(accepting, sessions.next()).await {
                    Either::Left((accepted, _)) => accepted,
                    Either::Right(_) => continue,
                },
            }
        };
        sessions.push(serve(accepted?));
    }
}

/// The type of service by which controllers find a device's TCP port, by mDNS or any other DNS.
pub const SERVICE: &str = "_oca._tcp";

/// What to call the device's service: its own name, cut to the 63 bytes that DNS allows.
pub fn service_name(device: &Device) -> String {
    let mut name = device.device_manager().device_name.get();
    if name.is_empty() {
        name.push_str("OCA device");
    }
    while name.len() > 63 {
        name.pop();
    }
    name
}

/// The service's TXT record. Its first two have to be first, and in this order.
///
/// Controllers tell devices apart by the last two, so a device should set both.
pub fn service_records(device: &Device) -> [(&'static str, String); 4] {
    let manager = device.device_manager();
    [
        ("txtvers", "1".into()),
        ("protovers", manager.oca_version.get().to_string()),
        ("modelGUID", manager.model_guid.get().to_string()),
        ("serialNumber", manager.serial_number.get()),
    ]
}

/// Runs two transports until either fails.
pub async fn try_both<E>(
    a: impl Future<Output = Result<(), E>>,
    b: impl Future<Output = Result<(), E>>,
) -> Result<(), E> {
    futures_util::future::try_join(a, b).await.map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_service_name_is_whole_characters_in_63_bytes() {
        let device = Device::new();
        let named = |name: &str| {
            device.device_manager().device_name.set(name.into());
            service_name(&device)
        };
        assert_eq!(named("Desk"), "Desk");
        assert_eq!(named(&"é".repeat(40)), "é".repeat(31));
        assert_eq!(named(""), "OCA device");
    }
}
