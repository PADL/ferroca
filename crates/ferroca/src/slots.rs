//! The parts of an object: its properties, methods and events.

use crate::object::{Action, Emitter, Root, Slot};
use crate::types::{EventID, PropertyChangeType, PropertyID, Status};
use crate::wire::{Decode, Encode, Parameters, WireError};
use alloc::{boxed::Box, rc::Rc, vec::Vec};
use core::cell::{Cell, Ref, RefCell};
use core::fmt;
use core::marker::PhantomData;
use core::ops::Deref;
use futures_util::future::{FutureExt, LocalBoxFuture, ready};

/// What a method returns: how many values, and their encoding.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reply {
    pub count: u8,
    pub data: Vec<u8>,
}

impl Reply {
    pub fn new(count: u8, values: &impl Encode) -> Result<Self, Status> {
        // only a collection too long to count can fail to encode
        let data = values.to_bytes().map_err(|_| Status::BufferOverflow)?;
        Ok(Self { count, data })
    }
}

impl Parameters<'_> {
    /// Reads all `count` of the parameters a method takes.
    pub fn read<T: Decode>(&self, count: u8) -> Result<T, Status> {
        if self.count != count {
            return Err(Status::ParameterError);
        }
        T::from_bytes(self.data).map_err(|error| match error {
            WireError::Truncated => Status::ParameterError,
            _ => Status::BadFormat,
        })
    }
}

type Hook<A, R> = Rc<dyn Fn(A) -> LocalBoxFuture<'static, Result<R, Status>>>;
/// Taken out before it is called, so that it may replace itself.
type HookCell<A, R> = RefCell<Option<Hook<A, R>>>;

fn hook<A, R, F>(handler: impl Fn(A) -> F + 'static) -> Option<Hook<A, R>>
where
    F: Future<Output = Result<R, Status>> + 'static,
{
    Some(Rc::new(move |argument| handler(argument).boxed_local()))
}

fn encode_change(
    property: PropertyID,
    value: &impl Encode,
    change: PropertyChangeType,
) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    // a value too long to encode cannot be sent, nor can a getter return it
    let result = (property, value, change).encode(&mut data);
    result.is_ok().then_some(data)
}

pub(crate) fn emit_change(
    emitter: &Emitter,
    property: PropertyID,
    value: &impl Encode,
    change: PropertyChangeType,
) {
    if let Some(data) = encode_change(property, value, change) {
        emitter.emit(Root::PROPERTY_CHANGED, Some(property), &data);
    }
}

/// A property of an object.
///
/// The device reads and changes it with [`get`](Self::get) and [`set`](Self::set), and
/// subscribers are told of a change however it comes about. For a controller to reach
/// hardware, give it [`on_set`](Self::on_set) and [`on_get`](Self::on_get).
pub struct Property<T> {
    id: PropertyID,
    value: RefCell<T>,
    on_set: HookCell<T, T>,
    on_get: HookCell<(), T>,
    emitter: Rc<Emitter>,
}

impl<T: Default> Property<T> {
    #[doc(hidden)]
    pub fn new(emitter: &Rc<Emitter>, level: u16, index: u16) -> Self {
        Self {
            id: PropertyID::new(level, index),
            value: RefCell::default(),
            on_set: RefCell::default(),
            on_get: RefCell::default(),
            emitter: emitter.clone(),
        }
    }
}

