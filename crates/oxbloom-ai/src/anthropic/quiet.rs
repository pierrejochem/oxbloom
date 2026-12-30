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
use std::pin::Pin;
use std::sync::LazyLock;
use std::task::{Context, Poll};

use futures_core::Stream;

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

/// The same as [`silenced`] for a stream: nothing it logs while it is polled **or dropped**
/// reaches a subscriber, except inside [`audible`].
pub(crate) struct SilencedStream<S> {
    /// `None` only while it is dropped.
    stream: Option<Pin<Box<S>>>,
    caller: (Dispatch, Span),
}

impl<S: Stream> SilencedStream<S> {
    /// `stream`, whose caller is the one of this function.
    pub(crate) fn new(stream: S) -> Self {
        Self {
            stream: Some(Box::pin(stream)),
            caller: (dispatcher::get_default(Dispatch::clone), Span::current()),
        }
    }
}

impl<S: Stream> Stream for SilencedStream<S> {
    type Item = S::Item;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let caller = self.caller.clone();
        let Some(stream) = self.stream.as_mut() else {
            return Poll::Ready(None);
        };
        CALLER.sync_scope(caller, || {
            dispatcher::with_default(&NOBODY, || stream.as_mut().poll_next(cx))
        })
    }
}

impl<S> Drop for SilencedStream<S> {
    fn drop(&mut self) {
        let stream = self.stream.take();
        dispatcher::with_default(&NOBODY, || drop(stream));
    }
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

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Poll, Waker};

    use futures_core::Stream;
    use tracing::{Event, Subscriber};
    use tracing_subscriber::layer::{self, Layer, SubscriberExt};

    use super::SilencedStream;

    /// Counts the events that reach it.
    #[derive(Clone, Default)]
    struct Heard(Arc<AtomicUsize>);

    impl<S: Subscriber> Layer<S> for Heard {
        fn on_event(&self, _: &Event<'_>, _: layer::Context<'_, S>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Logs when it is polled and when it is dropped.
    struct Chatty;

    impl Stream for Chatty {
        type Item = ();

        fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<()>> {
            tracing::error!("polled");
            Poll::Ready(Some(()))
        }
    }

    impl Drop for Chatty {
        fn drop(&mut self) {
            tracing::error!("dropped");
        }
    }

    #[test]
    fn nothing_is_heard_from_a_poll_or_a_drop() {
        let heard = Heard::default();
        let subscriber = tracing_subscriber::registry().with(heard.clone());
        tracing::subscriber::with_default(subscriber, || {
            let mut stream = SilencedStream::new(Chatty);
            let mut cx = Context::from_waker(Waker::noop());
            let item = Pin::new(&mut stream).poll_next(&mut cx);
            assert_eq!(item, Poll::Ready(Some(())));
            drop(stream);
        });
        assert_eq!(heard.0.load(Ordering::Relaxed), 0);
    }
}
