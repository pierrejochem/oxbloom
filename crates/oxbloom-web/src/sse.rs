//! Server-sent events: a response that sends events while the application produces them.

use std::fmt;
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use bytes::Bytes;
use futures_core::Stream;
use http::{HeaderValue, header};
use tokio::time::{Instant, Sleep};

use crate::{IntoResponse, Response};

const KEEP_ALIVE: Duration = Duration::from_secs(15);

/// One server-sent event, or a comment, which a browser ignores.
///
/// A line break in the data or in a comment starts a new line of the same kind, so text from
/// outside cannot forge an event. CR, LF and NUL are removed from a name and an id. `Debug`
/// shows no text.
///
/// # Examples
///
/// ```
/// use oxbloom_web::Event;
///
/// let event = Event::data("Hello").event("piece").id("1");
/// ```
#[derive(Clone)]
pub struct Event {
    name: Option<String>,
    id: Option<String>,
    retry: Option<Duration>,
    /// The field the text belongs to: `data`, or empty for a comment.
    field: &'static str,
    text: String,
}

impl Event {
    /// An event with `data`.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_web::Event;
    ///
    /// let event = Event::data("two\nlines");
    /// ```
    pub fn data(data: impl Into<String>) -> Self {
        Self::new("data", data.into())
    }

    /// A comment.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_web::Event;
    ///
    /// let event = Event::comment("still working");
    /// ```
    pub fn comment(text: impl Into<String>) -> Self {
        Self::new("", text.into())
    }

    fn new(field: &'static str, text: String) -> Self {
        Self {
            name: None,
            id: None,
            retry: None,
            field,
            text,
        }
    }

    /// Sets the name of the event (the `event` field).
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_web::Event;
    ///
    /// let event = Event::data("").event("done");
    /// ```
    pub fn event(mut self, name: impl Into<String>) -> Self {
        self.name = Some(one_line(name.into()));
        self
    }

    /// Sets the id, which a browser sends back as `Last-Event-ID` when it reconnects.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_web::Event;
    ///
    /// let event = Event::data("x").id("42");
    /// ```
    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(one_line(id.into()));
        self
    }

    /// Sets how long a browser waits before it reconnects.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use oxbloom_web::Event;
    ///
    /// let event = Event::data("x").retry(Duration::from_secs(5));
    /// ```
    pub fn retry(mut self, delay: Duration) -> Self {
        self.retry = Some(delay);
        self
    }

    fn encode(&self) -> Bytes {
        let mut out = String::new();
        let mut line = |field: &str, value: &str| {
            out.extend([field, ": ", value, "\n"]);
        };
        if let Some(name) = &self.name {
            line("event", name);
        }
        if let Some(id) = &self.id {
            line("id", id);
        }
        if let Some(retry) = self.retry {
            line("retry", &retry.as_millis().to_string());
        }
        let text = self.text.replace("\r\n", "\n");
        for value in text.split(['\r', '\n']) {
            line(self.field, value);
        }
        out.push('\n');
        Bytes::from(out)
    }
}

fn one_line(mut text: String) -> String {
    text.retain(|c| !matches!(c, '\r' | '\n' | '\0'));
    text
}

impl fmt::Debug for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Event").finish_non_exhaustive()
    }
}

/// A response of server-sent events, sent while the stream yields them.
///
/// It answers with status 200, `text/event-stream` and an empty body; the stream goes with the
/// response through the filters, which cannot see the events. The stream runs outside the
/// request, so read what you need from the request before. There is no error item: turn an
/// error of yours into an event.
///
/// A browser reconnects when a stream ends. Send a last event such as `done` and close there.
///
/// # Examples
///
/// ```
/// use oxbloom_web::{Event, IntoResponse, Sse};
///
/// let events = futures_util::stream::iter([Event::data("Hello"), Event::data("").event("done")]);
/// let response = Sse::new(events).into_response();
/// assert_eq!(response.headers()["content-type"], "text/event-stream");
/// ```
#[must_use = "return it from a handler"]
pub struct Sse {
    source: Pin<Box<dyn Stream<Item = Event> + Send>>,
    keep_alive: Option<Duration>,
}

impl Sse {
    /// Sends the events of `source`.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_web::{Event, Sse};
    ///
    /// let sse = Sse::new(futures_util::stream::iter([Event::data("Hello")]));
    /// ```
    pub fn new(source: impl Stream<Item = Event> + Send + 'static) -> Self {
        Self {
            source: Box::pin(source),
            keep_alive: Some(KEEP_ALIVE),
        }
    }

    /// Sends a comment after `interval` without an event, so that proxies keep the connection.
    /// The default is 15 seconds. A zero interval turns it off.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use oxbloom_web::Sse;
    ///
    /// let sse = Sse::new(futures_util::stream::empty()).keep_alive(Duration::from_secs(5));
    /// ```
    pub fn keep_alive(mut self, interval: Duration) -> Self {
        self.keep_alive = (!interval.is_zero()).then_some(interval);
        self
    }