impl<T: Encode + Decode + Clone + PartialEq + 'static> Property<T> {
    pub fn id(&self) -> PropertyID {
        self.id
    }

    pub fn get(&self) -> T {
        self.value.borrow().clone()
    }

    /// Looks at the value without copying it. Let go of it before anything else can run.
    pub fn borrow(&self) -> Ref<'_, T> {
        self.value.borrow()
    }

    /// Changes the value, telling subscribers if it is a new one. This does not call the
    /// `on_set` handler: it is for the device to say what has already happened.
    pub fn set(&self, value: T) {
        if *self.value.borrow() != value {
            self.store(value, PropertyChangeType::CurrentChanged);
        }
    }

    /// Changes an item of a collection, telling subscribers how. They are sent all of it.
    pub fn update<R>(&self, change: PropertyChangeType, edit: impl FnOnce(&mut T) -> R) -> R {
        let result = edit(&mut self.value.borrow_mut());
        self.announce(change);
        result
    }

    /// Changes the value without telling anybody.
    pub(crate) fn edit_quietly<R>(&self, edit: impl FnOnce(&mut T) -> R) -> R {
        edit(&mut self.value.borrow_mut())
    }

    /// Has a controller's new value go to `handler` before it is stored. The controller is
    /// answered once the handler is done: with the handler's error, the property then left
    /// as it was, or else having stored the value that the handler returned, which need not
    /// be the one asked for.
    pub fn on_set<F>(&self, handler: impl Fn(T) -> F + 'static)
    where
        F: Future<Output = Result<T, Status>> + 'static,
    {
        *self.on_set.borrow_mut() = hook(handler);
    }

    /// Has `handler` find the value whenever a controller asks for it.
    pub fn on_get<F>(&self, handler: impl Fn() -> F + 'static)
    where
        F: Future<Output = Result<T, Status>> + 'static,
    {
        *self.on_get.borrow_mut() = hook(move |()| handler());
    }

    fn store(&self, value: T, change: PropertyChangeType) {
        self.value.replace(value);
        self.announce(change);
    }

    fn announce(&self, change: PropertyChangeType) {
        // let go of the value first, as counters are changed in turn
        let data = encode_change(self.id, &*self.value.borrow(), change);
        if let Some(data) = data {
            let event = Root::PROPERTY_CHANGED;
            self.emitter.emit(event, Some(self.id), &data);
        }
    }

    async fn fetch(&self) -> Result<T, Status> {
        let handler = self.on_get.borrow().clone();
        if let Some(handler) = handler {
            self.set(handler(()).await?);
        }
        Ok(self.get())
    }

    async fn command(&self, wanted: T) -> Result<Reply, Status> {
        let handler = self.on_set.borrow().clone();
        let value = match handler {
            Some(handler) => handler(wanted.clone()).await?,
            None => wanted.clone(),
        };
        // a controller that got less than it asked for has to hear so, change or not
        if value != wanted || value != *self.value.borrow() {
            self.store(value, PropertyChangeType::CurrentChanged);
        }
        Ok(Reply::default())
    }
}

impl<T: Encode + Decode + Clone + PartialEq + 'static> Slot for Property<T> {
    fn is_implemented(&self) -> bool {
        true
    }

    fn perform<'a>(
        &'a self,
        action: Action,
        parameters: Parameters<'a>,
    ) -> LocalBoxFuture<'a, Result<Reply, Status>> {
        async move {
            if action == Action::Set {
                return self.command(parameters.read(1)?).await;
            }
            parameters.read::<()>(0)?;
            Reply::new(1, &self.fetch().await?)
        }
        .boxed_local()
    }
}

impl<T: fmt::Debug> fmt::Debug for Property<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.value.borrow().fmt(f)
    }
}

/// A number type's own limits, which a property has until it is given closer ones.
pub trait Limits: Copy + PartialOrd {
    const LOWEST: Self;
    const HIGHEST: Self;
}

macro_rules! limits {
    ($($ty:ty)*) => {$(impl Limits for $ty {
        const LOWEST: Self = <$ty>::MIN;
        const HIGHEST: Self = <$ty>::MAX;
    })*};
}
limits!(i8 i16 i32 i64 u8 u16 u32 u64 f32 f64);

/// A numeric property with a range, outside which a controller cannot set it.
pub struct Bounded<T> {
    property: Property<T>,
    range: Cell<(T, T)>,
}

impl<T: Limits + Default> Bounded<T> {
    #[doc(hidden)]
    pub fn new(emitter: &Rc<Emitter>, level: u16, index: u16) -> Self {
        Self {
            property: Property::new(emitter, level, index),
            range: Cell::new((T::LOWEST, T::HIGHEST)),
        }
    }
}

