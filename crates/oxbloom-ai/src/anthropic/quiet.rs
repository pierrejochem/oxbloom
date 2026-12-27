//! Keeps the logs of the SDK away from the application.
//!
//! At trace the SDK logs the bodies of requests and replies, at debug the URL and host, at info
//! and warn details of a call. No filter of ours can stop that, because the subscriber is the
//! application's. So the SDK runs with a subscriber that drops everything.
//!
//! Two effects reach the whole process, from the first call on. With `log-always` of `tracing`,
//! which only an application turns on, the SDK still logs to the `log` crate. With the feature
//! `log` and no `tracing` subscriber, `tracing` stops forwarding any event to the `log` crate: it
//! does so only until a subscriber is first used, also one that is not global.

use std::future::Future;
use std::sync::LazyLock;

use tracing::instrument::WithSubscriber;
use tracing::subscriber::NoSubscriber;
use tracing::{Dispatch, Instrument, Span, dispatcher};

/// The subscriber of the SDK. It has to be a registered one that lives as long as the process,
/// not [`Dispatch::none`]: `tracing` caches for each callsite whether anybody wants it. While
/// only one subscriber is registered it asks the current one, so a callsite first reached under
/// `Dispatch::none` would stay off for the subscriber of the application too. With this one
/// registered next to it, both are asked.
static NOBODY: LazyLock<Dispatch> = LazyLock::new(|| Dispatch::new(NoSubscriber::default()));

tokio::task_local! {
    /// The subscriber and the span of the caller of [`silenced`].
    static CALLER: (Dispatch, Span);
}

/// Runs `future` so that nothing it logs reaches a subscriber, except inside [`audible`].
pub(crate) async fn silenced<F: Future>(future: F) -> F::Output {
    let caller = (dispatcher::get_default(Dispatch::clone), Span::current());
    CALLER
        .scope(caller, future.with_subscriber(NOBODY.clone()))
        .await
}

/// Runs `future`, which is part of a [`silenced`] one, with the subscriber and in the span of the
/// caller. Elsewhere it changes nothing.
pub(crate) async fn audible<F: Future>(future: F) -> F::Output {
    match CALLER.try_with(Clone::clone) {
        Ok((dispatch, span)) => future.instrument(span).with_subscriber(dispatch).await,
        Err(_) => future.await,
    }
}
