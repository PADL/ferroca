//! Serving one controller, whatever it is connected by.

use crate::access::Controller;
use crate::device::{Device, Inner, Outbox};
use crate::sync::{Signal, Ticket};
use crate::types::Status;
use crate::wire::{
    Command, HEADER_LEN, Incoming, Outgoing, WireError, encode_keep_alive, encode_pdu,
    encode_response, pdu_len,
};
use crate::{Reply, wire::Parameters};
use alloc::{collections::BTreeMap, collections::VecDeque, rc::Rc, vec::Vec};
use core::any::Any;
use core::cell::{Cell, RefCell};
use core::convert::Infallible;
use core::fmt;
use core::pin::pin;
use core::time::Duration;
use embedded_io_async::{Read, Write};
use futures_util::future::{Either, LocalBoxFuture, pending, select};
use futures_util::stream::{FuturesUnordered, StreamExt};

/// What tells the time to a session.
pub trait Clock {
    /// The time since any fixed moment.
    fn now(&self) -> Duration;

    async fn sleep(&self, duration: Duration);
}

/// Why a controller was let go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServeError<E> {
    /// The transport failed.
    Io(E),
    /// The controller sent something that is not OCP.1.
    Malformed(WireError),
    /// The controller stopped sending keep-alives, or reading what it was sent.
    Unresponsive,
}

impl<E: fmt::Debug> fmt::Display for ServeError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "transport failed: {error:?}"),
            Self::Malformed(error) => write!(f, "malformed PDU: {error}"),
            Self::Unresponsive => f.write_str("controller unresponsive"),
        }
    }
}

impl<E: fmt::Debug> core::error::Error for ServeError<E> {}

/// Where a controller's PDUs come from. Dropping a `next` that is not done must lose nothing.
trait Source {
    type Error;
    /// The next whole PDU, or `None` once the controller has gone.
    async fn next(&mut self) -> Result<Option<Vec<u8>>, ServeError<Self::Error>>;
}

trait Sink {
    type Error;
    async fn send(&mut self, pdu: &[u8]) -> Result<(), Self::Error>;
}

/// Splits a stream into PDUs.
struct StreamSource<R> {
    reader: R,
    received: Vec<u8>,
    max_pdu_len: usize,
}

impl<R: Read> Source for StreamSource<R> {
    type Error = R::Error;

    async fn next(&mut self) -> Result<Option<Vec<u8>>, ServeError<R::Error>> {
        loop {
            if let Some(len) = pdu_len(&self.received).map_err(ServeError::Malformed)? {
                if len > self.max_pdu_len {
                    return Err(ServeError::Malformed(WireError::TooLong));
                }
                if self.received.len() >= len {
                    let rest = self.received.split_off(len);
                    return Ok(Some(core::mem::replace(&mut self.received, rest)));
                }
            }
            let mut chunk = [0; 512];
            match self.reader.read(&mut chunk).await.map_err(ServeError::Io)? {
                0 if self.received.is_empty() => return Ok(None),
                0 => return Err(ServeError::Malformed(WireError::Truncated)),
                count => self.received.extend_from_slice(&chunk[..count]),
            }
        }
    }
}

struct StreamSink<W>(W);

impl<W: Write> Sink for StreamSink<W> {
    type Error = W::Error;

    async fn send(&mut self, pdu: &[u8]) -> Result<(), W::Error> {
        self.0.write_all(pdu).await?;
        self.0.flush().await
    }
}

/// Lets go of the controller's locks and subscriptions however its session ends.
struct Session {
    controller: Controller,
    outbox: Rc<Outbox>,
    device: Rc<Inner>,
    heartbeat: Cell<Duration>,
    heartbeat_changed: Signal,
    last_received: Cell<Duration>,
    last_sent: Cell<Duration>,
    /// Set while as many commands are being carried out as may be, when the controller's
    /// keep-alives are left unread and it must not be thought gone.
    is_busy: Cell<bool>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}

impl Session {
    fn open(device: &Device, identity: impl Any, clock: &impl Clock, max_pdu_len: usize) -> Self {
        let (session, outbox) = device.0.open_session(max_pdu_len);
        Self {
            controller: Controller {
                session,
                identity: Rc::new(identity),
            },
            outbox,
            device: device.0.clone(),
            heartbeat: Cell::default(),
            heartbeat_changed: Signal::default(),
            last_received: Cell::new(clock.now()),
            last_sent: Cell::new(clock.now()),
            is_busy: Cell::default(),
        }
    }

