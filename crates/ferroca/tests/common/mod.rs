//! A controller for the tests, over an in-memory stream with tokio's paused clock.
#![allow(dead_code)] // each test file has its own copy, and uses some of it

use embedded_io_adapters::tokio_1::FromTokio;
use ferroca::net::tokio::TokioClock;
use ferroca::types::*;
use ferroca::wire::{Command, *};
use ferroca::{Device, ServeError, Status};
use std::any::Any;
use std::future::Future;
use std::io::ErrorKind;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, split};
use tokio::task::{JoinHandle, LocalSet, spawn_local};
use tokio::time::timeout;

pub type Served = JoinHandle<Result<(), ServeError<ErrorKind>>>;

pub struct Controller {
    pub stream: DuplexStream,
    pub served: Served,
}

/// Takes a message out of a PDU, without its size.
pub fn message(pdu: &[u8]) -> &[u8] {
    &pdu[14..]
}

impl Controller {
    pub fn connect(device: &Device) -> Self {
        Self::with_buffer(device, 1 << 16)
    }

    pub fn with_buffer(device: &Device, len: usize) -> Self {
        Self::identified(device, len, ())
    }

    pub fn identified(device: &Device, len: usize, identity: impl Any) -> Self {
        let (stream, theirs) = tokio::io::duplex(len);
        let device = device.clone();
        let served = spawn_local(async move {
            let (reader, writer) = split(theirs);
            device
                .serve_controller(
                    identity,
                    FromTokio::new(reader),
                    FromTokio::new(writer),
                    &TokioClock::default(),
                )
                .await
                .map_err(|error| match error {
                    ServeError::Io(error) => ServeError::Io(error.kind()),
                    ServeError::Malformed(error) => ServeError::Malformed(error),
                    ServeError::Unresponsive => ServeError::Unresponsive,
                })
        });
        Self { stream, served }
    }

    pub async fn send(
        &mut self,
        handle: u32,
        target: ONo,
        method: (u16, u16),
        count: u8,
        parameters: impl Encode,
    ) {
        let data = parameters.to_bytes().unwrap();
        let method = MethodID::new(method.0, method.1);
        let command = Command {
            handle,
            target,
            method,
            parameters: Parameters { count, data: &data },
        };
        self.stream
            .write_all(&command.to_pdu(true).unwrap())
            .await
            .unwrap();
    }

    /// The next PDU's type and the whole of it.
    pub async fn receive(&mut self) -> (u8, Vec<u8>) {
        let mut pdu = vec![0; HEADER_LEN];
        self.stream.read_exact(&mut pdu).await.unwrap();
        let len = pdu_len(&pdu).unwrap().unwrap();
        pdu.resize(len, 0);
        self.stream
            .read_exact(&mut pdu[HEADER_LEN..])
            .await
            .unwrap();
        (pdu[7], pdu)
    }

    /// The next response: its handle, status, count and parameters.
    pub async fn response(&mut self) -> (u32, Status, u8, Vec<u8>) {
        let (kind, pdu) = self.receive().await;
        assert_eq!(kind, 3, "not a response: {pdu:?}");
        let mut reader = Reader::new(message(&pdu));
        let (handle, status, count) = Decode::decode(&mut reader).unwrap();
        (handle, status, count, reader.rest().to_vec())
    }

    pub async fn call<R: Decode>(
        &mut self,
        target: ONo,
        method: (u16, u16),
        count: u8,
        p: impl Encode,
    ) -> Result<R, Status> {
        self.send(7, target, method, count, p).await;
        let (handle, status, _, data) = self.response().await;
        assert_eq!(handle, 7);
        if status == Status::OK {
            Ok(R::from_bytes(&data).unwrap())
        } else {
            Err(status)
        }
    }

    pub async fn subscribe(&mut self, emitter_ono: ONo) {
        let event = Event {
            emitter_ono,
            event_id: EventID::new(1, 1),
        };
        let parameters = (event, NotificationDeliveryMode::Normal, Vec::<u8>::new());
        self.call::<()>(4, (3, 8), 3, parameters).await.unwrap();
    }

    /// The next property change: whose, and its data.
    pub async fn change<T: Decode>(&mut self) -> (ONo, T, PropertyChangeType) {
        let (kind, pdu) = self.receive().await;
        assert_eq!(kind, 5, "not a notification: {pdu:?}");
        type Notification<T> = (Event, u8, PropertyID, T, PropertyChangeType);
        let (event, _, _, value, change) = Notification::<T>::from_bytes(message(&pdu)).unwrap();
        (event.emitter_ono, value, change)
    }

    pub async fn is_quiet(&mut self) -> bool {
        timeout(Duration::from_millis(100), self.stream.read_u8())
            .await
            .is_err()
    }
}

/// Runs a test on one thread, with a clock that jumps when all are asleep.
pub fn run(test: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    LocalSet::new().block_on(&runtime, test);
}
