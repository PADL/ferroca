//! What to call the streams that are heard of, so that a controller can ask for them by name.

use crate::engine::{Heard, Stream};
use alloc::{collections::BTreeMap, format, string::String, string::ToString, vec::Vec};
use ferroca::aes67::{Registry, Source};
use ferroca::types::Time;

/// Keeps a registry up to date.
pub struct Sources {
    registry: Registry,
    /// By session, and which of its streams it is.
    names: BTreeMap<(String, u16), String>,
}

impl Sources {
    pub fn new(registry: Registry) -> Self {
        Self {
            registry,
            names: BTreeMap::new(),
        }
    }

    pub fn hear(&mut self, heard: Heard) {
        match heard {
            Heard::Gone { session } => self.forget(&session, 0),
            Heard::Stream(stream) => {
                self.forget(&stream.session, stream.count);
                self.add(stream);
            }
        }
    }

    /// Those of a session's streams from `count` on.
    fn forget(&mut self, session: &str, count: u16) {
        let key = |index| (session.to_string(), index);
        let gone: Vec<_> = self
            .names
            .range(key(count)..=key(u16::MAX))
            .map(|(key, _)| key.clone())
            .collect();
        for key in gone {
            if let Some(name) = self.names.remove(&key) {
                self.registry.remove(&name);
            }
        }
    }

    fn add(&mut self, stream: Stream) {
        let key = (stream.session.clone(), stream.index);
        let old = self.names.remove(&key);
        let name = self.name(&stream, old.as_deref());
        if let Some(old) = old.filter(|old| *old != name) {
            self.registry.remove(&old);
        }
        self.names.insert(key, name.clone());
        self.registry.insert(Source {
            name,
            flow: stream.flow,
            sdp: stream.sdp,
            info: format!("SAP {}", stream.origin),
            timestamp: Time {
                negative: false,
                seconds: stream.heard_at.as_secs(),
                nanoseconds: stream.heard_at.subsec_nanos(),
            },
        });
    }

    /// The session's own name if it can be, or with more to tell it from others.
    fn name(&self, stream: &Stream, old: Option<&str>) -> String {
        let mut name = match stream.name.trim() {
            // what SDP has for no name
            "" | "-" => stream.origin.to_string(),
            name => name.to_string(),
        };
        if stream.count > 1 {
            name += &format!(" ({})", stream.index + 1);
        }
        let with_origin = format!("{name} at {}", stream.origin);
        let numbered = (2..).map(|number| format!("{with_origin} #{number}"));
        let mut names = [name, with_origin.clone()].into_iter().chain(numbered);
        // it keeps the one it had, if that is still one of these, though a better may be free
        let is_old = |name: &String| Some(name.as_str()) == old;
        // a controller may have added one too
        let is_free = |name: &String| !self.registry.contains(name) || is_old(name);
        let most = self.names.len() + 3;
        let kept = names.clone().take(most).find(is_old);
        kept.or_else(|| names.find(is_free)).unwrap_or(with_origin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::time::Duration;
    use ferroca::Device;
    use ferroca::aes67::{Flow, l24};

    fn flow() -> Flow {
        Flow {
            mode: l24(48000.0, 2, 1e-3),
            source: [192, 0, 2, 1].into(),
            source_port: 0,
            destination: [239, 1, 2, 3].into(),
            destination_port: 5004,
            time_to_live: 32,
            payload_type: 96,
            timestamp_offset: 0,
        }
    }

    fn stream(session: &str, name: &str, index: u16, count: u16) -> Heard {
        Heard::Stream(Stream {
            session: session.into(),
            name: name.into(),
            index,
            count,
            flow: flow(),
            sdp: "v=0".into(),
            origin: [192, 0, 2, 1].into(),
            heard_at: Duration::from_secs(1),
        })
    }

    #[test]
    fn no_two_have_the_same_name() {
        let device = Device::new();
        let registry = Registry::add(&device, &device.root(), 4096).unwrap();
        let mut sources = Sources::new(registry.clone());
        let mut expect = |heard: &[Heard], expected: &[&str]| {
            for heard in heard {
                sources.hear(heard.clone());
            }
            let entries = registry.object.registry.borrow();
            let mut names: Vec<_> = entries
                .iter()
                .map(|entry| String::from_utf8(entry.id_external.clone()).unwrap())
                .collect();
            names.sort();
            assert_eq!(names, expected);
        };
        let gone = |session: &str| Heard::Gone {
            session: session.into(),
        };
        expect(&[stream("a", "Desk", 0, 1)], &["Desk"]);
        expect(
            &[stream("b", "Desk", 0, 1), stream("c", "Desk", 0, 1)],
            &["Desk", "Desk at 192.0.2.1", "Desk at 192.0.2.1 #2"],
        );
        // those that are left keep theirs, even when they change
        expect(
            &[gone("a"), stream("c", "Desk", 0, 1), gone("nobody")],
            &["Desk at 192.0.2.1", "Desk at 192.0.2.1 #2"],
        );
        expect(&[gone("b"), stream("c", "Stage", 0, 1)], &["Stage"]);
        // a session gets another stream, and then loses it
        expect(
            &[stream("c", "Stage", 0, 2), stream("c", "Stage", 1, 2)],
            &["Stage (1)", "Stage (2)"],
        );
        expect(&[stream("c", "Stage", 0, 1)], &["Stage"]);
        expect(&[gone("c"), stream("d", " - ", 0, 1)], &["192.0.2.1"]);
        // one that did not come from here is left alone
        registry.insert(Source {
            name: "Hall".into(),
            flow: flow(),
            sdp: String::new(),
            info: String::new(),
            timestamp: Time::default(),
        });
        expect(
            &[gone("d"), stream("e", "Hall", 0, 1)],
            &["Hall", "Hall at 192.0.2.1"],
        );
        expect(&[gone("e")], &["Hall"]);
    }
}
