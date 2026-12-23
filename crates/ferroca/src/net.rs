//! The transports, each behind a feature. Any other needs only `embedded-io-async`'s `Read`
//! and `Write` for [`Device::serve`](crate::Device::serve), or [`Datagrams`](crate::Datagrams).

#[cfg(feature = "tokio")]
pub mod tokio;

use core::pin::pin;
use futures_util::future::{Either, select};
use futures_util::stream::{FuturesUnordered, StreamExt};

/// Serves every connection that `accept` returns, all at once, until it fails.
///
/// `accept` may be dropped before it is done, and called again.
pub async fn serve_accepted<S, E>(
    accept: impl AsyncFn() -> Result<S, E>,
    serve: impl AsyncFn(S),
) -> Result<(), E> {
    let mut sessions = FuturesUnordered::new();
    loop {
        let accepted = {
            let accepting = pin!(accept());
            match sessions.is_empty() {
                true => accepting.await,
                false => match select(accepting, sessions.next()).await {
                    Either::Left((accepted, _)) => accepted,
                    Either::Right(_) => continue,
                },
            }
        };
        sessions.push(serve(accepted?));
    }
}

/// Runs two transports until either fails.
pub async fn try_both<E>(
    a: impl Future<Output = Result<(), E>>,
    b: impl Future<Output = Result<(), E>>,
) -> Result<(), E> {
    futures_util::future::try_join(a, b).await.map(drop)
}
