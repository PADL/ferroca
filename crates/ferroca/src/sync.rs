//! What tasks on one thread wait on.

use crate::Clock;
use alloc::{collections::VecDeque, rc::Rc};
use core::cell::{Cell, RefCell};
use core::future::poll_fn;
use core::pin::pin;
use core::task::{Poll, Waker};
use core::time::Duration;
use futures_util::future::{Either, select};

/// What `future` returns, unless it takes too long.
pub async fn within<T>(
    limit: Duration,
    clock: &impl Clock,
    future: impl Future<Output = T>,
) -> Option<T> {
    match select(pin!(future), pin!(clock.sleep(limit))).await {
        Either::Left((result, _)) => Some(result),
        Either::Right(_) => None,
    }
}

/// Wakes one waiter. Set while nobody waits, it is seen by the next who does.
#[derive(Debug, Default)]
pub struct Signal {
    set: Cell<bool>,
    waiter: RefCell<Option<Waker>>,
}

impl Signal {
    pub fn set(&self) {
        self.set.set(true);
        if let Some(waiter) = self.waiter.take() {
            waiter.wake();
        }
    }

    pub async fn wait(&self) {
        poll_fn(|context| {
            if self.set.take() {
                return Poll::Ready(());
            }
            self.waiter.replace(Some(context.waker().clone()));
            Poll::Pending
        })
        .await;
    }
}

/// The commands waiting for an object, which are carried out in the order they came.
#[derive(Debug, Default)]
pub struct Queue {
    next: Cell<u64>,
    waiting: RefCell<VecDeque<(u64, Option<Waker>)>>,
}

/// A place in a queue, given up when dropped.
#[derive(Debug)]
pub struct Ticket {
    queue: Rc<Queue>,
    number: u64,
}

impl Queue {
    pub fn join(self: &Rc<Self>) -> Ticket {
        let number = self.next.get();
        self.next.set(number + 1);
        self.waiting.borrow_mut().push_back((number, None));
        Ticket {
            queue: self.clone(),
            number,
        }
    }
}

/// Where a ticket is in a queue, whose numbers only ever go up.
fn place(waiting: &VecDeque<(u64, Option<Waker>)>, number: u64) -> Option<usize> {
    waiting.binary_search_by_key(&number, |place| place.0).ok()
}

impl Ticket {
    /// Waits for everyone ahead to be done.
    pub async fn turn(&self) {
        poll_fn(|context| {
            let mut waiting = self.queue.waiting.borrow_mut();
            if waiting.front().is_none_or(|first| first.0 == self.number) {
                return Poll::Ready(());
            }
            if let Some(place) = place(&waiting, self.number) {
                waiting[place].1 = Some(context.waker().clone());
            }
            Poll::Pending
        })
        .await;
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut waiting = self.queue.waiting.borrow_mut();
        if let Some(place) = place(&waiting, self.number) {
            waiting.remove(place);
        }
        if let Some(waker) = waiting.front_mut().and_then(|first| first.1.take()) {
            waker.wake();
        }
    }
}
