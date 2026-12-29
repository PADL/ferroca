//! IS-05: what clients have staged for each sender and receiver, and when that takes effect.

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
use core::any::Any;
use core::cell::{Cell, RefCell};
use core::pin::pin;
use core::time::Duration;
use futures_util::future::select;
use serde_json::{Map, Value, json};

/// How far ahead an activation can be scheduled.
const MAX_AHEAD: Duration = Duration::from_secs(24 * 60 * 60);
/// While an activation is scheduled, the time is checked this often, because the clock may be set.
const LOOK: Duration = Duration::from_secs(1);

pub(super) type Parameters = BTreeMap<&'static str, Value>;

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
    const ALL: [Self; 3] = [Self::Immediate, Self::Absolute, Self::Relative];

    fn name(self) -> &'static str {
        match self {
            Self::Immediate => "activate_immediate",
            Self::Absolute => "activate_scheduled_absolute",
            Self::Relative => "activate_scheduled_relative",
        }
    }
}

/// When settings take effect, or did. Every field is null when that is not planned.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Activation {
    mode: Option<Mode>,
    /// As the client gave it, which for a relative one is how long to wait.
    requested: Option<Timestamp>,
    time: Option<Timestamp>,
}

impl Activation {
    fn json(&self) -> Value {
        json!({
            "mode": self.mode.map(Mode::name),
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

/// Takes a field from an object and reads it, if it is there.
fn take<T>(
    from: &mut Map<String, Value>,
    name: &str,
    read: impl FnOnce(Value) -> Result<T, Failure>,
) -> Result<Option<T>, Failure> {
    from.remove(name).map(read).transpose()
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
        let request = Self {
            is_enabled: take(&mut body, "master_enable", |value| {
                let error = "`master_enable` has to be true or false";
                value.as_bool().ok_or_else(|| Failure::invalid(error))
            })?,
            peer: take(&mut body, peer_name(kind), |value| {
                Self::read_peer(value, peer_name(kind))
            })?,
            parameters: take(&mut body, "transport_params", Self::read_parameters)?,
            file: match kind {
                Kind::Receiver => take(&mut body, "transport_file", Self::read_file)?,
                _ => None,
            },
            activation: take(&mut body, "activation", Self::read_activation)?,
        };
        refuse_rest(body)?;
        Ok(request)
    }

    fn read_peer(value: Value, name: &str) -> Result<Option<String>, Failure> {
        let id = text(value, name)?;
        if id.as_deref().is_some_and(|id| !is_uuid(id)) {
            return Err(Failure::invalid(format!("`{name}` has to be a UUID")));
        }
        Ok(id)
    }

    fn read_parameters(value: Value) -> Result<Vec<Map<String, Value>>, Failure> {
        let Value::Array(legs) = value else {
            return Err(Failure::invalid("`transport_params` has to be an array"));
        };
        let legs = legs.into_iter();
        legs.map(|leg| object(leg, "Each of `transport_params`"))
            .collect()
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
        let known = |name: String| {
            let known = Mode::ALL.into_iter().find(|one| one.name() == name);
            known.ok_or_else(|| Failure::invalid(format!("`mode` cannot be `{name}`")))
        };
        let mode = text(mode, "mode")?.map(known).transpose()?;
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
        let is_kept = |(name, asked): (&&'static str, &Value)| {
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
    client: Rc<dyn Any>,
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

    /// What an endpoint does `now`, with what only the client who asked for that knows.
    fn complete(connection: &Connection, mut now: Settings) -> Settings {
        let state = connection.state.borrow();
        let activated = state.activated.as_ref().filter(|one| one.is_so(&now));
        if let Some(Activated { asked, .. }) = activated {
            now.peer = asked.peer.clone().filter(|_| now.is_enabled);
            now.file = asked.file.clone();
            // it need not keep them while it is disabled
            for (name, value) in asked.parameters.iter().filter(|one| one.1 != "auto") {
                now.parameters.insert(name, value.clone());
            }
        }
        now
    }

    pub(super) fn active_json(&self, connection: &Connection) -> Value {
        let settings = Self::complete(connection, self.active(connection.endpoint));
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

    /// What IS-04 says of a connection, as it was last observed.
    pub(super) fn subscription(connection: &Connection) -> Value {
        let last = connection.state.borrow().last.clone();
        let settings = Self::complete(connection, last.unwrap_or_default());
        json!({ peer_name(connection.kind): settings.peer, "active": settings.is_enabled })
    }

    pub(super) fn constraints_json(&self, connection: &Connection) -> Value {
        let all = self.constraints(connection.endpoint).into_iter();
        let all = all.map(|(name, allowed)| match allowed {
            Some(allowed) => (name, json!({ "enum": [allowed] })),
            None => (name, json!({})),
        });
        json!([all.collect::<Parameters>()])
    }

    /// Changes what is staged for an endpoint, and activates it if that is asked for. Returns the
    /// HTTP status, and what is staged then. A request that fails changes nothing.
    ///
    /// The caller has to refresh what IS-04 says afterwards, even if this fails.
    pub(super) async fn stage(
        &self,
        connection: &Connection,
        body: Value,
        client: &Rc<dyn Any>,
        clock: &impl Clock,
    ) -> Result<(u16, Value), Failure> {
        let kind = connection.kind;
        let request = Stage::read(body, kind)?;
        let ticket = connection.queue.join();
        ticket.turn().await;

        // another client may activate what this one stages
        let controller = LocalController::open(&self.device, client.clone());
        self.check_access(connection.endpoint, &controller)?;
        let staged = self.merge(connection, &request)?;
        // a null `mode` cancels an activation, but leaving `activation` out does not
        let is_cancelling = matches!(&request.activation, Some(one) if one.mode.is_none());
        let mut activation = request.activation.unwrap_or_default();
        activation.time = self.activation_time(&activation)?;
        if matches!(activation.mode, None | Some(Mode::Immediate)) {
            activation.requested = None;
        }
        {
            let mut state = connection.state.borrow_mut();
            if state.pending.is_some() && !is_cancelling {
                return Err(Failure::new(
                    423,
                    "An activation is scheduled: a null `mode` would cancel it",
                ));
            }
            if state.pending.take().is_some() {
                connection.scheduled.set();
            }
        }
        let json = staged.json(kind, &activation);
        if activation.mode == Some(Mode::Immediate) {
            self.activate(connection, staged, activation, &controller, clock)
                .await?;
            return Ok((200, json));
        }
        let mut state = connection.state.borrow_mut();
        state.staged = staged;
        if activation.mode.is_none() {
            return Ok((200, json));
        }
        let client = client.clone();
        state.pending = Some(Pending { activation, client });
        connection.scheduled.set();
        Ok((202, json))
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
                staged.parameters.extend(self.file_parameters(sdp)?);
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
                let known = constraints.iter().find(|one| one.0 == name);
                let (name, allowed) = known.ok_or_else(|| {
                    Failure::invalid(format!("`{name}` is not a parameter that this has"))
                })?;
                rtp::check(name, value, allowed.as_ref(), connection.kind)?;
                staged.parameters.insert(name, value.clone());
            }
        }
        if connection.kind == Kind::Receiver {
            self.wanted(connection.endpoint, &staged)?;
        }
        Ok(staged)
    }

    /// When an activation is to happen, if there is to be one.
    fn activation_time(&self, activation: &Activation) -> Result<Option<Timestamp>, Failure> {
        let Some(mode) = activation.mode else {
            return Ok(None);
        };
        let requested = || {
            let error = "A scheduled activation has to have a `requested_time`";
            let requested = activation.requested;
            requested.ok_or_else(|| Failure::invalid(error))
        };
        let now = (self.now)();
        let time = match mode {
            Mode::Immediate => now,
            Mode::Absolute => requested()?,
            Mode::Relative => Timestamp(now.0.saturating_add(requested()?.0)),
        };
        if time.0.saturating_sub(now.0) > MAX_AHEAD {
            return Err(Failure::invalid(
                "`requested_time` is more than a day ahead",
            ));
        }
        Ok(Some(time))
    }

    /// Has an endpoint do what is `staged`. Whoever calls this has the connection's turn.
    async fn activate(
        &self,
        connection: &Connection,
        staged: Settings,
        activation: Activation,
        controller: &LocalController,
        clock: &impl Clock,
    ) -> Result<(), Failure> {
        connection.is_activating.set(true);
        let _activating = Activating {
            shared: self,
            connection,
        };
        let endpoint = connection.endpoint;
        self.activate_endpoint(endpoint, &staged, controller, clock)
            .await?;
        let now = self.active(endpoint);
        let mut state = connection.state.borrow_mut();
        state.staged = staged.clone();
        state.activated = Some(Activated {
            asked: staged,
            read_back: now.parameters.clone(),
        });
        state.activation = activation;
        state.last = Some(now);
        // even if it already did all of that
        connection.is_renewed.set(true);
        Ok(())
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
                let staged = connection.state.borrow().staged.clone();
                let controller = LocalController::open(&self.device, client);
                // nobody is left to be told that it failed, but what is active says so
                let _ = self
                    .activate(connection, staged, activation, &controller, clock)
                    .await;
                self.refresh();
            }
        }
    }
}