impl<T: Limits + Encode + Decode + 'static> Bounded<T> {
    pub fn range(&self) -> (T, T) {
        self.range.get()
    }

    /// Sets the range, bringing the value within it.
    pub fn set_range(&self, min: T, max: T) {
        let (old_min, old_max) = self.range.replace((min, max));
        for (changed, bound, change) in [
            (old_min != min, min, PropertyChangeType::MinChanged),
            (old_max != max, max, PropertyChangeType::MaxChanged),
        ] {
            if changed {
                emit_change(&self.emitter, self.id, &bound, change);
            }
        }
        let value = self.get();
        if value < min {
            self.set(min);
        } else if value > max {
            self.set(max);
        }
    }
}

impl<T> Deref for Bounded<T> {
    type Target = Property<T>;
    fn deref(&self) -> &Property<T> {
        &self.property
    }
}

impl<T: Limits + Encode + Decode + 'static> Slot for Bounded<T> {
    fn is_implemented(&self) -> bool {
        true
    }

    fn perform<'a>(
        &'a self,
        action: Action,
        parameters: Parameters<'a>,
    ) -> LocalBoxFuture<'a, Result<Reply, Status>> {
        async move {
            let (min, max) = self.range();
            if action == Action::Set {
                let wanted: T = parameters.read(1)?;
                // not `wanted < min || wanted > max`, which would let NaN through
                if !(wanted >= min && wanted <= max) {
                    return Err(Status::ParameterOutOfRange);
                }
                return self.command(wanted).await;
            }
            parameters.read::<()>(0)?;
            Reply::new(3, &(self.fetch().await?, min, max))
        }
        .boxed_local()
    }
}

impl<T: fmt::Debug> fmt::Debug for Bounded<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.property.fmt(f)
    }
}

/// A method that is no property's getter or setter, taking `A` and returning `R`: a tuple
/// where there are several. `IN` and `OUT` are how many.
pub struct Operation<A, R, const IN: u8, const OUT: u8> {
    handler: HookCell<A, R>,
}

impl<A, R, const IN: u8, const OUT: u8> Operation<A, R, IN, OUT> {
    #[doc(hidden)]
    pub fn new(_emitter: &Rc<Emitter>, _level: u16, _index: u16) -> Self {
        Self {
            handler: RefCell::default(),
        }
    }

    /// Has `handler` answer the method, even one that the library would answer itself.
    pub fn on_call<F>(&self, handler: impl Fn(A) -> F + 'static)
    where
        F: Future<Output = Result<R, Status>> + 'static,
    {
        *self.handler.borrow_mut() = hook(handler);
    }
}

impl<A: Decode, R: Encode, const IN: u8, const OUT: u8> Slot for Operation<A, R, IN, OUT> {
    fn is_implemented(&self) -> bool {
        self.handler.borrow().is_some()
    }

    fn perform<'a>(
        &'a self,
        _action: Action,
        parameters: Parameters<'a>,
    ) -> LocalBoxFuture<'a, Result<Reply, Status>> {
        let Some(handler) = self.handler.borrow().clone() else {
            return Box::pin(ready(Err(Status::NotImplemented)));
        };
        async move { Reply::new(OUT, &handler(parameters.read(IN)?).await?) }.boxed_local()
    }
}

impl<A, R, const IN: u8, const OUT: u8> fmt::Debug for Operation<A, R, IN, OUT> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.handler.borrow().is_some() {
            "handled"
        } else {
            "not handled"
        })
    }
}

/// An event other than a change of property.
#[derive(Debug)]
pub struct EventSource<T> {
    id: EventID,
    emitter: Rc<Emitter>,
    data: PhantomData<fn(T)>,
}

impl<T> EventSource<T> {
    #[doc(hidden)]
    pub fn new(emitter: &Rc<Emitter>, level: u16, index: u16) -> Self {
        Self {
            id: EventID::new(level, index),
            emitter: emitter.clone(),
            data: PhantomData,
        }
    }
}

impl<T: Encode> EventSource<T> {
    /// Tells the event's subscribers that it has happened.
    pub fn emit(&self, data: &T) {
        if let Ok(data) = data.to_bytes() {
            self.emitter.emit(self.id, None, &data);
        }
    }
}