    fn close(&self) {
        self.outbox.close();
        self.device.close_session(self.controller.session);
    }

    fn send(&self, pdu: Vec<u8>, clock: &impl Clock) {
        self.last_sent.set(clock.now());
        self.outbox.push(pdu, self.device.config.max_backlog);
    }

    /// Serves the controller until it goes. Its commands are then finished, each
    /// taking no longer than any may.
    async fn run<S: Source, K: Sink<Error = S::Error>>(
        &self,
        mut source: S,
        sink: K,
        clock: &impl Clock,
        is_datagram: bool,
    ) -> Result<(), ServeError<S::Error>> {
        let failure = RefCell::new(None);
        let fail = |error| {
            failure.replace(Some(error));
            self.outbox.close();
        };
        // only reading ends the session: either of these failing has it stop
        let write = pin!(async {
            if let Err(error) = self.write(sink).await {
                fail(ServeError::Io(error));
            }
            pending::<Infallible>().await
        });
        let watch = pin!(async {
            self.watch(clock).await;
            fail(ServeError::Unresponsive);
            pending::<Infallible>().await
        });
        let count = pin!(self.device.keep_time(clock));
        let read = pin!(self.read(&mut source, clock, is_datagram));
        let others = select(write, select(watch, count));
        match select(read, others).await {
            Either::Left((result, _)) => failure.take().map_or(result, Err),
            Either::Right((
                Either::Left((never, _))
                | Either::Right((Either::Left((never, _)) | Either::Right((never, _)), _)),
                _,
            )) => match never {},
        }
    }

    async fn write<K: Sink>(&self, mut sink: K) -> Result<(), K::Error> {
        loop {
            match self.outbox.pop() {
                Some(pdu) => sink.send(&pdu).await?,
                None => self.outbox.ready.wait().await,
            }
        }
    }

    /// Sends keep-alives when nothing else has been sent. Returns once the controller has
    /// sent nothing for three heartbeats.
    async fn watch(&self, clock: &impl Clock) {
        loop {
            let heartbeat = self.heartbeat.get();
            if heartbeat.is_zero() {
                self.heartbeat_changed.wait().await;
                continue;
            }
            let now = clock.now();
            if self.is_busy.get() {
                self.last_received.set(now);
            }
            let expiry = self.last_received.get() + heartbeat * 3;
            if now >= expiry {
                return;
            }
            if now >= self.last_sent.get() + heartbeat
                && let Ok(pdu) = encode_keep_alive(heartbeat)
            {
                self.send(pdu, clock);
            }
            let wake = expiry
                .min(self.last_sent.get() + heartbeat)
                .saturating_sub(now);
            select(pin!(clock.sleep(wake)), pin!(self.heartbeat_changed.wait())).await;
        }
    }

    async fn read<S: Source>(
        &self,
        source: &mut S,
        clock: &impl Clock,
        is_datagram: bool,
    ) -> Result<(), ServeError<S::Error>> {
        let mut running = FuturesUnordered::new();
        let result = loop {
            // closed by a failure, or else for having too much unread
            if self.outbox.closed.get() {
                break Err(ServeError::Unresponsive);
            }
            let is_full = running.len() >= self.device.config.max_concurrent_pdus;
            self.is_busy.set(is_full);
            let next = pin!(async {
                if is_full {
                    pending().await
                } else {
                    source.next().await
                }
            });
            let finished = pin!(async {
                if running.next().await.is_none() {
                    pending().await
                }
            });
            let closing = pin!(self.outbox.closing.wait());
            let received = match select(next, select(finished, closing)).await {
                Either::Left((received, _)) => received,
                Either::Right(_) => continue,
            };
            let pdu = match received {
                Ok(Some(pdu)) => pdu,
                Ok(None) => break Ok(()),
                Err(error) => break Err(error),
            };
            self.last_received.set(clock.now());
            match self.accept(&pdu, is_datagram) {
                Ok(Some(tickets)) => running.push(self.carry_out(pdu, tickets, clock)),
                Ok(None) => {}
                Err(error) => break Err(ServeError::Malformed(error)),
            }
        };
        // before the commands are finished: others need not wait for them to have its locks
        self.close();
        while running.next().await.is_some() {}
        result
    }

