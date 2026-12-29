//! Zephyr's sockets, clock and heap, and an executor that sleeps in `zsock_poll`.
//!
//! It is all on one thread: a future may wait for a socket or a time, but not for another
//! thread or an interrupt, which would need an eventfd among the sockets to wake it.
//!
//! `port.c` is the other half of this. It calls `ferroca_main`, which is the application's.

#![no_std]

extern crate alloc;

mod controls;

pub use controls::{Board, Controls};

use alloc::{collections::BTreeMap, ffi::CString, string::String, sync::Arc, task::Wake, vec::Vec};
use core::alloc::{GlobalAlloc, Layout};
use core::cell::{Cell, RefCell};
use core::ffi::c_char;
use core::fmt::{self, Write as _};
use core::future::{Future, poll_fn};
use core::pin::pin;
use core::sync::atomic::{AtomicBool, Ordering};
use core::task::{Context, Poll, Waker};
use core::time::Duration;
use ferroca::{Clock, Datagrams, Device, net};

const POLLIN: i16 = 1;
const POLLOUT: i16 = 4;
const EAGAIN: i32 = 11;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Address {
    ip: u32,
    port: u16,
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

unsafe extern "C" {
    fn port_alloc(size: usize, align: usize) -> *mut u8;
    fn port_free(memory: *mut u8);
    fn port_print(text: *const u8, len: usize);
    fn port_panic() -> !;
    fn port_uptime_ms() -> i64;
    fn port_bind(stream: bool, port: u16) -> i32;
    fn port_accept(fd: i32) -> i32;
    fn port_recv(fd: i32, buffer: *mut u8, len: usize, from: *mut Address) -> i32;
    fn port_send(fd: i32, data: *const u8, len: usize, to: *const Address) -> i32;
    fn port_poll(fds: *mut PollFd, count: i32, timeout_ms: i32) -> i32;
    fn port_close(fd: i32);
    fn port_get_mac(mac: *mut u8);
    fn port_advertise(name: *const c_char, text: *const u8, size: usize, port: u16) -> i32;
}

/// The Ethernet address of the network's first interface.
pub fn mac_address() -> [u8; 6] {
    let mut mac = [0; 6];
    // SAFETY: that is as many bytes as C writes
    unsafe { port_get_mac(mac.as_mut_ptr()) };
    mac
}

/// What the device is to be called: `FERROCA_NAME`, if that was set when this was built.
pub fn given_name() -> Option<String> {
    option_env!("FERROCA_NAME").map(Into::into)
}

/// Has controllers find the device by mDNS, from now on and by the name it has now. Call this
/// once, when it also has its model's GUID and its serial number.
pub fn advertise(device: &Device, port: u16) -> Result<(), Error> {
    const EINVAL: i32 = 22;
    let name = CString::new(net::service_name(device)).map_err(|_| Error(EINVAL))?;
    let mut text = Vec::new();
    for (key, value) in net::service_records(device) {
        let size = u8::try_from(key.len() + 1 + value.len()).map_err(|_| Error(EINVAL))?;
        text.push(size);
        text.extend_from_slice(key.as_bytes());
        text.push(b'=');
        text.extend_from_slice(value.as_bytes());
    }
    let text = text.leak();
    // SAFETY: neither is ever freed
    check(unsafe { port_advertise(name.into_raw(), text.as_ptr(), text.len(), port) }).map(drop)
}

struct Heap;

// SAFETY: `aligned_alloc` and `free` are what is asked for, and return null on failure
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe { port_alloc(layout.size(), layout.align().max(size_of::<usize>())) }
    }

    unsafe fn dealloc(&self, memory: *mut u8, _: Layout) {
        unsafe { port_free(memory) }
    }
}

#[global_allocator]
static HEAP: Heap = Heap;

pub struct Console;

impl fmt::Write for Console {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        // SAFETY: C is given the length, and does not keep the pointer
        unsafe { port_print(text.as_ptr(), text.len()) };
        Ok(())
    }
}

