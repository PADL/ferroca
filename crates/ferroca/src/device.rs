//! The device: its objects, who has subscribed to them, and the carrying out of commands.

use crate::access::{AccessHook, Controller, Request};
use crate::behaviour;
use crate::classes::{
    Agent, Block, CounterNotifier, DeviceManager, Manager, NetworkApplication, NetworkInterface,
    NetworkManager, Root, SubscriptionManager, Worker,
};
use crate::counters::{self, Counting};
use crate::object::{Access, Emitter, Object};
use crate::slots::Reply;
use crate::sync::{Signal, Ticket};
use crate::types::{
    Event, EventID, ManagerDescriptor, Method, ONo, ObjectListEventData, PropertyChangeType,
    PropertyID, Status, SubscriptionManagerState,
};
use crate::wire::{
    Command, NotificationType, Outgoing, Parameters, encode_notification1, encode_notification2,
    encode_pdu,
};
use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::{rc::Rc, vec::Vec};
use core::cell::{Cell, RefCell};
use core::fmt;
use core::time::Duration;

/// The root block's number.
const ROOT_BLOCK: ONo = 100;
/// The first number that AES70 does not reserve.
const FIRST_UNRESERVED: ONo = 4096;

/// How much a device lets its controllers ask of it.
#[derive(Debug, Clone)]
pub struct Config {
    /// The longest PDU accepted; a controller that sends a longer one is disconnected.
    pub max_pdu_len: usize,
    /// How many of a controller's PDUs may be being carried out at once. No more are read
    /// until one is done.
    pub max_concurrent_pdus: usize,
    /// The most bytes kept for a controller that is slow to read them, before it is
    /// disconnected.
    pub max_backlog: usize,
    /// The longest heartbeat a controller may ask for.
    pub max_heartbeat: Duration,
    /// The most controllers served on one datagram socket.
    pub max_datagram_controllers: usize,
    pub max_subscriptions_per_controller: usize,
    /// How long a command may take, from when those before it are done. Its handler is dropped
    /// then, wherever it had got to, so a transaction that must not be cut short belongs in a
    /// task of its own.
    pub command_timeout: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_pdu_len: 1 << 20,
            max_concurrent_pdus: 32,
            max_backlog: 1 << 20,
            max_heartbeat: Duration::from_secs(60),
            max_datagram_controllers: 64,
            max_subscriptions_per_controller: 4096,
            command_timeout: Duration::from_secs(5),
        }
    }
}

impl Config {
    /// Limits for a microcontroller with some tens of kilobytes to spare.
    pub fn small() -> Self {
        Self {
            max_pdu_len: 2048,
            max_concurrent_pdus: 4,
            max_backlog: 8192,
            max_datagram_controllers: 4,
            max_subscriptions_per_controller: 64,
            ..Self::default()
        }
    }
}

/// Why an object could not be added.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddError {
    /// Another object has the number.
    NumberInUse(ONo),
    /// The block is not one of this device's.
    NoSuchBlock,
    /// The object is already in a device.
    AlreadyAdded,
}

impl fmt::Display for AddError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NumberInUse(ono) => write!(f, "object number {ono} is in use"),
            Self::NoSuchBlock => f.write_str("the block is not in this device"),
            Self::AlreadyAdded => f.write_str("the object is already in a device"),
        }
    }
}

impl core::error::Error for AddError {}

/// A controller's connection, for as long as it lasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct SessionId(u32);

/// What is to be sent to a controller.
#[derive(Debug, Default)]
pub(crate) struct Outbox {
    pdus: RefCell<VecDeque<Vec<u8>>>,
    len: Cell<usize>,
    /// The longest PDU that can be sent, which over datagrams is not very long.
    pub(crate) max_pdu_len: usize,
    pub(crate) ready: Signal,
    /// Set once the controller is to be let go.
    pub(crate) closed: Cell<bool>,
    pub(crate) closing: Signal,
}

