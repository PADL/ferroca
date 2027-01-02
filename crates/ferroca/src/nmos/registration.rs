//! Keeping a node registered, so that controllers find it: IS-04's Registration API.

use super::Shared;
use super::describe::{NODE_API, ROOT};
use super::http::{self, Answer};
use super::resource::{Key, Kind};
use super::time::Timestamp;
use crate::Clock;
use crate::sync::{Signal, within};
use alloc::{collections::BTreeMap, format, rc::Rc, string::String, vec::Vec};
use core::cell::RefCell;
use core::convert::Infallible;
use core::pin::pin;
use core::time::Duration;
use edge_http::Method;
use embedded_io_async::{Read, Write};
use futures_util::future::{Either, select};

/// How often to say that the node is there. Registries forget one that has not for 12 seconds.
const HEARTBEAT: Duration = Duration::from_secs(5);
/// How long a registry may take to answer. Another could then still be told in time.
const TIMEOUT: Duration = Duration::from_secs(4);
/// How long to wait once no registry answers, and the most that this grows to.
const RETRIES: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(30));

/// How to reach a server.
pub trait Connect {
    type Stream: Read + Write;
    type Error;

    /// Connects to a host, which is given by its name or its IP address.
    async fn connect(&self, host: &str, port: u16) -> Result<Self::Stream, Self::Error>;
}

/// Where a registry's HTTP server is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registry {
    /// Its name or its IP address.
    pub host: String,
    pub port: u16,
    /// The lowest is the best.
    pub priority: u8,
}

impl Registry {
    pub fn new(host: impl Into<String>, port: u16) -> Self {
        Self {
            host: host.into(),
            port,
            priority: 0,
        }
    }

    /// What to call it in a request to it.
    fn authority(&self) -> String {
        match self.host.contains(':') {
            true => format!("[{}]:{}", self.host, self.port),
            false => format!("{}:{}", self.host, self.port),
        }
    }
}

#[derive(Debug, Default)]
struct Known {
    all: RefCell<Vec<Registry>>,
    changed: Signal,
}

/// The registries that there are, which may change as they are found. Clones are the same.
#[derive(Debug, Clone, Default)]
pub struct Registries(Rc<Known>);

impl Registries {
    pub fn new(all: impl IntoIterator<Item = Registry>) -> Self {
        let registries = Self::default();
        registries.set(all);
        registries
    }

    /// Says which there are now. A node stays with the one that it has for as long as that answers.
    pub fn set(&self, all: impl IntoIterator<Item = Registry>) {
        let mut all = Vec::from_iter(all);
        all.sort_by_key(|registry| registry.priority);
        if *self.0.all.borrow() != all {
            *self.0.all.borrow_mut() = all;
            self.0.changed.set();
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.all.borrow().is_empty()
    }
}

/// What a registry has of the node.
#[derive(Debug, Default)]
pub(super) struct Registration {
    /// The one that is to have it.
    registry: Option<Registry>,
    versions: BTreeMap<Key, Timestamp>,
    /// Those that the registry would not take, which it is not to be offered again.
    refused: BTreeMap<Key, Timestamp>,
}

impl Registration {
    pub(super) fn is_registered(&self) -> bool {
        self.versions.keys().any(|key| key.0 == Kind::Node)
    }

    /// Whether the registry has been offered this version of a resource.
    fn knows(&self, key: &Key, version: Timestamp) -> bool {
        let mut offered = [&self.versions, &self.refused].into_iter();
        offered.any(|all| all.get(key) == Some(&version))
    }

    fn forget(&mut self) {
        self.versions.clear();
        self.refused.clear();
    }
}

/// The registry did not answer, or said that it is at fault.
struct Lost;

/// The path of what is in the Registration API.
fn own_path(rest: &str) -> String {
    format!("/{ROOT}/registration/{NODE_API}/{rest}")
}

/// The path of what is at a URL.
fn path(location: &str) -> Option<&str> {
    match location.split_once("://") {
        Some((_, rest)) => rest.find('/').map(|start| &rest[start..]),
        None => Some(location).filter(|location| location.starts_with('/')),
    }
}

/// A registry that is being told of a node.
struct Conversation<'a, C, T> {
    shared: &'a Shared,
    registry: &'a Registry,
    connector: &'a C,
    clock: &'a T,
}

