//! Keeps the logs of the SDK away from the application.
//!
//! At trace the SDK logs the bodies of requests and replies, at debug the URL and host, at info
//! and warn details of a call. No filter of ours can stop that, because the subscriber is the
//! application's. So the SDK runs with a subscriber that drops everything.
//!
//! Two effects reach the whole process, from the first call on. `LevelFilter::current()` rises to
//! `TRACE`, because the silent subscriber gives no hint of its maximum level: the filter of the
//! application still decides, but `tracing` asks it about more events. With the feature `log` and
//! no `tracing` subscriber, `tracing` stops forwarding any event to the `log` crate: it does so
//! only until a subscriber is first used, also one that is not global.
//!
//! With `log-always` of `tracing`, which only an application turns on, the SDK still logs to the
//! logger of the `log` crate. If that is the `LogTracer` of `tracing-log`, as `oxbloom-logging`
//! installs it, the records go back to the current subscriber, which is the silent one. Any other
//! logger gets them.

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
///
/// This holds while `future` is polled. When the SDK drops it unfinished, at its timeout, what it
/// logs while it is dropped is silenced. When the caller drops the whole call, it is not.
pub(crate) async fn audible<F: Future>(future: F) -> F::Output {
    match CALLER.try_with(Clone::clone) {
        Ok((dispatch, span)) => future.instrument(span).with_subscriber(dispatch).await,
        Err(_) => future.await,
    }
}