impl Outbox {
    pub(crate) fn push(&self, pdu: Vec<u8>, max_backlog: usize) {
        // an event too long to send is lost, as any datagram may be
        if self.closed.get() || pdu.len() > self.max_pdu_len {
            return;
        }
        // one PDU is always taken, however long, so that a long answer can be given
        if self.len.get() > 0 && self.len.get() + pdu.len() > max_backlog {
            return self.close();
        }
        self.len.set(self.len.get() + pdu.len());
        self.pdus.borrow_mut().push_back(pdu);
        self.ready.set();
    }

    pub(crate) fn pop(&self) -> Option<Vec<u8>> {
        let pdu = self.pdus.borrow_mut().pop_front()?;
        self.len.set(self.len.get() - pdu.len());
        Some(pdu)
    }

    pub(crate) fn close(&self) {
        self.closed.set(true);
        self.closing.set();
    }
}

/// Which version of the event mechanism a subscription is of, and what it is known by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Subscriber {
    Ev1 { method: Method, context: Vec<u8> },
    Ev2,
}

#[derive(Debug, Clone)]
pub(crate) struct Subscription {
    pub(crate) session: SessionId,
    pub(crate) event: EventID,
    /// The one property whose changes are wanted, or all of them.
    pub(crate) property: Option<PropertyID>,
    pub(crate) subscriber: Subscriber,
}

impl Subscription {
    /// An EV1 subscriber's context is not part of what tells its subscriptions apart.
    pub(crate) fn is_same(&self, other: &Self) -> bool {
        let subscribers = match (&self.subscriber, &other.subscriber) {
            (Subscriber::Ev1 { method: a, .. }, Subscriber::Ev1 { method: b, .. }) => a == b,
            (Subscriber::Ev2, Subscriber::Ev2) => true,
            _ => false,
        };
        subscribers
            && (self.session, self.event, self.property)
                == (other.session, other.event, other.property)
    }
}

#[derive(Debug)]
pub struct Inner {
    pub(crate) config: Config,
    objects: RefCell<BTreeMap<ONo, Rc<dyn Object>>>,
    next_ono: Cell<ONo>,
    sessions: RefCell<BTreeMap<SessionId, Rc<Outbox>>>,
    next_session: Cell<u32>,
    pub(crate) subscriptions: RefCell<BTreeMap<ONo, Vec<Subscription>>>,
    /// Who has disabled notifications since they were last enabled.
    pub(crate) disabled_by: RefCell<BTreeSet<SessionId>>,
    /// What has changed while notifications are disabled.
    pub(crate) unannounced: RefCell<BTreeSet<ONo>>,
    pub(crate) counting: Counting,
    pub(crate) access_hook: RefCell<Option<AccessHook>>,
    #[cfg(feature = "nmos")]
    pub(crate) watches: crate::local::Watches,
    root: Rc<Block>,
    device_manager: Rc<DeviceManager>,
    pub(crate) subscription_manager: Rc<SubscriptionManager>,
    network_manager: Rc<NetworkManager>,
}

/// An AES70 device. Clones are the same device.
#[derive(Debug, Clone)]
pub struct Device(pub(crate) Rc<Inner>);

impl Default for Device {
    fn default() -> Self {
        Self::new()
    }
}

/// The version of AES70 that a device says it is of, which is later than the model's.
const AES70_2024: u16 = 4;

impl Device {
    /// A device with a root block and the managers that AES70 requires.
    pub fn new() -> Self {
        Self::with_config(Config::default())
    }