impl<C: Connect, T: Clock> Conversation<'_, C, T> {
    async fn ask(&self, method: Method, path: &str, body: &str) -> Result<Answer, Lost> {
        let answer = within(TIMEOUT, self.clock, async {
            let Registry { host, port, .. } = self.registry;
            let stream = self.connector.connect(host, *port).await.ok()?;
            let authority = self.registry.authority();
            let answer = http::request(stream, &authority, (method, path), body);
            answer.await.ok()
        });
        let answer = answer.await.flatten().ok_or(Lost)?;
        // it may take the same request later, or another registry may
        if answer.code >= 500 || matches!(answer.code, 408 | 429) {
            return Err(Lost);
        }
        Ok(answer)
    }

    async fn delete(&self, (kind, id): &Key) -> Result<(), Lost> {
        let path = own_path(&format!("resource/{}/{id}", kind.plural()));
        let answer = self.ask(Method::Delete, &path, "").await?;
        self.delete_elsewhere(&answer).await
    }

    /// A registry that has the node by another version of its API says where, and it has to be
    /// removed there first.
    async fn delete_elsewhere(&self, answer: &Answer) -> Result<(), Lost> {
        if answer.code == 409
            && let Some(path) = answer.location.as_deref().and_then(path)
        {
            self.ask(Method::Delete, path, "").await?;
        }
        Ok(())
    }

    async fn post(&self, key: &Key, version: Timestamp) -> Result<(), Lost> {
        let registration = &self.shared.registration;
        let Some(data) = self.shared.store.borrow().get(key) else {
            return Ok(());
        };
        let body = format!(r#"{{"type":"{}","data":{data}}}"#, key.0.name());
        let path = own_path("resource");
        let mut answer = self.ask(Method::Post, &path, &body).await?;
        let is_first = key.0 == Kind::Node && !registration.borrow().is_registered();
        if is_first && answer.code == 200 {
            // the registry has the node from before the device last started, so it may also have
            // resources that the node had then
            self.delete(key).await?;
            answer = self.ask(Method::Post, &path, &body).await?;
        } else if answer.code == 409 {
            self.delete_elsewhere(&answer).await?;
            answer = self.ask(Method::Post, &path, &body).await?;
        }
        let mut registration = registration.borrow_mut();
        if matches!(answer.code, 200 | 201) {
            // others may have been refused only for want of this
            registration.refused.retain(|other, _| other.0 <= key.0);
            registration.versions.insert(key.clone(), version);
        } else {
            registration.refused.insert(key.clone(), version);
        }
        Ok(())
    }

    /// Tells the registry of whatever it has not been told of, for as long as it has the node.
    async fn synchronise(&self) -> Lost {
        loop {
            let all = self.shared.store.borrow().versions();
            for (key, version) in all {
                if self.shared.registration.borrow().knows(&key, version) {
                    continue;
                }
                if self.post(&key, version).await.is_err() {
                    return Lost;
                }
                if !self.shared.registration.borrow().is_registered() {
                    return Lost; // it would take nothing else either
                }
            }
            self.shared.stored.wait().await;
        }
    }

    /// Whether the registry still has the node.
    async fn beat(&self) -> Result<bool, Lost> {
        let node = &self.shared.ids.node;
        let path = own_path(&format!("health/nodes/{node}"));
        let answer = self.ask(Method::Post, &path, "").await?;
        self.delete_elsewhere(&answer).await?;
        Ok(answer.code < 300)
    }

    /// Says that the node is there until the registry does not know it, or does not answer.
    async fn keep_beating(&self) -> Result<(), Lost> {
        loop {
            let start = self.clock.now();
            if self.shared.registration.borrow().is_registered() && !self.beat().await? {
                return Ok(());
            }
            let taken = self.clock.now().saturating_sub(start);
            self.clock.sleep(HEARTBEAT.saturating_sub(taken)).await;
        }
    }

    /// Keeps the node registered here for as long as the registry answers. If another had the node
    /// before, this one may have been told of it by that, and so is asked first.
    async fn hold(&self) -> Lost {
        loop {
            // these run side by side, so that a slow synchronisation does not stop the heartbeats
            match select(pin!(self.synchronise()), pin!(self.keep_beating())).await {
                Either::Left((lost, _)) | Either::Right((Err(lost), _)) => return lost,
                Either::Right((Ok(()), _)) => self.shared.registration.borrow_mut().forget(),
            }
        }
    }
}

impl Shared {
    pub(super) async fn register(
        &self,
        registries: &Registries,
        connector: &impl Connect,
        clock: &impl Clock,
    ) -> Infallible {
        let mut wait = RETRIES.0;
        let mut failed: Vec<Registry> = Vec::new();
        loop {
            // others may have been found since the last one was chosen
            let next = {
                let all = registries.0.all.borrow();
                all.iter().find(|one| !failed.contains(one)).cloned()
            };
            if let Some(registry) = next {
                self.registration.borrow_mut().registry = Some(registry.clone());
                let conversation = Conversation {
                    shared: self,
                    registry: &registry,
                    connector,
                    clock,
                };
                let start = clock.now();
                let Lost = conversation.hold().await;
                if clock.now().saturating_sub(start) > HEARTBEAT * 2 {
                    // it was there for a while, and the others may be again
                    wait = RETRIES.0;
                    failed.clear();
                }
                failed.push(registry);
                continue;
            }
            failed.clear();
            // whatever had it has by now forgotten it, or soon will have
            *self.registration.borrow_mut() = Registration::default();
            if registries.is_empty() {
                registries.0.changed.wait().await;
            } else {
                select(pin!(clock.sleep(wait)), pin!(registries.0.changed.wait())).await;
                wait = (wait * 2).min(RETRIES.1);
            }
        }
    }

    pub(super) async fn unregister(&self, connector: &impl Connect, clock: &impl Clock) {
        let registration = self.registration.take();
        let Some(registry) = &registration.registry else {
            return;
        };
        let conversation = Conversation {
            shared: self,
            registry,
            connector,
            clock,
        };
        // the last first, as each refers to those before it
        for key in registration.versions.keys().rev() {
            if conversation.delete(key).await.is_err() {
                return; // it would not answer for the others either
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_location_may_be_a_url_or_a_path() {
        assert_eq!(path("http://192.0.2.1:80/x-nmos/a"), Some("/x-nmos/a"));
        assert_eq!(path("/x-nmos/a"), Some("/x-nmos/a"));
        assert_eq!(path("http://192.0.2.1"), None);
        assert_eq!(path("a"), None);
    }
}