#[macro_export]
macro_rules! println {
    ($($argument:tt)*) => {{
        use core::fmt::Write as _;
        let _ = writeln!($crate::Console, $($argument)*);
    }};
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    let _ = writeln!(Console, "{info}");
    unsafe { port_panic() }
}

/// An error number of Zephyr's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error(pub i32);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "errno {}", self.0)
    }
}

impl core::error::Error for Error {}

impl embedded_io_async::Error for Error {
    fn kind(&self) -> embedded_io_async::ErrorKind {
        embedded_io_async::ErrorKind::Other
    }
}

fn check(result: i32) -> Result<usize, Error> {
    usize::try_from(result).map_err(|_| Error(-result))
}

/// Something a future is waiting for.
struct Wait {
    socket: Option<(i32, i16)>,
    deadline: Option<Duration>,
    waker: Waker,
}

/// What every future is waiting for. A reference is the clock and opens sockets.
#[derive(Default)]
pub struct Reactor {
    waits: RefCell<BTreeMap<u32, Wait>>,
    next: Cell<u32>,
}

/// Forgets what a future was waiting for when it is dropped.
struct Registration<'a>(&'a Reactor, u32);

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        self.0.waits.borrow_mut().remove(&self.1);
    }
}

struct Flag(AtomicBool);

impl Wake for Flag {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::Release);
    }
}

impl Reactor {
    async fn wait(&self, socket: Option<(i32, i16)>, deadline: Option<Duration>) {
        let id = self.next.get();
        self.next.set(id.wrapping_add(1));
        let _registration = Registration(self, id);
        let mut is_registered = false;
        // the reactor takes away what has happened
        poll_fn(|context: &mut Context<'_>| {
            let mut waits = self.waits.borrow_mut();
            if is_registered && !waits.contains_key(&id) {
                return Poll::Ready(());
            }
            is_registered = true;
            waits.insert(
                id,
                Wait {
                    socket,
                    deadline,
                    waker: context.waker().clone(),
                },
            );
            Poll::Pending
        })
        .await;
    }

    /// Runs a future to its end, sleeping whenever it waits.
    pub fn block_on<F: Future>(&self, future: F) -> F::Output {
        let mut future = pin!(future);
        let flag = Arc::new(Flag(AtomicBool::new(true)));
        let waker = Waker::from(flag.clone());
        loop {
            if flag.0.swap(false, Ordering::Acquire) {
                if let Poll::Ready(output) = future.as_mut().poll(&mut Context::from_waker(&waker))
                {
                    return output;
                }
            } else {
                self.sleep_until_something();
            }
        }
    }

    fn sleep_until_something(&self) {
        let (mut ids, mut fds, mut deadline) = (Vec::new(), Vec::new(), None::<Duration>);
        for (id, wait) in &*self.waits.borrow() {
            if let Some((fd, events)) = wait.socket {
                ids.push(*id);
                fds.push(PollFd {
                    fd,
                    events,
                    revents: 0,
                });
            }
            deadline = deadline.into_iter().chain(wait.deadline).min();
        }
        let timeout = deadline.map_or(-1, |deadline| {
            // rounded up, or it would spin for the last of the time
            let left = deadline
                .saturating_sub(self.now())
                .as_micros()
                .div_ceil(1000);
            i32::try_from(left).unwrap_or(i32::MAX)
        });
        // SAFETY: there are `fds.len()` of them, and C does not keep the pointer
        let polled = unsafe { port_poll(fds.as_mut_ptr(), fds.len() as i32, timeout) };
        assert!(polled >= 0, "poll failed: errno {}", -polled);
        let now = self.now();
        let ready = ids
            .iter()
            .zip(&fds)
            .filter(|(_, fd)| fd.revents != 0)
            .map(|(id, _)| *id);
        let mut done: Vec<u32> = ready.collect();
        let is_due = |wait: &Wait| wait.deadline.is_some_and(|deadline| deadline <= now);
        done.extend(
            self.waits
                .borrow()
                .iter()
                .filter(|(_, wait)| is_due(wait))
                .map(|(id, _)| *id),
        );
        for id in done {
            let wait = self.waits.borrow_mut().remove(&id);
            if let Some(wait) = wait {
                wait.waker.wake();
            }
        }
    }

    /// Calls `attempt`, again each time `events` has happened, until it need not wait.
    async fn retry(
        &self,
        fd: i32,
        events: i16,
        mut attempt: impl FnMut() -> i32,
    ) -> Result<usize, Error> {
        loop {
            match check(attempt()) {
                Err(Error(EAGAIN)) => self.wait(Some((fd, events)), None).await,
                result => return result,
            }
        }
    }
}