    pub fn with_config(config: Config) -> Self {
        let device = Self(Rc::new(Inner {
            config,
            objects: RefCell::default(),
            next_ono: Cell::new(FIRST_UNRESERVED),
            sessions: RefCell::default(),
            next_session: Cell::new(1),
            subscriptions: RefCell::default(),
            disabled_by: RefCell::default(),
            unannounced: RefCell::default(),
            counting: Counting::default(),
            access_hook: RefCell::default(),
            #[cfg(feature = "nmos")]
            watches: Default::default(),
            root: Rc::new(Block::new("")),
            device_manager: Rc::new(DeviceManager::new("Device Manager")),
            subscription_manager: Rc::new(SubscriptionManager::new("Subscription Manager")),
            network_manager: Rc::new(NetworkManager::new("Network Manager")),
        }));
        let inner = &device.0;
        inner
            .subscription_manager
            .state
            .set(SubscriptionManagerState::Normal);
        inner.device_manager.oca_version.set(AES70_2024);
        inner.device_manager.control_enabled.set(true);
        inner.root.type_.set(1);
        inner.register(ROOT_BLOCK, inner.root.clone());
        inner.add_manager(inner.device_manager.clone());
        inner.add_manager(inner.subscription_manager.clone());
        inner.add_manager(inner.network_manager.clone());
        device
    }