    /// Heeds a keep-alive, or takes a place in the queue for each command.
    fn accept(
        &self,
        pdu: &[u8],
        is_datagram: bool,
    ) -> Result<Option<Vec<Option<Ticket>>>, WireError> {
        match Incoming::decode(pdu)? {
            Incoming::Commands { commands, .. } => Ok(Some(
                commands
                    .iter()
                    .map(|command| self.device.queue(command.target))
                    .collect(),
            )),
            Incoming::KeepAlive(heartbeat) => {
                let max = self.device.config.max_heartbeat;
                // zero is none, but a controller with no connection to close has to be
                // expired some time
                let heartbeat = if heartbeat.is_zero() && is_datagram {
                    max
                } else {
                    heartbeat.min(max)
                };
                if self.heartbeat.replace(heartbeat) != heartbeat {
                    self.heartbeat_changed.set();
                }
                Ok(None)
            }
            Incoming::Other => Ok(None),
        }
    }

    /// Carries out a PDU's commands one after another, and answers them all together, or in as
    /// few PDUs as can be sent.
    async fn carry_out(&self, pdu: Vec<u8>, tickets: Vec<Option<Ticket>>, clock: &impl Clock) {
        let Ok(Incoming::Commands {
            commands,
            response_required,
        }) = Incoming::decode(&pdu)
        else {
            return;
        };
        let respond = |responses: &[Vec<u8>]| {
            if response_required
                && !responses.is_empty()
                && let Ok(pdu) = encode_pdu(Outgoing::Response, responses)
            {
                self.send(pdu, clock);
            }
        };
        let max_len = self.outbox.max_pdu_len - HEADER_LEN;
        let mut responses = Vec::with_capacity(commands.len());
        let mut len = 0;
        for (command, ticket) in commands.iter().zip(tickets) {
            let result = self
                .device
                .execute_in_turn(&self.controller, command, ticket, clock)
                .await;
            let (status, reply) = match result {
                Ok(reply) => (Status::OK, reply),
                Err(status) => (status, Reply::default()),
            };
            let parameters = Parameters {
                count: reply.count,
                data: &reply.data,
            };
            let mut response = encode_response(command.handle, status, parameters);
            if !matches!(&response, Ok(response) if response.len() <= max_len) {
                let status = Status::BufferOverflow;
                response = encode_response(command.handle, status, Parameters::default());
            }
            let Ok(response) = response else {
                continue;
            };
            if len + response.len() > max_len {
                respond(&responses);
                responses.clear();
                len = 0;
            }
            len += response.len();
            responses.push(response);
        }
        respond(&responses);
    }
}

impl Inner {
    /// Carries out a command once it has its turn, in no more time than a command may take.
    pub(crate) async fn execute_in_turn(
        self: &Rc<Self>,
        controller: &Controller,
        command: &Command<'_>,
        ticket: Option<Ticket>,
        clock: &impl Clock,
    ) -> Result<Reply, Status> {
        // the wait for others is no part of the time that it may take
        if let Some(ticket) = &ticket {
            ticket.turn().await;
        }
        let execute = pin!(self.execute(controller, command));
        match select(execute, pin!(clock.sleep(self.config.command_timeout))).await {
            Either::Left((result, _)) => result,
            // `Timeout` is only for methods that take one
            Either::Right(_) => Err(Status::DeviceError),
        }
    }
}

impl Device {
    /// Serves a controller connected by a stream until it goes, or is let go. Dropping this
    /// lets it go at once, along with any commands of its that are being carried out.
    pub async fn serve<R, W>(
        &self,
        reader: R,
        writer: W,
        clock: &impl Clock,
    ) -> Result<(), ServeError<R::Error>>
    where
        R: Read,
        W: Write<Error = R::Error>,
    {
        self.serve_controller((), reader, writer, clock).await
    }

    /// Serves a controller as [`serve`](Self::serve) does. Who it is, in whatever type the device
    /// tells them apart by, is for [`on_access`](Self::on_access) to go by.
    pub async fn serve_controller<R, W>(
        &self,
        identity: impl Any,
        reader: R,
        writer: W,
        clock: &impl Clock,
    ) -> Result<(), ServeError<R::Error>>
    where
        R: Read,
        W: Write<Error = R::Error>,
    {
        let source = StreamSource {
            reader,
            received: Vec::new(),
            max_pdu_len: self.0.config.max_pdu_len,
        };
        Session::open(self, identity, clock, usize::MAX)
            .run(source, StreamSink(writer), clock, false)
            .await
    }

