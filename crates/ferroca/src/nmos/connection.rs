//! IS-05: what clients have staged for each sender and receiver, and when that takes effect.

use super::http::Client;
use super::id::is_uuid;
use super::resource::Kind;
use super::time::Timestamp;
use super::{Shared, rtp};
use crate::Clock;
use crate::cm4::Endpoint;
use crate::local::LocalController;
use crate::sync::{Queue, Signal};
use crate::types::Status;
use alloc::borrow::Cow;
use alloc::{collections::BTreeMap, format, rc::Rc, string::String, vec::Vec};
use core::cell::{Cell, RefCell};
use core::pin::pin;
use core::time::Duration;
use futures_util::future::select;
use serde_json::{Map, Value, json};

/// How far ahead an activation can be scheduled.
const MAX_AHEAD: Duration = Duration::from_secs(24 * 60 * 60);
/// How often to look at the time while one is, as the clock that says it may be set.
const LOOK: Duration = Duration::from_secs(1);

pub(super) type Parameters = BTreeMap<String, Value>;

/// Why a request was refused: an HTTP status, and what to say of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Failure {
    pub(super) code: u16,
    pub(super) error: Cow<'static, str>,
    pub(super) debug: Option<String>,
}

impl Failure {
    pub(super) fn new(code: u16, error: impl Into<Cow<'static, str>>) -> Self {
        Self {
            code,
            error: error.into(),
            debug: None,
        }
    }

    pub(super) fn invalid(error: impl Into<Cow<'static, str>>) -> Self {
        Self::new(400, error)
    }

    /// `is_setting` is whether it was asked to take a setting, and not to act on those it has.
    pub(super) fn from_device(status: Status, is_setting: bool) -> Self {
        use Status::*;
        let (code, error) = match status {
            Locked => (423, "Another controller has locked the streams"),
            PermissionDenied => (403, "The device does not allow this client to do that"),
            BadFormat | ParameterError | ParameterOutOfRange | InvalidRequest if is_setting => {
                (400, "The device cannot receive that")
            }
            _ => (500, "The device could not do that"),
        };
        Self {
            debug: Some(format!("{status:?}")),
            ..Self::new(code, error)
        }
    }

    pub(super) fn json(&self) -> Value {
        json!({ "code": self.code, "error": self.error, "debug": self.debug })
    }
}

/// A document that describes a sender to a receiver: an SDP, here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct TransportFile {
    pub(super) data: Option<String>,
    kind: Option<String>,
}

/// What an endpoint does, or is to do.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Settings {
    pub(super) is_enabled: bool,
    /// The sender or receiver at the other end, if a client has said which it is.
    pub(super) peer: Option<String>,
    pub(super) parameters: Parameters,
    pub(super) file: TransportFile,
}

impl Settings {
    fn json(&self, kind: Kind, activation: &Activation) -> Value {
        let mut all = json!({
            "master_enable": self.is_enabled,
            peer_name(kind): self.peer,
            "activation": activation.json(),
            "transport_params": [self.parameters],
        });
        if kind == Kind::Receiver {
            all["transport_file"] = json!({ "data": self.file.data, "type": self.file.kind });
        }
        all
    }
}

fn peer_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Sender => "receiver_id",
        _ => "sender_id",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Immediate,
    Absolute,
    Relative,
}

impl Mode {
    const ALL: [(Self, &str); 3] = [
        (Self::Immediate, "activate_immediate"),
        (Self::Absolute, "activate_scheduled_absolute"),
        (Self::Relative, "activate_scheduled_relative"),
    ];
}

/// All of it is null unless there is one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Activation {
    mode: Option<Mode>,
    /// As the client gave it, which for a relative one is how long to wait.
    requested: Option<Timestamp>,
    time: Option<Timestamp>,
}

impl Activation {
    fn json(&self) -> Value {
        let name = |mode| Mode::ALL.iter().find(|one| one.0 == mode).map(|one| one.1);
        json!({
            "mode": self.mode.and_then(name),
            "requested_time": Timestamp::json(self.requested),
            "activation_time": Timestamp::json(self.time),
        })
    }
}