    /// Has `check` allow or refuse, usually with [`Status::PermissionDenied`], whatever a
    /// controller asks to do, before anything is done. Without one every controller may do
    /// everything.
    ///
    /// A subscription is to read its emitter, and is only checked when it is made. What an object
    /// says of others is not hidden: a block still lists members that a controller may not read.
    ///
    /// ```
    /// use ferroca::{Access, Device, Status};
    /// use std::net::SocketAddr;
    ///
    /// let device = Device::new();
    /// // others on the network may look, but not touch
    /// device.on_access(|request| {
    ///     let address = request.controller::<SocketAddr>();
    ///     let is_local = address.is_some_and(|address| address.ip().is_loopback());
    ///     match request.access {
    ///         Access::Write if !is_local => Err(Status::PermissionDenied),
    ///         _ => Ok(()),
    ///     }
    /// });
    /// ```
    pub fn on_access(&self, check: impl Fn(&Request<'_>) -> Result<(), Status> + 'static) {
        *self.0.access_hook.borrow_mut() = Some(AccessHook::new(check));
    }

    /// The block that holds all the others.
    pub fn root(&self) -> Rc<Block> {
        self.0.root.clone()
    }

    /// Where the device's name, manufacturer and serial number are.
    pub fn device_manager(&self) -> &DeviceManager {
        &self.0.device_manager
    }

    pub fn network_manager(&self) -> &NetworkManager {
        &self.0.network_manager
    }

    pub fn subscription_manager(&self) -> &SubscriptionManager {
        &self.0.subscription_manager
    }

    pub fn object(&self, ono: ONo) -> Option<Rc<dyn Object>> {
        self.0.object(ono)
    }

    /// Adds an object to a block, with a number of the device's choosing. That number
    /// depends on the order of adding, so controllers that remember numbers are better
    /// served by [`add_numbered`](Self::add_numbered).
    pub fn add<T: Object>(&self, block: &Block, object: T) -> Result<Rc<T>, AddError> {
        while self.object(self.0.next_ono.get()).is_some() {
            self.0.next_ono.set(self.0.next_ono.get() + 1);
        }
        self.add_numbered(block, self.0.next_ono.get(), object)
    }

    /// Adds an object to a block, with a number that is best 4096 or above: AES70 reserves
    /// those below.
    pub fn add_numbered<T: Object>(
        &self,
        block: &Block,
        ono: ONo,
        object: T,
    ) -> Result<Rc<T>, AddError> {
        let inner = &self.0;
        if !inner
            .object(block.ono())
            .is_some_and(|b| b.cast::<Block>().is_some_and(|b| core::ptr::eq(b, block)))
        {
            return Err(AddError::NoSuchBlock);
        }
        if object.root().ono() != 0 {
            return Err(AddError::AlreadyAdded);
        }
        if ono == 0 || inner.object(ono).is_some() {
            return Err(AddError::NumberInUse(ono));
        }
        let object = Rc::new(object);
        inner.register(ono, object.clone());
        let object_ref: &dyn Object = &*object;
        object_ref.root().set_container(block.ono());
        // each of these branches of the class tree has an owner of its own
        if let Some(worker) = object_ref.cast::<Worker>() {
            worker.owner.set(block.ono());
        } else if let Some(agent) = object_ref.cast::<Agent>() {
            agent.owner.set(block.ono());
        } else if let Some(interface) = object_ref.cast::<NetworkInterface>() {
            interface.owner.set(block.ono());
            inner
                .network_manager
                .network_interfaces
                .update(PropertyChangeType::ItemAdded, |all| all.push(ono));
        } else if let Some(application) = object_ref.cast::<NetworkApplication>() {
            application.owner.set(block.ono());
            inner
                .network_manager
                .network_applications
                .update(PropertyChangeType::ItemAdded, |all| all.push(ono));
        }
        block
            .action_objects
            .update(PropertyChangeType::ItemAdded, |all| {
                all.push(object_ref.identification())
            });
        Ok(object)
    }

    /// Adds one of the optional managers, which has the number AES70 gives its class.
    pub fn add_manager<T: Object>(&self, manager: T) -> Result<Rc<T>, AddError> {
        let object: &dyn Object = &manager;
        let ono = object
            .class()
            .id
            .fields()
            .get(2)
            .map_or(0, |index| ONo::from(*index));
        if ono == 0 || self.object(ono).is_some() || object.cast::<Manager>().is_none() {
            return Err(AddError::NumberInUse(ono));
        }
        let manager = Rc::new(manager);
        self.0.add_manager(manager.clone());
        Ok(manager)
    }

    /// Removes an object, and all that is in it if it is a block. Its subscribers are told
    /// that their subscriptions are over. The root block and managers cannot be removed.
    pub fn remove(&self, ono: ONo) -> bool {
        let inner = &self.0;
        let Some(object) = inner.object(ono).filter(|o| o.root().container() != 0) else {
            return false;
        };
        if let Some(block) = object.cast::<Block>() {
            for member in block.action_objects.get() {
                self.remove(member.ono);
            }
        }
        if let Some(container) = inner.object(object.root().container())
            && let Some(block) = container.cast::<Block>()
        {
            block
                .action_objects
                .update(PropertyChangeType::ItemDeleted, |all| {
                    all.retain(|m| m.ono != ono)
                });
        }
        let network = &inner.network_manager;
        for list in [&network.network_interfaces, &network.network_applications] {
            if list.borrow().contains(&ono) {
                list.update(PropertyChangeType::ItemDeleted, |all| {
                    all.retain(|o| *o != ono)
                });
            }
        }
        inner.end_subscriptions(ono);
        inner.objects.borrow_mut().remove(&ono);
        inner.stop_counting(ono);
        object.root().emitter().attach(0, Default::default());
        true
    }
}

impl Inner {
    pub(crate) fn object(&self, ono: ONo) -> Option<Rc<dyn Object>> {
        self.objects.borrow().get(&ono).cloned()
    }

    fn register(self: &Rc<Self>, ono: ONo, object: Rc<dyn Object>) {
        let emitter: &Emitter = object.root().emitter();
        emitter.attach(ono, Rc::downgrade(self));
        self.objects.borrow_mut().insert(ono, object.clone());
        self.start_counting(&*object);
    }

    pub(crate) fn all_objects(&self) -> Vec<Rc<dyn Object>> {
        self.objects.borrow().values().cloned().collect()
    }

    fn add_manager(self: &Rc<Self>, manager: Rc<dyn Object>) {
        let class = manager.class();
        let descriptor = ManagerDescriptor {
            object_number: ONo::from(class.id.fields()[2]),
            name: manager.root().role().into(),
            class_id: class.id.clone(),
            class_version: class.version,
        };
        self.register(descriptor.object_number, manager);
        self.device_manager
            .managers
            .update(PropertyChangeType::ItemAdded, |all| all.push(descriptor));
    }

