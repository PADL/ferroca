//! Which controllers may do what, as the device has it.

use crate::device::{Inner, SessionId};
use crate::object::{Access, Object};
use crate::types::{MethodID, Status};
use alloc::rc::Rc;
use core::any::Any;
use core::fmt;

/// A controller being served, and who the device takes it to be.
#[derive(Debug, Clone)]
pub(crate) struct Controller {
    pub(crate) session: SessionId,
    pub(crate) identity: Rc<dyn Any>,
}

/// What a controller asks to do, for the device to allow or refuse: see
/// [`Device::on_access`](crate::Device::on_access).
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct Request<'a> {
    pub object: &'a dyn Object,
    /// The object's method, or none if it is to subscribe to the object's events, which may tell
    /// of any of its properties.
    pub method: Option<MethodID>,
    pub access: Access,
    identity: &'a dyn Any,
}

impl<'a> Request<'a> {
    /// Who the controller is, if that was given as a `T` when the device began to serve it.
    /// `serve_tcp`, `serve_udp` and `serve_nmos` give its `SocketAddr`, `serve_unix` its `UCred`,
    /// and [`Device::serve_datagrams`](crate::Device::serve_datagrams) its address.
    pub fn controller<T: Any>(&self) -> Option<&'a T> {
        self.identity.downcast_ref()
    }
}

type Check = dyn Fn(&Request<'_>) -> Result<(), Status>;

#[derive(Clone)]
pub(crate) struct AccessHook(Rc<Check>);

impl AccessHook {
    pub(crate) fn new(check: impl Fn(&Request<'_>) -> Result<(), Status> + 'static) -> Self {
        Self(Rc::new(check))
    }
}

impl fmt::Debug for AccessHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AccessHook")
    }
}

impl Inner {
    /// Refuses what the device will not have this controller do.
    pub(crate) fn check_access(
        &self,
        controller: &Controller,
        object: &dyn Object,
        method: Option<MethodID>,
        access: Access,
    ) -> Result<(), Status> {
        // it may itself be replaced meanwhile
        let hook = self.access_hook.borrow().clone();
        hook.map_or(Ok(()), |AccessHook(check)| {
            check(&Request {
                object,
                method,
                access,
                identity: &*controller.identity,
            })
        })
    }
}