/// What a client asks to change. What it leaves out is to stay as it is.
#[derive(Debug, Default)]
struct Stage {
    is_enabled: Option<bool>,
    peer: Option<Option<String>>,
    parameters: Option<Vec<Map<String, Value>>>,
    file: Option<TransportFile>,
    activation: Option<Activation>,
}

fn object(value: Value, name: &str) -> Result<Map<String, Value>, Failure> {
    match value {
        Value::Object(object) => Ok(object),
        _ => Err(Failure::invalid(format!("{name} has to be an object"))),
    }
}

/// Text, or null.
fn text(value: Value, name: &str) -> Result<Option<String>, Failure> {
    match value {
        Value::Null => Ok(None),
        Value::String(text) => Ok(Some(text)),
        _ => Err(Failure::invalid(format!(
            "`{name}` has to be a string or null"
        ))),
    }
}

/// Refuses what is not known, as IS-05's schemas do.
fn refuse_rest(rest: Map<String, Value>) -> Result<(), Failure> {
    match rest.keys().next() {
        Some(name) => Err(Failure::invalid(format!("`{name}` is not known here"))),
        None => Ok(()),
    }
}

impl Stage {
    fn read(body: Value, kind: Kind) -> Result<Self, Failure> {
        let mut body = object(body, "The request")?;
        let peer = body.remove(peer_name(kind));
        let mut take = |name: &str| body.remove(name);
        let is_enabled = take("master_enable").map(|value| {
            let error = "`master_enable` has to be true or false";
            value.as_bool().ok_or_else(|| Failure::invalid(error))
        });
        let parameters = take("transport_params").map(|value| match value {
            Value::Array(legs) => {
                let legs = legs.into_iter();
                legs.map(|leg| object(leg, "Each of `transport_params`"))
                    .collect()
            }
            _ => Err(Failure::invalid("`transport_params` has to be an array")),
        });
        let activation = take("activation").map(Self::read_activation);
        let file = match kind {
            Kind::Receiver => take("transport_file").map(Self::read_file),
            _ => None,
        };
        refuse_rest(body)?;
        let peer = peer.map(|value| match text(value, peer_name(kind))? {
            Some(id) if !is_uuid(&id) => {
                let name = peer_name(kind);
                Err(Failure::invalid(format!("`{name}` has to be a UUID")))
            }
            id => Ok(id),
        });
        Ok(Self {
            is_enabled: is_enabled.transpose()?,
            peer: peer.transpose()?,
            parameters: parameters.transpose()?,
            file: file.transpose()?,
            activation: activation.transpose()?,
        })
    }

    fn read_file(value: Value) -> Result<TransportFile, Failure> {
        let mut file = object(value, "`transport_file`")?;
        let (Some(data), Some(kind)) = (file.remove("data"), file.remove("type")) else {
            return Err(Failure::invalid(
                "`transport_file` has to have `data` and `type`",
            ));
        };
        refuse_rest(file)?;
        let (data, kind) = (text(data, "data")?, text(kind, "type")?);
        if data.is_some() && kind.as_deref().is_some_and(|kind| kind != rtp::SDP_TYPE) {
            return Err(Failure::invalid("`transport_file` has to be an SDP"));
        }
        Ok(TransportFile { data, kind })
    }

    fn read_activation(value: Value) -> Result<Activation, Failure> {
        let mut activation = object(value, "`activation`")?;
        let mode = activation.remove("mode");
        let mode = mode.ok_or_else(|| Failure::invalid("`activation` has to have a `mode`"))?;
        let mode = match text(mode, "mode")? {
            None => None,
            Some(name) => {
                let known = Mode::ALL.iter().find(|one| one.1 == name);
                Some(
                    known
                        .ok_or_else(|| Failure::invalid(format!("`mode` cannot be `{name}`")))?
                        .0,
                )
            }
        };
        let time = activation.remove("requested_time").unwrap_or_default();
        refuse_rest(activation)?;
        let requested = text(time, "requested_time")?.map(|time| {
            let error = "`requested_time` has to be `<seconds>:<nanoseconds>`";
            Timestamp::parse(&time).ok_or_else(|| Failure::invalid(error))
        });
        Ok(Activation {
            mode,
            requested: requested.transpose()?,
            time: None,
        })
    }
}