    pub(crate) fn open_session(&self, max_pdu_len: usize) -> (SessionId, Rc<Outbox>) {
        let id = SessionId(self.next_session.get());
        self.next_session.set(id.0 + 1);
        let outbox = Rc::new(Outbox {
            max_pdu_len,
            ..Outbox::default()
        });
        self.sessions.borrow_mut().insert(id, outbox.clone());
        (id, outbox)
    }

    /// Forgets a controller, its locks and its subscriptions.
    pub(crate) fn close_session(&self, session: SessionId) {
        if self.sessions.borrow_mut().remove(&session).is_none() {
            return;
        }
        self.subscriptions.borrow_mut().retain(|_, subscriptions| {
            subscriptions.retain(|s| s.session != session);
            !subscriptions.is_empty()
        });
        for object in self.all_objects() {
            // fails for all but those it had locked
            let _ = object.root().release_lock(session);
        }
        let was_disabled = self.disabled_by.borrow_mut().remove(&session);
        if was_disabled && self.disabled_by.borrow().is_empty() {
            self.enable_notifications();
        }
    }

    /// Lets notifications be sent again, and tells of what changed while they were not.
    pub(crate) fn enable_notifications(&self) {
        self.disabled_by.take();
        let manager = &self.subscription_manager;
        manager.state.set(SubscriptionManagerState::Normal);
        let object_list = self.unannounced.take().into_iter().collect();
        manager
            .synchronize_state
            .emit(&ObjectListEventData { object_list });
    }

    pub(crate) fn is_open(&self, session: SessionId) -> bool {
        self.sessions.borrow().contains_key(&session)
    }

    fn send(&self, session: SessionId, kind: Outgoing, message: Vec<u8>) {
        let outbox = self.sessions.borrow().get(&session).cloned();
        if let (Some(outbox), Ok(pdu)) = (outbox, encode_pdu(kind, &[message])) {
            outbox.push(pdu, self.config.max_backlog);
        }
    }

    /// Sends an event to its subscribers.
    pub(crate) fn notify(&self, event: Event, property: Option<PropertyID>, data: &[u8]) {
        if let Some(property) = property
            && let Some(object) = self.object(event.emitter_ono)
        {
            if counters::is_private(&*object, property) {
                return self.counters_changed(&*object);
            }
            if object.cast::<CounterNotifier>().is_some() {
                self.filter_changed();
            }
        }
        // controllers that have disabled notifications have not disabled what is in the device
        #[cfg(feature = "nmos")]
        self.watches.mark(event.emitter_ono);
        if *self.subscription_manager.state.borrow() == SubscriptionManagerState::EventsDisabled {
            self.unannounced.borrow_mut().insert(event.emitter_ono);
            return;
        }
        let subscriptions = self.subscriptions.borrow();
        for subscription in subscriptions.get(&event.emitter_ono).into_iter().flatten() {
            let wanted = subscription.property.is_none() || subscription.property == property;
            if subscription.event != event.event_id || !wanted {
                continue;
            }
            let (kind, message) = match &subscription.subscriber {
                Subscriber::Ev1 { method, context } => (
                    Outgoing::Notification1,
                    encode_notification1(event, *method, context, data),
                ),
                Subscriber::Ev2 => (
                    Outgoing::Notification2,
                    encode_notification2(event, NotificationType::Event, data),
                ),
            };
            if let Ok(message) = message {
                self.send(subscription.session, kind, message);
            }
        }
    }

    /// Ends the subscriptions to an object that is going, telling those who can be told: the
    /// older version of the mechanism has no way to.
    fn end_subscriptions(&self, ono: ONo) {
        // the object was deleted, trying again will not help, and there is no more to say
        const OBJECT_DELETED: &[u8] = &[2, 0, 0, 0];
        for subscription in self
            .subscriptions
            .borrow_mut()
            .remove(&ono)
            .unwrap_or_default()
        {
            let event = Event {
                emitter_ono: ono,
                event_id: subscription.event,
            };
            if subscription.subscriber == Subscriber::Ev2
                && let Ok(message) =
                    encode_notification2(event, NotificationType::Exception, OBJECT_DELETED)
            {
                self.send(subscription.session, Outgoing::Notification2, message);
            }
        }
    }

