//! TCP, UDP and Unix sockets on tokio.
//!
//! These futures are not `Send`: run them from `block_on`, or in a `LocalSet`, rather than
//! with `tokio::spawn`. A handler may still hand work to other threads and await it.

use super::serve_accepted;
use crate::{Clock, Datagrams, Device};
use core::time::Duration;
use embedded_io_adapters::tokio_1::FromTokio;
use std::io;
use std::net::SocketAddr;
use tokio::net::{TcpListener, TcpStream, UdpSocket};
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
use tokio::time::Instant;

/// tokio's time.
#[derive(Debug, Clone, Copy)]
pub struct TokioClock(Instant);

impl Default for TokioClock {
    fn default() -> Self {
        Self(Instant::now())
    }
}

impl Clock for TokioClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }

    async fn sleep(&self, duration: Duration) {
        tokio::time::sleep(duration).await;
    }
}

/// Accepts the next connection, passing over those given up before they were accepted.
async fn accept<S>(accept: impl AsyncFn() -> io::Result<S>) -> io::Result<S> {
    loop {
        match accept().await {
            Err(error) if error.kind() == io::ErrorKind::ConnectionAborted => {}
            result => return result,
        }
    }
}

/// Serves the controllers that connect to `listener`, until it fails.
pub async fn serve_tcp(device: &Device, listener: &TcpListener) -> io::Result<()> {
    serve_accepted(
        async || accept(async || listener.accept().await).await,
        async |(mut stream, address): (TcpStream, SocketAddr)| {
            // without this it is only slower
            let _ = stream.set_nodelay(true);
            let (reader, writer) = stream.split();
            // why a controller went is of no concern to the others
            let _ = device
                .serve_controller(
                    address,
                    FromTokio::new(reader),
                    FromTokio::new(writer),
                    &TokioClock::default(),
                )
                .await;
        },
    )
    .await
}

/// Serves the controllers that connect to `listener`, until it fails.
#[cfg(unix)]
pub async fn serve_unix(device: &Device, listener: &UnixListener) -> io::Result<()> {
    serve_accepted(
        async || accept(async || listener.accept().await).await,
        async |(mut stream, _): (UnixStream, _)| {
            let Ok(credentials) = stream.peer_cred() else {
                return; // it has gone already
            };
            let (reader, writer) = stream.split();
            let _ = device
                .serve_controller(
                    credentials,
                    FromTokio::new(reader),
                    FromTokio::new(writer),
                    &TokioClock::default(),
                )
                .await;
        },
    )
    .await
}

/// Serves the controllers that send to `socket`, until it fails.
pub async fn serve_udp(device: &Device, socket: &UdpSocket) -> io::Result<()> {
    device.serve_datagrams(socket, &TokioClock::default()).await
}

impl Datagrams for UdpSocket {
    type Address = SocketAddr;
    type Error = io::Error;

    async fn receive(&self, buffer: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        loop {
            match self.recv_from(buffer).await {
                // a datagram sent earlier found nobody there, which its session will notice
                Err(error) if error.kind() == io::ErrorKind::ConnectionReset => {}
                received => return received,
            }
        }
    }

    async fn send(&self, data: &[u8], to: &SocketAddr) -> io::Result<()> {
        self.send_to(data, *to).await.map(drop)
    }
}