/// What a client activated, and how the endpoint then said that itself.
#[derive(Debug)]
struct Activated {
    asked: Settings,
    read_back: Parameters,
}

impl Activated {
    /// Whether an endpoint still does what it was asked. What was left to it may be anything. One
    /// that is disabled need not keep its settings.
    fn is_so(&self, now: &Settings) -> bool {
        let is_kept = |(name, asked): (&String, &Value)| {
            let now = now.parameters.get(name);
            asked == "auto"
                || now == Some(asked)
                || now == self.read_back.get(name)
                || (!self.asked.is_enabled && now.is_none_or(Value::is_null))
        };
        now.is_enabled == self.asked.is_enabled && self.asked.parameters.iter().all(is_kept)
    }
}

/// An activation that is yet to happen, and who asked for it.
#[derive(Debug)]
struct Pending {
    activation: Activation,
    client: Client,
}

#[derive(Debug, Default)]
struct State {
    staged: Settings,
    pending: Option<Pending>,
    activated: Option<Activated>,
    /// When and how what is active came to be so.
    activation: Activation,
    /// What the endpoint last said that it does.
    last: Option<Settings>,
}

/// A sender or receiver, which is one of the device's endpoints.
#[derive(Debug)]
pub(super) struct Connection {
    pub(super) endpoint: Endpoint,
    pub(super) kind: Kind,
    pub(super) id: String,
    /// Set when its resource is to have another version even if it is the same.
    pub(super) is_renewed: Cell<bool>,
    /// The requests for it, each of which waits for the one before.
    queue: Rc<Queue>,
    is_activating: Cell<bool>,
    /// Set when an activation has been scheduled or cancelled.
    scheduled: Signal,
    state: RefCell<State>,
}

/// While there is one, what the endpoint does is on its way to something else.
struct Activating<'a> {
    shared: &'a Shared,
    connection: &'a Connection,
}

impl Drop for Activating<'_> {
    fn drop(&mut self) {
        self.connection.is_activating.set(false);
        self.shared.changes.mark();
    }
}

impl Connection {
    pub(super) fn new(endpoint: Endpoint, kind: Kind, id: String) -> Self {
        Self {
            endpoint,
            kind,
            id,
            is_renewed: Cell::new(false),
            queue: Rc::default(),
            is_activating: Cell::new(false),
            scheduled: Signal::default(),
            state: RefCell::default(),
        }
    }

    pub(super) fn is_activating(&self) -> bool {
        self.is_activating.get()
    }
}

impl Shared {
    pub(super) fn connection(&self, kind: Kind, id: &str) -> Option<&Connection> {
        let mut all = self.connections.iter();
        all.find(|one| one.kind == kind && one.id == id)
    }

    /// Takes note of what an endpoint does now, whoever had it do that.
    pub(super) fn observe(&self, connection: &Connection) {
        if connection.is_activating() {
            return; // it is looked at once that is done
        }
        let now = self.active(connection.endpoint);
        let mut state = connection.state.borrow_mut();
        if state.last.as_ref() == Some(&now) {
            return;
        }
        if !(state.activated.as_ref()).is_some_and(|activated| activated.is_so(&now)) {
            // something other than NMOS has changed it
            if state.last.is_some() {
                state.activation = Activation {
                    mode: Some(Mode::Immediate),
                    requested: None,
                    time: Some((self.now)()),
                };
            }
            state.activated = None;
            if state.pending.is_none() {
                state.staged = now.clone();
            }
        }
        connection.is_renewed.set(state.last.is_some());
        state.last = Some(now);
    }

