//! The part of the `tokio` API this service uses, on the event loop of a
//! Cloudflare Worker. The Worker build aliases this crate as `tokio`.
#![cfg(target_arch = "wasm32")]

pub use tokio::{join, sync};

use std::future::Future;

/// Runs a task in the background of the Durable Object.
pub fn spawn(task: impl Future<Output = ()> + Send + 'static) {
    wasm_bindgen_futures::spawn_local(task);
}

pub mod time {
    use futures_util::future::{select, Either};
    use std::future::Future;
    use std::pin::pin;
    use std::time::Duration;
    use worker::send::SendFuture;

    /// The deadline passed before the future finished.
    #[derive(Debug)]
    pub struct Elapsed(());

    pub async fn sleep(duration: Duration) {
        SendFuture::new(async move { worker::Delay::from(duration).await }).await;
    }

    pub async fn timeout<F: Future>(duration: Duration, future: F) -> Result<F::Output, Elapsed> {
        match select(pin!(future), pin!(sleep(duration))).await {
            Either::Left((output, _)) => Ok(output),
            Either::Right(_) => Err(Elapsed(())),
        }
    }
}

pub mod task {
    use futures_util::stream::{FuturesUnordered, StreamExt};
    use std::convert::Infallible;
    use std::future::Future;
    use std::pin::Pin;

    /// A set of tasks that run while the owner waits for them.
    pub struct JoinSet<T>(FuturesUnordered<Pin<Box<dyn Future<Output = T> + Send>>>);

    impl<T> JoinSet<T> {
        #[allow(clippy::new_without_default)]
        pub fn new() -> Self {
            Self(FuturesUnordered::new())
        }

        pub fn spawn(&mut self, task: impl Future<Output = T> + Send + 'static) {
            self.0.push(Box::pin(task));
        }

        pub async fn join_next(&mut self) -> Option<Result<T, Infallible>> {
            self.0.next().await.map(Ok)
        }
    }
}
