//! TCP, UDP and Unix sockets on tokio.
//!
//! These futures are not `Send`: run them from `block_on`, or in a `LocalSet`, rather than
//! with `tokio::spawn`. A handler may still hand work to other threads and await it.

use super::serve_accepted;
#[cfg(feature = "nmos")]
use crate::nmos::{Client, Connect, Node};
use crate::{Clock, Datagrams, Device};
use core::time::Duration;
use embedded_io_adapters::tokio_1::FromTokio;
use socket2::{SockRef, TcpKeepalive};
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

/// How long to leave a connection that there is no file descriptor for.
const DESCRIPTOR_WAIT: Duration = Duration::from_millis(100);

/// Accepts the next connection, passing over those given up before they were accepted. One
/// that there is no file descriptor for is left until there is.
async fn accept<S>(accept: impl AsyncFn() -> io::Result<S>) -> io::Result<S> {
    loop {
        match accept().await {
            Err(error) if error.kind() == io::ErrorKind::ConnectionAborted => {}
            // ENFILE and EMFILE, whose numbers are the same on every Unix
            Err(error) if matches!(error.raw_os_error(), Some(23 | 24)) => {
                tokio::time::sleep(DESCRIPTOR_WAIT).await;
            }
            result => return result,
        }
    }
}

/// Has the connection fail two minutes after a controller that asked for no heartbeat is cut
/// off, rather than never.
fn keep_alive(stream: &TcpStream) -> io::Result<()> {
    let (idle, interval, count) = (Duration::from_secs(60), Duration::from_secs(10), 6);
    let socket = SockRef::from(stream);
    let probes = TcpKeepalive::new().with_time(idle).with_interval(interval);
    socket.set_tcp_keepalive(&probes.with_retries(count))?;
    // there are no probes while something sent has yet to be acknowledged
    #[cfg(any(target_os = "linux", target_os = "android"))]
    socket.set_tcp_user_timeout(Some(idle + interval * count))?;
    Ok(())
}

/// Serves the controllers that connect to `listener`, until it fails.
pub async fn serve_tcp(device: &Device, listener: &TcpListener) -> io::Result<()> {
    serve_accepted(
        async || accept(async || listener.accept().await).await,
        async |(mut stream, address): (TcpStream, SocketAddr)| {
            // it can be served without either
            let _ = stream.set_nodelay(true);
            let _ = keep_alive(&stream);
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

/// Serves the HTTP clients that connect to `listener`, until it fails. See [`crate::nmos`].
#[cfg(feature = "nmos")]
pub async fn serve_nmos(node: &Node, listener: &TcpListener) -> io::Result<()> {
    serve_accepted(
        async || accept(async || listener.accept().await).await,
        async |(stream, address): (TcpStream, SocketAddr)| {
            let _ = stream.set_nodelay(true);
            let stream = FromTokio::new(stream);
            node.serve(stream, Client(address), &TokioClock::default())
                .await;
        },
    )
    .await
}

/// Connects to registries by TCP.
#[cfg(feature = "nmos")]
#[derive(Debug, Clone, Copy, Default)]
pub struct TokioConnector;

#[cfg(feature = "nmos")]
impl Connect for TokioConnector {
    type Stream = FromTokio<TcpStream>;
    type Error = io::Error;

    async fn connect(&self, host: &str, port: u16) -> io::Result<Self::Stream> {
        let stream = TcpStream::connect((host, port)).await?;
        let _ = stream.set_nodelay(true);
        Ok(FromTokio::new(stream))
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::Cell;

    #[tokio::test(start_paused = true)]
    async fn a_connection_waits_for_a_descriptor() {
        let failures = Cell::new(3);
        let accepted = accept(async || match failures.replace(failures.get() - 1) {
            0 => Ok(()),
            _ => Err(io::Error::from_raw_os_error(24)),
        });
        let start = Instant::now();
        accepted.await.unwrap();
        assert_eq!(start.elapsed(), DESCRIPTOR_WAIT * 3);
        // what will not pass is not waited for
        let error = accept::<()>(async || Err(io::ErrorKind::InvalidInput.into())).await;
        assert_eq!(error.unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    #[tokio::test]
    async fn a_connection_is_kept_alive() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (_controller, accepted) = tokio::join!(TcpStream::connect(address), listener.accept());
        let (stream, _) = accepted.unwrap();
        keep_alive(&stream).unwrap();
        let socket = SockRef::from(&stream);
        assert!(socket.keepalive().unwrap());
        assert_eq!(socket.tcp_keepalive_time().unwrap().as_secs(), 60);
    }
}