    /// What an endpoint does, with what only the client who asked for that knows.
    fn active_settings(&self, connection: &Connection) -> Settings {
        let mut now = self.active(connection.endpoint);
        let state = connection.state.borrow();
        let activated = state.activated.as_ref().filter(|one| one.is_so(&now));
        if let Some(Activated { asked, .. }) = activated {
            now.peer = asked.peer.clone().filter(|_| now.is_enabled);
            now.file = asked.file.clone();
            // it need not keep them while it is disabled
            for (name, value) in asked.parameters.iter().filter(|one| one.1 != "auto") {
                now.parameters.insert(name.clone(), value.clone());
            }
        }
        now
    }

    pub(super) fn active_json(&self, connection: &Connection) -> Value {
        let settings = self.active_settings(connection);
        settings.json(connection.kind, &connection.state.borrow().activation)
    }

    /// What is staged, once whatever is being activated is.
    pub(super) async fn staged_json(&self, connection: &Connection) -> Value {
        let ticket = connection.queue.join();
        ticket.turn().await;
        let state = connection.state.borrow();
        let none = Activation::default();
        let activation = state.pending.as_ref().map_or(&none, |one| &one.activation);
        state.staged.json(connection.kind, activation)
    }

    /// What IS-04 says of a connection.
    pub(super) fn subscription(&self, connection: &Connection) -> Value {
        let settings = self.active_settings(connection);
        json!({ peer_name(connection.kind): settings.peer, "active": settings.is_enabled })
    }

    pub(super) fn constraints_json(&self, connection: &Connection) -> Value {
        let all = self.constraints(connection.endpoint).into_iter();
        let all = all.map(|(name, allowed)| match allowed {
            Some(allowed) => (name, json!({ "enum": allowed })),
            None => (name, json!({})),
        });
        json!([all.collect::<Parameters>()])
    }

    /// Changes what is staged for an endpoint, and activates it if that is asked for. Returns the
    /// HTTP status, and what is staged then. A request that fails changes nothing.
    pub(super) async fn stage(
        &self,
        connection: &Connection,
        body: Value,
        client: &Client,
        clock: &impl Clock,
    ) -> Result<(u16, Value), Failure> {
        let kind = connection.kind;
        let request = Stage::read(body, kind)?;
        let ticket = connection.queue.join();
        ticket.turn().await;

        let staged = self.merge(connection, &request)?;
        // to say that there is to be no activation is not the same as to say nothing of one
        let is_cancelling = request
            .activation
            .as_ref()
            .is_some_and(|one| one.mode.is_none());
        let mut activation = request.activation.unwrap_or_default();
        activation.time = self.activation_time(&activation)?;
        {
            let mut state = connection.state.borrow_mut();
            if state.pending.is_some() {
                if !is_cancelling {
                    return Err(Failure::new(
                        423,
                        "An activation is scheduled: a null `mode` would cancel it",
                    ));
                }
                state.pending = None;
                connection.scheduled.set();
            }
        }
        let previous = connection.state.borrow().staged.clone();
        connection.state.borrow_mut().staged = staged.clone();
        match activation.mode {
            None => Ok((200, staged.json(kind, &Activation::default()))),
            Some(Mode::Immediate) => {
                activation.requested = None;
                let json = staged.json(kind, &activation);
                let done = self.activate(connection, activation, client, clock).await;
                if let Err(failure) = done {
                    connection.state.borrow_mut().staged = previous;
                    return Err(failure);
                }
                Ok((200, json))
            }
            Some(_) => {
                let json = staged.json(kind, &activation);
                let client = *client;
                let pending = Pending { activation, client };
                connection.state.borrow_mut().pending = Some(pending);
                connection.scheduled.set();
                Ok((202, json))
            }
        }
    }