    /// Sends events only.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_web::Sse;
    ///
    /// let sse = Sse::new(futures_util::stream::empty()).no_keep_alive();
    /// ```
    pub fn no_keep_alive(mut self) -> Self {
        self.keep_alive = None;
        self
    }
}

impl fmt::Debug for Sse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sse")
            .field("keep_alive", &self.keep_alive)
            .finish_non_exhaustive()
    }
}

impl IntoResponse for Sse {
    fn into_response(self) -> Response {
        let mut res = Response::new(Bytes::new());
        for (name, value) in [
            (header::CONTENT_TYPE, "text/event-stream"),
            (header::CACHE_CONTROL, "no-cache"),
            // nginx holds a response back until it is complete otherwise.
            (header::HeaderName::from_static("x-accel-buffering"), "no"),
        ] {
            res.headers_mut()
                .insert(name, HeaderValue::from_static(value));
        }
        let stream: EventStream = Box::pin(Encoded {
            source: Some(self.source),
            keep_alive: self.keep_alive,
            idle: None,
        });
        res.extensions_mut()
            .insert(Attached(Arc::new(Mutex::new(Some(stream)))));
        res
    }
}

/// The encoded events of a response. An error is the last item.
///
/// # Examples
///
/// ```
/// use oxbloom_web::{EventStream, IntoResponse, Sse, take_event_stream};
///
/// let mut response = Sse::new(futures_util::stream::empty()).into_response();
/// let stream: Option<EventStream> = take_event_stream(&mut response);
/// assert!(stream.is_some());
/// ```
pub type EventStream = Pin<Box<dyn Stream<Item = Result<Bytes, EventStreamError>> + Send>>;

/// An event stream that panicked.
///
/// # Examples
///
/// ```
/// use oxbloom_web::EventStreamError;
///
/// fn describe(error: EventStreamError) -> String {
///     error.to_string()
/// }
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct EventStreamError;

impl fmt::Display for EventStreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the event stream broke off")
    }
}

impl std::error::Error for EventStreamError {}

#[derive(Clone)]
struct Attached(Arc<Mutex<Option<EventStream>>>);

/// Takes the event stream out of a response of [`Sse`]. `None` for any other response, and
/// when it was taken before. The server does this itself; it is for tests and other servers.
///
/// # Examples
///
/// ```
/// use oxbloom_web::{IntoResponse, Sse, take_event_stream};
///
/// let mut response = Sse::new(futures_util::stream::empty()).into_response();
/// assert!(take_event_stream(&mut response).is_some());
/// assert!(take_event_stream(&mut response).is_none());
/// ```
pub fn take_event_stream(res: &mut Response) -> Option<EventStream> {
    let attached = res.extensions_mut().remove::<Attached>()?;
    let mut stream = attached.0.lock().unwrap_or_else(PoisonError::into_inner);
    stream.take()
}

/// Whether the response carries an event stream, which stands for its body.
pub(crate) fn has_event_stream(res: &Response) -> bool {
    res.extensions().get::<Attached>().is_some()
}

struct Encoded {
    /// `None` once the source has ended or panicked.
    source: Option<Pin<Box<dyn Stream<Item = Event> + Send>>>,
    keep_alive: Option<Duration>,
    /// Runs while the source has nothing to give.
    idle: Option<Pin<Box<Sleep>>>,
}

impl Stream for Encoded {
    type Item = Result<Bytes, EventStreamError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        let Some(source) = &mut this.source else {
            return Poll::Ready(None);
        };
        // The panic message is not logged: it may hold text of the application's users.
        let polled = catch_unwind(AssertUnwindSafe(|| source.as_mut().poll_next(cx)));
        match polled {
            Ok(Poll::Ready(Some(event))) => {
                this.idle = None;
                Poll::Ready(Some(Ok(event.encode())))
            }
            Ok(Poll::Ready(None)) => {
                this.source = None;
                Poll::Ready(None)
            }
            Ok(Poll::Pending) => {
                let Some(interval) = this.keep_alive else {
                    return Poll::Pending;
                };
                let idle = this
                    .idle
                    .get_or_insert_with(|| Box::pin(tokio::time::sleep(interval)));
                ready!(idle.as_mut().poll(cx));
                idle.as_mut().reset(Instant::now() + interval);
                // Registers the next wake-up.
                let _ = idle.as_mut().poll(cx);
                Poll::Ready(Some(Ok(Bytes::from_static(b":\n\n"))))
            }
            Err(_) => {
                tracing::error!(target: "oxbloom::web", "an event stream panicked");
                this.source = None;
                Poll::Ready(Some(Err(EventStreamError)))
            }
        }
    }
}
