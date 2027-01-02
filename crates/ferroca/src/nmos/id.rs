//! The IDs of a node's resources. They are worked out and not stored, so that a device has the
//! same ones each time that it starts, and SwiftNMOS gives the same ones to the same device.

use super::resource::Kind;
use crate::types::{MediaStreamEndpointID, ONo};
use alloc::format;
use alloc::string::String;

type Uuid = [u8; 16];

/// SwiftNMOS's. To change this would be to change every ID.
const NAMESPACE: Uuid = 0xab19f44f_b172_4b2d_b1a5_8e1595f308cf_u128.to_be_bytes();

/// RFC 9562's version 5.
fn uuid(name: &str, namespace: &Uuid) -> Uuid {
    let mut hash = sha1_smol::Sha1::new();
    hash.update(namespace);
    hash.update(name.as_bytes());
    let digest = hash.digest().bytes();
    let mut uuid = [0; 16];
    uuid.copy_from_slice(&digest[..16]);
    uuid[6] = uuid[6] & 0x0f | 0x50;
    uuid[8] = uuid[8] & 0x3f | 0x80;
    uuid
}

fn text(uuid: &Uuid) -> String {
    let all = u128::from_be_bytes(*uuid);
    let part = |shift: u32, digits: u32| all >> shift & ((1 << (4 * digits)) - 1);
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        part(96, 8),
        part(80, 4),
        part(64, 4),
        part(48, 4),
        part(0, 12)
    )
}

/// Whether this is a UUID as NMOS writes one, in lower case.
pub(super) fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
        })
}

#[derive(Debug)]
pub(super) struct Ids {
    pub(super) node: String,
    pub(super) device: String,
    namespace: Uuid,
}

impl Ids {
    pub(super) fn new(seed: &str) -> Self {
        let node = uuid(&format!("node/{seed}"), &NAMESPACE);
        let device = uuid("device", &node);
        Self {
            node: text(&node),
            device: text(&device),
            namespace: device,
        }
    }

    /// The ID of what stands for an endpoint of a media transport application.
    pub(super) fn endpoint(
        &self,
        kind: Kind,
        application: ONo,
        endpoint: MediaStreamEndpointID,
    ) -> String {
        let name = format!("{}/{application}/{endpoint}", kind.name());
        text(&uuid(&name, &self.namespace))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_uuid_is_of_version_5() {
        // the example that RFC 9562 gives, in its appendix A.4
        let dns = 0x6ba7b810_9dad_11d1_80b4_00c04fd430c8_u128.to_be_bytes();
        let example = text(&uuid("www.example.com", &dns));
        assert_eq!(example, "2ed6657d-e927-568b-95e1-2665a8aea6a2");
        assert!(is_uuid(&example));
        assert!(!is_uuid(&example.to_uppercase()));
        assert!(!is_uuid(&example[1..]));
    }

    #[test]
    fn ids_differ_by_device_kind_and_endpoint() {
        let (one, two) = (Ids::new("one"), Ids::new("two"));
        let id = |ids: &Ids, kind, endpoint| ids.endpoint(kind, 4097, endpoint);
        let mut all = alloc::vec![one.node.clone(), one.device.clone(), two.node.clone()];
        for ids in [&one, &two] {
            for kind in [Kind::Sender, Kind::Flow] {
                all.extend([id(ids, kind, 1), id(ids, kind, 2)]);
            }
        }
        let count = all.len();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), count);
    }
}