    /// What is staged, with what a request changes.
    fn merge(&self, connection: &Connection, request: &Stage) -> Result<Settings, Failure> {
        let mut staged = connection.state.borrow().staged.clone();
        if let Some(is_enabled) = request.is_enabled {
            staged.is_enabled = is_enabled;
        }
        if let Some(peer) = &request.peer {
            staged.peer = peer.clone();
        }
        if let Some(file) = &request.file {
            if let Some(sdp) = &file.data {
                staged.parameters.extend(self.parameters_in(sdp)?);
            }
            staged.file = file.clone();
        }
        // where these and the file disagree, these win
        if let Some(legs) = &request.parameters {
            let [leg] = &legs[..] else {
                return Err(Failure::invalid(
                    "`transport_params` has to have one element, as there is one network path",
                ));
            };
            let constraints = self.constraints(connection.endpoint);
            for (name, value) in leg {
                let known = constraints.iter().find(|one| one.0 == *name);
                let (_, allowed) = known.ok_or_else(|| {
                    Failure::invalid(format!("`{name}` is not a parameter that this has"))
                })?;
                rtp::check(name, value, allowed, connection.kind)?;
                staged.parameters.insert(name.clone(), value.clone());
            }
        }
        if connection.kind == Kind::Receiver {
            self.wanted(connection.endpoint, &staged)?;
        }
        Ok(staged)
    }

    /// When an activation is to happen, if there is to be one.
    fn activation_time(&self, activation: &Activation) -> Result<Option<Timestamp>, Failure> {
        let now = (self.now)();
        let Some(mode) = activation.mode else {
            return Ok(None);
        };
        if mode == Mode::Immediate {
            return Ok(Some(now));
        }
        let requested = activation.requested.ok_or_else(|| {
            Failure::invalid("A scheduled activation has to have a `requested_time`")
        })?;
        let ahead = match mode {
            Mode::Absolute => requested.0.saturating_sub(now.0),
            _ => requested.0,
        };
        if ahead > MAX_AHEAD {
            return Err(Failure::invalid(
                "`requested_time` is more than a day ahead",
            ));
        }
        Ok(Some(match mode {
            Mode::Absolute => requested,
            _ => Timestamp(now.0 + ahead),
        }))
    }

    /// Has an endpoint do what is staged. Whoever calls this has the connection's turn.
    async fn activate(
        &self,
        connection: &Connection,
        activation: Activation,
        client: &Client,
        clock: &impl Clock,
    ) -> Result<(), Failure> {
        let staged = connection.state.borrow().staged.clone();
        connection.is_activating.set(true);
        let activating = Activating {
            shared: self,
            connection,
        };
        // it holds no locks afterwards, as it is gone
        let controller = LocalController::open(&self.device, *client);
        let endpoint = connection.endpoint;
        let done = self.activate_endpoint(endpoint, &staged, &controller, clock);
        let done = done.await;
        if done.is_ok() {
            let now = self.active(endpoint);
            let mut state = connection.state.borrow_mut();
            state.activated = Some(Activated {
                asked: staged,
                read_back: now.parameters.clone(),
            });
            state.activation = activation;
            state.last = Some(now);
            // even if it already did all of that
            connection.is_renewed.set(true);
        }
        drop(activating);
        self.refresh();
        done
    }

    /// Activates what is scheduled, when it is.
    pub(super) async fn keep_schedule(&self, connection: &Connection, clock: &impl Clock) {
        loop {
            let time = |pending: &Pending| pending.activation.time;
            let due = connection.state.borrow().pending.as_ref().and_then(time);
            let Some(due) = due else {
                connection.scheduled.wait().await;
                continue;
            };
            let left = due.0.saturating_sub((self.now)().0);
            if !left.is_zero() {
                let sleep = pin!(clock.sleep(left.min(LOOK)));
                select(sleep, pin!(connection.scheduled.wait())).await;
                continue;
            }
            let ticket = connection.queue.join();
            ticket.turn().await;
            // it may have been cancelled, or put off, before this had its turn
            let pending = {
                let mut state = connection.state.borrow_mut();
                let is_due = |pending: &mut Pending| time(pending) == Some(due);
                state.pending.take_if(is_due)
            };
            if let Some(Pending { activation, client }) = pending {
                // nobody is left to be told that it failed, but what is active says so
                let _ = self.activate(connection, activation, &client, clock).await;
            }
        }
    }
}
