//! What other parts of a device's program need of it: to give it commands as a controller does,
//! and to know when it has changed.

use crate::access::Controller;
use crate::device::Inner;
use crate::object::Access;
use crate::sync::Signal;
use crate::types::{MethodID, ONo, Status};
use crate::wire::{Command, Encode, Parameters};
use crate::{Clock, Device, Object};
use alloc::{collections::BTreeSet, rc::Rc, vec::Vec};
use core::any::Any;
use core::cell::RefCell;

/// A controller within the device. Locks, the access hook, the order of commands and the time
/// that one may take are the same for it as for any other. It takes no notifications.
pub(crate) struct LocalController {
    device: Rc<Inner>,
    controller: Controller,
}

impl LocalController {
    pub(crate) fn open(device: &Device, identity: Rc<dyn Any>) -> Self {
        let (session, _) = device.0.open_session(0);
        Self {
            device: device.0.clone(),
            controller: Controller { session, identity },
        }
    }

    /// Whether the device would let this call a method, now, that changes something.
    pub(crate) fn check_write(&self, object: &dyn Object, method: MethodID) -> Result<(), Status> {
        let Controller { session, .. } = self.controller;
        let access = Access::Write;
        self.device
            .check_access(&self.controller, object, Some(method), access)?;
        self.device.check_locks(session, object.root(), access)
    }

    /// Calls a method that takes `count` parameters and returns nothing.
    pub(crate) async fn call(
        &self,
        target: ONo,
        method: MethodID,
        count: u8,
        parameters: &impl Encode,
        clock: &impl Clock,
    ) -> Result<(), Status> {
        let data = parameters
            .to_bytes()
            .map_err(|_| Status::ParameterOutOfRange)?;
        let parameters = Parameters { count, data: &data };
        let command = Command {
            handle: 0,
            target,
            method,
            parameters,
        };
        let ticket = self.device.queue(target);
        self.device
            .execute_in_turn(&self.controller, &command, ticket, clock)
            .await
            .map(drop)
    }
}

impl Drop for LocalController {
    fn drop(&mut self) {
        self.device.close_session(self.controller.session);
    }
}

#[derive(Debug, Default)]
struct Watch {
    objects: RefCell<BTreeSet<ONo>>,
    changed: Signal,
}

/// Those who watch a device's objects.
#[derive(Debug, Default)]
pub(crate) struct Watches(RefCell<Vec<Rc<Watch>>>);

impl Watches {
    /// Tells whoever watches an object that it has changed. Levels change often, so this costs
    /// little for an object that nobody watches.
    pub(crate) fn mark(&self, ono: ONo) {
        for watch in self.0.borrow().iter() {
            if watch.objects.borrow().contains(&ono) {
                watch.changed.set();
            }
        }
    }
}

/// Notices when any of some objects changes.
#[derive(Debug)]
pub(crate) struct Changes {
    device: Rc<Inner>,
    watch: Rc<Watch>,
}

impl Changes {
    /// Watches nothing yet.
    pub(crate) fn new(device: &Device) -> Self {
        let watch = Rc::new(Watch::default());
        device.0.watches.0.borrow_mut().push(watch.clone());
        Self {
            device: device.0.clone(),
            watch,
        }
    }

    pub(crate) fn watch(&self, objects: BTreeSet<ONo>) {
        *self.watch.objects.borrow_mut() = objects;
    }

    /// Has whoever waits look, as if something had changed.
    pub(crate) fn mark(&self) {
        self.watch.changed.set();
    }

    /// Waits for a change, or returns at once if there has been one since this last returned.
    pub(crate) async fn wait(&self) {
        self.watch.changed.wait().await;
    }
}

impl Drop for Changes {
    fn drop(&mut self) {
        let mut watches = self.device.watches.0.borrow_mut();
        watches.retain(|watch| !Rc::ptr_eq(watch, &self.watch));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::future::pending;
    use core::time::Duration;
    use futures_util::FutureExt;

    struct Stopped;

    impl Clock for Stopped {
        fn now(&self) -> Duration {
            Duration::ZERO
        }

        async fn sleep(&self, _: Duration) {
            pending().await
        }
    }

    #[test]
    fn a_lock_is_given_up_with_its_controller() {
        let device = Device::new();
        let root = device.root().root().ono();
        let lock = |controller: &LocalController| {
            let lock = MethodID::new(1, 6);
            let locked = controller.call(root, lock, 0, &(), &Stopped);
            locked.now_or_never().unwrap()
        };
        let one = LocalController::open(&device, Rc::new(()));
        let two = LocalController::open(&device, Rc::new(()));
        assert_eq!(lock(&one), Ok(()));
        assert_eq!(lock(&two), Err(Status::Locked));
        drop(one);
        assert_eq!(lock(&two), Ok(()));
    }

    #[test]
    fn only_what_is_watched_is_seen_to_change() {
        let device = Device::new();
        let changes = Changes::new(&device);
        let has_changed = || changes.wait().now_or_never().is_some();
        changes.watch([7].into());
        device.0.watches.mark(8);
        assert!(!has_changed());
        device.0.watches.mark(7);
        assert!(has_changed() && !has_changed());
    }
}
