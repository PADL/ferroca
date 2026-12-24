//! What every object is, whatever its class.

use crate::device::{Inner, SessionId};
use crate::slots::Reply;
use crate::sync::Queue;
use crate::types::{
    ClassID, ClassIdentification, Event, EventID, LockState, ONo, ObjectIdentification,
    PropertyChangeType, PropertyID, Status,
};
use crate::wire::Parameters;
use alloc::{rc::Rc, rc::Weak, string::String};
use core::any::{Any, TypeId};
use core::cell::{Cell, RefCell};
use core::fmt;
use futures_util::future::LocalBoxFuture;

/// What a class is called and numbered.
#[derive(Debug)]
pub struct Class {
    pub name: &'static str,
    pub version: u16,
    pub id: ClassID,
}

/// An object of a control class. [`oca_class!`](crate::oca_class) implements it.
pub trait Object: Any + fmt::Debug {
    fn class(&self) -> &'static Class;

    fn root(&self) -> &Root;

    /// What answers the method `index` of the class that is `level` deep in the class tree.
    fn slot(&self, level: u16, index: u16) -> Option<SlotRef<'_>>;

    /// The object as the class it is, or one that class derives from.
    fn view(&self, class: TypeId) -> Option<&dyn Any>;
}

impl dyn Object {
    /// The object as a `T`, where its class is that or derives from it.
    pub fn cast<T: Object>(&self) -> Option<&T> {
        self.view(TypeId::of::<T>())?.downcast_ref()
    }

    pub fn identification(&self) -> ObjectIdentification {
        ObjectIdentification {
            ono: self.root().ono(),
            class_identification: self.class().identification(),
        }
    }
}

impl Class {
    pub fn identification(&self) -> ClassIdentification {
        ClassIdentification {
            class_id: self.id.clone(),
            class_version: self.version,
        }
    }
}

/// Whether a method only looks at the object. A lock may keep other controllers from
/// changing the object, or from reading it too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
}

/// What a method does with its slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Get,
    Set,
    Call(Access),
}

impl Action {
    pub fn access(self) -> Access {
        match self {
            Self::Get => Access::Read,
            Self::Set => Access::Write,
            Self::Call(access) => access,
        }
    }
}

/// Part of an object that answers commands: a property, or a method that is not one's
/// getter or setter.
pub trait Slot {
    /// Whether the device answers this itself, rather than leaving it to the library.
    fn is_implemented(&self) -> bool;

    fn perform<'a>(
        &'a self,
        action: Action,
        parameters: Parameters<'a>,
    ) -> LocalBoxFuture<'a, Result<Reply, Status>>;
}

/// A slot, and what a method does with it.
#[derive(Clone, Copy)]
pub struct SlotRef<'a> {
    pub slot: &'a dyn Slot,
    pub action: Action,
}

impl fmt::Debug for SlotRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlotRef")
            .field("action", &self.action)
            .finish_non_exhaustive()
    }
}

/// How an object's properties and events reach the device's subscribers. Until the object
/// is added to a device it reaches nobody.
#[derive(Default)]
pub struct Emitter {
    ono: Cell<ONo>,
    device: RefCell<Weak<Inner>>,
}

impl Emitter {
    pub(crate) fn ono(&self) -> ONo {
        self.ono.get()
    }

    pub(crate) fn device(&self) -> Option<Rc<Inner>> {
        self.device.borrow().upgrade()
    }

    pub(crate) fn attach(&self, ono: ONo, device: Weak<Inner>) {
        self.ono.set(ono);
        self.device.replace(device);
    }

    /// Tells the event's subscribers; for a change of property, only those of that property
    /// or of all.
    pub(crate) fn emit(&self, event_id: EventID, property: Option<PropertyID>, data: &[u8]) {
        if let Some(device) = self.device() {
            device.notify(
                Event {
                    emitter_ono: self.ono(),
                    event_id,
                },
                property,
                data,
            );
        }
    }
}

impl fmt::Debug for Emitter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Emitter({})", self.ono())
    }
}