    /// Serves controllers that send datagrams, until the socket fails.
    pub async fn serve_datagrams<D: Datagrams>(
        &self,
        socket: &D,
        clock: &impl Clock,
    ) -> Result<(), D::Error> {
        let config = &self.0.config;
        let mut peers: BTreeMap<D::Address, Rc<Inbox>> = BTreeMap::new();
        let mut sessions: FuturesUnordered<LocalBoxFuture<'_, D::Address>> =
            FuturesUnordered::new();
        let mut buffer = alloc::vec![0; config.max_pdu_len.min(usize::from(u16::MAX))];
        loop {
            let finished = async {
                match sessions.next().await {
                    Some(address) => address,
                    None => pending().await,
                }
            };
            let received = match select(pin!(socket.receive(&mut buffer)), pin!(finished)).await {
                Either::Left((received, _)) => received?,
                Either::Right((gone, _)) => {
                    peers.remove(&gone);
                    continue;
                }
            };
            let (len, address) = received;
            let data = &buffer[..len];
            // whatever else is sent from an address not yet known is to be ignored
            let is_keep_alive = matches!(Incoming::decode(data), Ok(Incoming::KeepAlive(_)));
            let is_known = peers.contains_key(&address);
            if !is_known && (!is_keep_alive || peers.len() >= config.max_datagram_controllers) {
                continue;
            }
            let inbox = peers.entry(address.clone()).or_default().clone();
            inbox.push(data, config.max_backlog);
            if !is_known {
                sessions.push(alloc::boxed::Box::pin(async move {
                    let session = Session::open(self, address.clone(), clock, D::MAX_LEN);
                    // why it ended concerns nobody: there is no connection to close
                    let _ = session
                        .run(
                            DatagramSource::<D>(inbox, core::marker::PhantomData),
                            DatagramSink(socket, &address),
                            clock,
                            true,
                        )
                        .await;
                    address.clone()
                }));
            }
        }
    }
}

/// What a UDP datagram holds over IPv4, whose length counts both headers.
const MAX_UDP_LEN: usize = 65_535 - 20 - 8;

/// A socket that carries a PDU, or several, to a datagram.
pub trait Datagrams {
    type Address: Clone + Ord + 'static;
    type Error;

    /// The most that `send` can take. A longer answer is refused, and a longer event is lost.
    const MAX_LEN: usize = MAX_UDP_LEN;

    /// Receives a datagram: its length and who sent it. Dropping this must lose nothing.
    async fn receive(&self, buffer: &mut [u8]) -> Result<(usize, Self::Address), Self::Error>;

    async fn send(&self, data: &[u8], to: &Self::Address) -> Result<(), Self::Error>;
}

/// What has come from one address and is yet to be read.
#[derive(Default)]
struct Inbox {
    datagrams: RefCell<VecDeque<Vec<u8>>>,
    ready: Signal,
}

impl Inbox {
    fn push(&self, data: &[u8], max_backlog: usize) {
        let mut datagrams = self.datagrams.borrow_mut();
        // a datagram may be lost anywhere; better here than all of memory
        if datagrams.iter().map(Vec::len).sum::<usize>() + data.len() <= max_backlog {
            datagrams.push_back(data.into());
            self.ready.set();
        }
    }
}

struct DatagramSource<D>(Rc<Inbox>, core::marker::PhantomData<D>);

impl<D: Datagrams> Source for DatagramSource<D> {
    type Error = D::Error;

    async fn next(&mut self) -> Result<Option<Vec<u8>>, ServeError<D::Error>> {
        loop {
            let datagram = self.0.datagrams.borrow_mut().pop_front();
            let Some(mut datagram) = datagram else {
                self.0.ready.wait().await;
                continue;
            };
            // one malformed datagram says nothing of the next, so it is only dropped
            let Ok(Some(len)) = pdu_len(&datagram) else {
                continue;
            };
            if datagram.len() > len {
                self.0
                    .datagrams
                    .borrow_mut()
                    .push_front(datagram.split_off(len));
            }
            if Incoming::decode(&datagram).is_ok() {
                return Ok(Some(datagram));
            }
        }
    }
}

struct DatagramSink<'a, D: Datagrams>(&'a D, &'a D::Address);

impl<D: Datagrams> Sink for DatagramSink<'_, D> {
    type Error = D::Error;

    async fn send(&mut self, pdu: &[u8]) -> Result<(), D::Error> {
        self.0.send(pdu, self.1).await
    }
}