    /// A place in the queue of the object a command is for.
    pub(crate) fn queue(&self, target: ONo) -> Option<Ticket> {
        Some(self.object(target)?.root().queue().join())
    }

    /// Carries out a command, once it is its turn.
    pub(crate) async fn execute(
        self: &Rc<Self>,
        controller: &Controller,
        command: &Command<'_>,
    ) -> Result<Reply, Status> {
        let object = self.object(command.target).ok_or(Status::BadONo)?;
        let (root, session) = (object.root(), controller.session);
        let method = (command.method.def_level, command.method.method_index);
        let check = |access| self.check_access(controller, &*object, Some(command.method), access);
        // what every object answers, and all but its role whoever has locked it: a controller
        // has to be able to find out what it is and that it is locked
        if method.0 == 1 {
            check(match method.1 {
                // SetLockNoReadWrite, Unlock and SetLockNoWrite
                3 | 4 | 6 => Access::Write,
                _ => Access::Read,
            })?;
            if method.1 == 5 {
                self.check_locks(session, root, Access::Read)?;
            }
            command.parameters.read::<()>(0)?;
            return self.answer_root(session, &*object, method.1);
        }
        let found = object.slot(method.0, method.1).ok_or(Status::BadMethod)?;
        // which is to read another object, and is checked when that is known
        let is_subscribing =
            !found.slot.is_implemented() && behaviour::is_subscribing(&*object, method);
        if !is_subscribing {
            check(found.action.access())?;
        }
        self.check_locks(session, root, found.action.access())?;
        self.recount_before(&*object, method);
        if !found.slot.is_implemented()
            && let Some(answer) =
                behaviour::answer(self, controller, &*object, method, command.parameters)
        {
            return answer;
        }
        let instead = self.admit_counting(&*object, method, command.parameters)?;
        let parameters = match &instead {
            Some(data) => Parameters { count: 1, data },
            None => command.parameters,
        };
        found.slot.perform(found.action, parameters).await
    }

    /// Refuses what another controller's lock is there to prevent. Locking the device
    /// manager locks the whole device.
    pub(crate) fn check_locks(
        &self,
        session: SessionId,
        root: &Root,
        access: Access,
    ) -> Result<(), Status> {
        self.device_manager.root().check_lock(session, access)?;
        root.check_lock(session, access)
    }

    fn answer_root(
        &self,
        session: SessionId,
        object: &dyn Object,
        index: u16,
    ) -> Result<Reply, Status> {
        use crate::types::LockState::{LockNoReadWrite, LockNoWrite};
        let root: &Root = object.root();
        // a controller that has gone, though its command was still to come, must not leave a
        // lock that nobody can undo
        if matches!(index, 3 | 6) && !self.is_open(session) {
            return Err(Status::InvalidRequest);
        }
        match index {
            // GetClassIdentification
            1 => Reply::new(1, &object.class().identification()),
            // GetLockable
            2 => Reply::new(1, &root.lockable()),
            // SetLockNoReadWrite
            3 => root
                .acquire_lock(session, LockNoReadWrite)
                .map(|()| Reply::default()),
            // Unlock
            4 => root.release_lock(session).map(|()| Reply::default()),
            // GetRole
            5 => Reply::new(1, &root.role()),
            // SetLockNoWrite
            6 => root
                .acquire_lock(session, LockNoWrite)
                .map(|()| Reply::default()),
            // GetLockState
            7 => Reply::new(1, &root.lock_state()),
            _ => Err(Status::BadMethod),
        }
    }
}