/// Class 1: what every object has.
#[derive(Debug)]
pub struct Root {
    role: String,
    lockable: Cell<bool>,
    lock: Cell<Option<(SessionId, LockState)>>,
    /// The block it is in, or zero for the root block and the managers.
    container: Cell<ONo>,
    emitter: Rc<Emitter>,
    queue: Rc<Queue>,
}

impl Root {
    pub const CLASS: &'static Class = &Class {
        name: "OcaRoot",
        version: 3,
        id: ClassID::new(&[1]),
    };
    pub(crate) const PROPERTY_CHANGED: EventID = EventID::new(1, 1);
    pub(crate) const LOCK_STATE: PropertyID = PropertyID::new(1, 6);

    pub fn new(role: impl Into<String>) -> Self {
        Self {
            role: role.into(),
            lockable: Cell::new(true),
            lock: Cell::new(None),
            container: Cell::new(0),
            emitter: Rc::default(),
            queue: Rc::default(),
        }
    }

    /// The object's number, or zero until it is added to a device.
    pub fn ono(&self) -> ONo {
        self.emitter.ono()
    }

    pub fn role(&self) -> &str {
        &self.role
    }

    pub fn lockable(&self) -> bool {
        self.lockable.get()
    }

    /// Whether controllers may lock the object, as at first they may.
    pub fn set_lockable(&self, lockable: bool) {
        self.lockable.set(lockable);
    }

    pub fn lock_state(&self) -> LockState {
        self.lock
            .get()
            .map_or(LockState::NoLock, |(_, state)| state)
    }

    #[doc(hidden)]
    pub fn emitter(&self) -> &Rc<Emitter> {
        &self.emitter
    }

    pub(crate) fn queue(&self) -> &Rc<Queue> {
        &self.queue
    }

    pub(crate) fn container(&self) -> ONo {
        self.container.get()
    }

    pub(crate) fn set_container(&self, container: ONo) {
        self.container.set(container);
    }

    /// Refuses what another controller's lock is there to prevent.
    pub(crate) fn check_lock(&self, session: SessionId, access: Access) -> Result<(), Status> {
        match self.lock.get() {
            Some((holder, _)) if holder == session => Ok(()),
            Some((_, LockState::LockNoWrite)) if access == Access::Read => Ok(()),
            Some(_) => Err(Status::Locked),
            None => Ok(()),
        }
    }

    pub(crate) fn acquire_lock(&self, session: SessionId, state: LockState) -> Result<(), Status> {
        if !self.lockable() {
            return Err(Status::NotImplemented);
        }
        match self.lock.get() {
            // the holder may turn one kind of lock into the other, but not take it twice
            Some((holder, held)) if holder != session || held == state => Err(Status::Locked),
            _ => {
                self.set_lock(Some((session, state)));
                Ok(())
            }
        }
    }

    pub(crate) fn release_lock(&self, session: SessionId) -> Result<(), Status> {
        if !self.lockable() {
            return Err(Status::NotImplemented);
        }
        match self.lock.get() {
            Some((holder, _)) if holder == session => {
                self.set_lock(None);
                Ok(())
            }
            Some(_) => Err(Status::Locked),
            None => Err(Status::InvalidRequest),
        }
    }

    fn set_lock(&self, lock: Option<(SessionId, LockState)>) {
        self.lock.set(lock);
        crate::slots::emit_change(
            &self.emitter,
            Self::LOCK_STATE,
            &self.lock_state(),
            PropertyChangeType::CurrentChanged,
        );
    }
}

impl Object for Root {
    fn class(&self) -> &'static Class {
        Self::CLASS
    }

    fn root(&self) -> &Root {
        self
    }

    /// The device answers this class's methods itself: none of them heeds a lock.
    fn slot(&self, _level: u16, _index: u16) -> Option<SlotRef<'_>> {
        None
    }

    fn view(&self, class: TypeId) -> Option<&dyn Any> {
        (class == TypeId::of::<Self>()).then_some(self)
    }
}
