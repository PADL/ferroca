//! IS-04's resources, and which versions of them there are.

use super::time::Timestamp;
use alloc::{collections::BTreeMap, format, string::String, vec::Vec};
use serde_json::Value;

/// In the order that a registry has to be told of them: each refers only to those before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Kind {
    Node,
    Device,
    Source,
    Flow,
    Sender,
    Receiver,
}

impl Kind {
    pub(super) const ALL: [Self; 6] = [
        Self::Node,
        Self::Device,
        Self::Source,
        Self::Flow,
        Self::Sender,
        Self::Receiver,
    ];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Node => "node",
            Self::Device => "device",
            Self::Source => "source",
            Self::Flow => "flow",
            Self::Sender => "sender",
            Self::Receiver => "receiver",
        }
    }

    /// What a path calls all of them.
    pub(super) fn plural(self) -> &'static str {
        match self {
            Self::Node => "nodes",
            Self::Device => "devices",
            Self::Source => "sources",
            Self::Flow => "flows",
            Self::Sender => "senders",
            Self::Receiver => "receivers",
        }
    }

    /// The TXT record that counts the changes to them, for a node with no registry.
    #[cfg(feature = "mdns")]
    pub(super) fn counter(self) -> &'static str {
        match self {
            Self::Node => "ver_slf",
            Self::Device => "ver_dvc",
            Self::Source => "ver_src",
            Self::Flow => "ver_flw",
            Self::Sender => "ver_snd",
            Self::Receiver => "ver_rcv",
        }
    }
}

pub(super) type Key = (Kind, String);

#[derive(Debug)]
struct Resource {
    version: Timestamp,
    /// All of it but its version, as JSON. An object of `Value`s would take far more memory.
    body: String,
}

impl Resource {
    fn json(&self) -> String {
        // which is an object, and never an empty one
        let rest = self.body.strip_prefix('{').unwrap_or_default();
        format!(r#"{{"version":"{}",{rest}"#, self.version)
    }
}

/// A node's resources. What there are never changes, but what is in them does.
#[derive(Debug, Default)]
pub(super) struct Store {
    resources: BTreeMap<Key, Resource>,
    latest: Timestamp,
    /// How often resources of a kind have changed.
    changes: BTreeMap<Kind, u8>,
}

impl Store {
    /// Keeps a resource, which has another version only if it is different or is said to be.
    /// Returns whether it has.
    pub(super) fn put(&mut self, key: Key, body: &Value, is_new: bool, now: Timestamp) -> bool {
        let body = format!("{body}");
        let known = self.resources.get(&key);
        if !is_new && known.is_some_and(|known| known.body == body) {
            return false;
        }
        // versions go up even when the clock does not
        self.latest = now.max(self.latest.next());
        let changes = self.changes.entry(key.0).or_default();
        *changes = changes.wrapping_add(1);
        let version = self.latest;
        self.resources.insert(key, Resource { version, body });
        true
    }

    /// As JSON.
    pub(super) fn get(&self, key: &Key) -> Option<String> {
        self.resources.get(key).map(Resource::json)
    }

    /// All of a kind, as a JSON array.
    pub(super) fn all(&self, kind: Kind) -> String {
        let all = self.resources.iter().filter(|(key, _)| key.0 == kind);
        let all = Vec::from_iter(all.map(|(_, resource)| resource.json()));
        format!("[{}]", all.join(","))
    }

    /// Each resource's version, in the order that a registry has to be told of them.
    pub(super) fn versions(&self) -> Vec<(Key, Timestamp)> {
        let all = self.resources.iter();
        all.map(|(key, resource)| (key.clone(), resource.version))
            .collect()
    }

    #[cfg(feature = "mdns")]
    pub(super) fn change_count(&self, kind: Kind) -> u8 {
        self.changes.get(&kind).copied().unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::time::Duration;

    #[test]
    fn a_version_changes_with_what_is_in_a_resource() {
        let mut store = Store::default();
        let key = (Kind::Device, String::from("x"));
        let body = |label: &str| serde_json::json!({ "label": label });
        let now = Timestamp(Duration::from_secs(10));
        let version = |store: &Store| store.versions()[0].1;

        assert!(store.put(key.clone(), &body("a"), false, now));
        assert_eq!(version(&store), now);
        assert!(!store.put(key.clone(), &body("a"), false, now.next()));
        assert_eq!(version(&store), now);
        // by a clock that has gone back
        assert!(store.put(key.clone(), &body("b"), false, Timestamp::default()));
        assert_eq!(version(&store), now.next());
        assert!(store.put(key.clone(), &body("b"), true, now));
        assert_eq!(version(&store), now.next().next());
        let json = r#"{"version":"10:2","label":"b"}"#;
        assert_eq!(store.get(&key).unwrap(), json);
        assert_eq!(store.all(Kind::Device), format!("[{json}]"));
        assert_eq!(store.all(Kind::Sender), "[]");
    }
}