impl Clock for Reactor {
    fn now(&self) -> Duration {
        Duration::from_millis(unsafe { port_uptime_ms() }.unsigned_abs())
    }

    async fn sleep(&self, duration: Duration) {
        self.wait(None, Some(self.now() + duration)).await;
    }
}

/// A socket, closed when dropped. `&Socket` is what reads and writes.
pub struct Socket<'a> {
    fd: i32,
    reactor: &'a Reactor,
}

impl Drop for Socket<'_> {
    fn drop(&mut self) {
        unsafe { port_close(self.fd) }
    }
}

impl<'a> Socket<'a> {
    /// Takes over a socket that C has opened, or its negated errno.
    pub fn from_fd(reactor: &'a Reactor, fd: i32) -> Result<Self, Error> {
        check(fd).map(|_| Self { fd, reactor })
    }

    /// Makes a call of the application's own that reads from the socket, again whenever there
    /// is more if it returns a negated `EAGAIN`.
    pub async fn retry_read(&self, attempt: impl FnMut() -> i32) -> Result<usize, Error> {
        self.reactor.retry(self.fd, POLLIN, attempt).await
    }

    pub fn listen(reactor: &'a Reactor, port: u16) -> Result<Self, Error> {
        Self::from_fd(reactor, unsafe { port_bind(true, port) })
    }

    pub fn datagram(reactor: &'a Reactor, port: u16) -> Result<Self, Error> {
        Self::from_fd(reactor, unsafe { port_bind(false, port) })
    }

    pub async fn accept(&self) -> Result<Self, Error> {
        let fd = self
            .reactor
            .retry(self.fd, POLLIN, || unsafe { port_accept(self.fd) })
            .await?;
        Ok(Self {
            fd: fd as i32,
            reactor: self.reactor,
        })
    }

    async fn receive(&self, buffer: &mut [u8], from: *mut Address) -> Result<usize, Error> {
        // SAFETY: the buffer is as long as is said, and `from` null or valid
        let receive = || unsafe { port_recv(self.fd, buffer.as_mut_ptr(), buffer.len(), from) };
        self.reactor.retry(self.fd, POLLIN, receive).await
    }

    async fn send(&self, data: &[u8], to: *const Address) -> Result<usize, Error> {
        // SAFETY: as for `receive`
        let send = || unsafe { port_send(self.fd, data.as_ptr(), data.len(), to) };
        self.reactor.retry(self.fd, POLLOUT, send).await
    }
}

impl embedded_io_async::ErrorType for &Socket<'_> {
    type Error = Error;
}

impl embedded_io_async::Read for &Socket<'_> {
    async fn read(&mut self, buffer: &mut [u8]) -> Result<usize, Error> {
        self.receive(buffer, core::ptr::null_mut()).await
    }
}

impl embedded_io_async::Write for &Socket<'_> {
    async fn write(&mut self, data: &[u8]) -> Result<usize, Error> {
        self.send(data, core::ptr::null()).await
    }

    async fn flush(&mut self) -> Result<(), Error> {
        Ok(())
    }
}

impl Datagrams for Socket<'_> {
    type Address = Address;
    type Error = Error;

    async fn receive(&self, buffer: &mut [u8]) -> Result<(usize, Address), Error> {
        let mut from = Address::default();
        let len = Socket::receive(self, buffer, &mut from).await?;
        Ok((len, from))
    }

    async fn send(&self, data: &[u8], to: &Address) -> Result<(), Error> {
        Socket::send(self, data, to).await.map(drop)
    }
}
