//! The trace context of a request, the `traceparent` parser and formatter, and the task-local.

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use super::id::{SpanId, TraceId, parse_hex};

/// The longest `traceparent` or `tracestate` value that is looked at, in bytes.
const MAX_VALUE: usize = 512;
/// The length of a version `00` `traceparent`.
const V00_LEN: usize = 55;

tokio::task_local! {
    static CURRENT: TraceContext;
}

/// Why a `traceparent` or an id was refused.
///
/// The messages are fixed and never repeat the offending text, so an error can be logged
/// without leaking request data.
///
/// # Examples
///
/// ```
/// use oxbloom_observability::{TraceContext, TraceParseError};
///
/// let err = TraceContext::parse_traceparent("not a header").unwrap_err();
/// assert_eq!(err, TraceParseError::Length);
/// assert!(!err.to_string().contains("not a header"));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum TraceParseError {
    /// The value is longer than 512 bytes and was not parsed.
    TooLong,
    /// The value has the wrong length for its version.
    Length,
    /// The version is `ff`.
    Version,
    /// A separator is missing or misplaced, or a character is not lowercase hexadecimal.
    Format,
    /// The trace id or the parent id is all zeros.
    ZeroId,
}

impl fmt::Display for TraceParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooLong => "the trace value is longer than 512 bytes",
            Self::Length => "the trace value has the wrong length",
            Self::Version => "the trace version is not allowed",
            Self::Format => "the trace value is not in the expected format",
            Self::ZeroId => "a trace id or span id is all zeros",
        })
    }
}

impl std::error::Error for TraceParseError {}

/// The W3C trace context of one request or one unit of work.
///
/// `span_id` is the id of this unit of work; `parent_span_id` is the id of the span that
/// started it, when there is one. A context taken from an incoming `traceparent` carries the
/// caller's parent id as its `span_id` and has no `parent_span_id`; [`TraceContext::child`]
/// makes the context of a new span below it.
///
/// `sampled` is carried to the next hop only: requests that are not sampled still get ids in
/// the logs.
///
/// The `tracestate` of the caller is kept unchanged and handed on, but it is never logged and
/// never shown by `Debug`; read it with [`TraceContext::tracestate`].
///
/// # Examples
///
/// ```
/// use oxbloom_observability::TraceContext;
///
/// let ctx = TraceContext::parse_traceparent(
///     "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
/// )?;
/// assert!(ctx.sampled);
/// let child = ctx.child();
/// assert_eq!(child.trace_id, ctx.trace_id);
/// assert_eq!(child.parent_span_id, Some(ctx.span_id));
/// # Ok::<(), oxbloom_observability::TraceParseError>(())
/// ```
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct TraceContext {
    /// The id of the whole trace.
    pub trace_id: TraceId,
    /// The id of this unit of work.
    pub span_id: SpanId,
    /// The id of the span that started this one, when there is one.
    pub parent_span_id: Option<SpanId>,
    /// Whether the caller's flag `sampled` (bit `0x01`) is set.
    pub sampled: bool,
    /// The flag bit `0x02`, the only other bit that is kept.
    extra_flags: u8,
    /// The caller's `tracestate`, kept unchanged.
    tracestate: Option<Arc<str>>,
}

impl fmt::Debug for TraceContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TraceContext")
            .field("trace_id", &self.trace_id)
            .field("span_id", &self.span_id)
            .field("parent_span_id", &self.parent_span_id)
            .field("sampled", &self.sampled)
            .field("extra_flags", &self.extra_flags)
            .field("tracestate_len", &self.tracestate.as_ref().map(|s| s.len()))
            .finish()
    }
}

impl TraceContext {
    /// Parses a `traceparent` value into the caller's context.
    ///
    /// The value is `version-traceid-parentid-flags` in lowercase hexadecimal. Version `00` is
    /// exactly 55 bytes. A higher version other than `ff` is accepted when the first four
    /// fields parse and the value is 55 bytes or is longer with a `-` after the flags. The
    /// result has the header's parent id as `span_id`, no `parent_span_id` and no `tracestate`;
    /// the flags are masked to the two defined bits. A value over 512 bytes is refused without
    /// being read. This does not allocate.
    ///
    /// # Errors
    ///
    /// A [`TraceParseError`] that never repeats the input.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_observability::{TraceContext, TraceParseError};
    ///
    /// let value = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    /// let ctx = TraceContext::parse_traceparent(value)?;
    /// assert_eq!(ctx.span_id.to_string(), "00f067aa0ba902b7");
    /// assert_eq!(ctx.traceparent(), value);
    /// assert_eq!(
    ///     TraceContext::parse_traceparent("ff-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"),
    ///     Err(TraceParseError::Version),
    /// );
    /// # Ok::<(), TraceParseError>(())
    /// ```
    pub fn parse_traceparent(value: &str) -> Result<TraceContext, TraceParseError> {
        parse_bytes(value.as_bytes())
    }

    /// Makes the context of a new trace: new ids, no parent, sampled.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_observability::TraceContext;
    ///
    /// let ctx = TraceContext::new_root();
    /// assert!(ctx.sampled);
    /// assert!(ctx.parent_span_id.is_none());
    /// assert!(ctx.traceparent().ends_with("-01"));
    /// ```
    #[must_use]
    pub fn new_root() -> TraceContext {
        TraceContext {
            trace_id: TraceId::generate(),
            span_id: SpanId::generate(),
            parent_span_id: None,
            sampled: true,
            extra_flags: 0,
            tracestate: None,
        }
    }

    /// Makes the context of a child span: the same trace id, flags and `tracestate`, a new span
    /// id, and this span's id as the parent.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_observability::TraceContext;
    ///
    /// let root = TraceContext::new_root();
    /// let child = root.child();
    /// assert_eq!(child.trace_id, root.trace_id);
    /// assert_ne!(child.span_id, root.span_id);
    /// assert_eq!(child.parent_span_id, Some(root.span_id));
    /// ```
    #[must_use]
    pub fn child(&self) -> TraceContext {
        TraceContext {
            trace_id: self.trace_id,
            span_id: SpanId::generate(),
            parent_span_id: Some(self.span_id),
            sampled: self.sampled,
            extra_flags: self.extra_flags,
            tracestate: self.tracestate.clone(),
        }
    }

    /// Formats the `traceparent` value of this context, always in version `00`.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_observability::TraceContext;
    ///
    /// let ctx = TraceContext::parse_traceparent(
    ///     "cc-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-03-future",
    /// )?;
    /// assert_eq!(ctx.traceparent(), "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-03");
    /// # Ok::<(), oxbloom_observability::TraceParseError>(())
    /// ```
    #[must_use]
    pub fn traceparent(&self) -> String {
        format!(
            "00-{}-{}-{:02x}",
            self.trace_id,
            self.span_id,
            self.extra_flags | u8::from(self.sampled)
        )
    }

    /// The `tracestate` of the caller, when the request had exactly one valid value.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_observability::TraceContext;
    ///
    /// assert_eq!(TraceContext::new_root().tracestate(), None);
    /// ```
    #[must_use]
    pub fn tracestate(&self) -> Option<&str> {
        self.tracestate.as_deref()
    }

    /// The shared `tracestate`, for a finished span that must not copy the text.
    pub(super) fn tracestate_arc(&self) -> Option<Arc<str>> {
        self.tracestate.clone()
    }

    /// The context of the running request or scope, or `None` outside of one.
    ///
    /// A task started with `tokio::spawn` inside a scope does not inherit the context; run it
    /// with [`TraceContext::scope`] to carry the context along.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_observability::TraceContext;
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// assert!(TraceContext::current().is_none());
    /// let ctx = TraceContext::new_root();
    /// let seen = ctx.clone().scope(async { TraceContext::current() }).await;
    /// assert_eq!(seen, Some(ctx));
    /// # }
    /// ```
    #[must_use]
    pub fn current() -> Option<TraceContext> {
        CURRENT.try_with(Clone::clone).ok()
    }

    /// Runs `f` with this context as the current one.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_observability::TraceContext;
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let ctx = TraceContext::new_root();
    /// let id = ctx.trace_id;
    /// let seen = ctx.scope(async { TraceContext::current().map(|c| c.trace_id) }).await;
    /// assert_eq!(seen, Some(id));
    /// # }
    /// ```
    pub async fn scope<F: Future>(self, f: F) -> F::Output {
        CURRENT.scope(self, f).await
    }

    /// Reads the context of a request from its header values.
    ///
    /// At most two values of each iterator are read. There must be exactly one `traceparent`
    /// and it must be valid; then there is a `tracestate` only if there is exactly one value of
    /// 1 to 512 bytes, each between 0x20 and 0x7e.
    pub(crate) fn incoming<'a>(
        mut traceparent: impl Iterator<Item = &'a [u8]>,
        mut tracestate: impl Iterator<Item = &'a [u8]>,
    ) -> Option<TraceContext> {
        let first = traceparent.next()?;
        if traceparent.next().is_some() {
            return None;
        }
        let mut context = parse_bytes(first).ok()?;
        if let Some(value) = tracestate.next() {
            let valid = !value.is_empty()
                && value.len() <= MAX_VALUE
                && value.iter().all(|byte| (0x20..=0x7e).contains(byte))
                && tracestate.next().is_none();
            if valid {
                // Every byte is printable ASCII, so the value is valid UTF-8.
                context.tracestate = std::str::from_utf8(value).ok().map(Arc::from);
            }
        }
        Some(context)
    }
}

/// Parses a `traceparent` on bytes with fixed offsets, without allocating.
fn parse_bytes(value: &[u8]) -> Result<TraceContext, TraceParseError> {
    if value.len() > MAX_VALUE {
        return Err(TraceParseError::TooLong);
    }
    if value.len() < V00_LEN {
        return Err(TraceParseError::Length);
    }
    let version = parse_hex(&value[0..2]).ok_or(TraceParseError::Format)?;
    if version == 0xff {
        return Err(TraceParseError::Version);
    }
    if version == 0 {
        if value.len() != V00_LEN {
            return Err(TraceParseError::Length);
        }
    } else if value.len() > V00_LEN && value[V00_LEN] != b'-' {
        return Err(TraceParseError::Format);
    }
    if value[2] != b'-' || value[35] != b'-' || value[52] != b'-' {
        return Err(TraceParseError::Format);
    }
    let trace_id = parse_hex(&value[3..35]).ok_or(TraceParseError::Format)?;
    let parent_id = parse_hex(&value[36..52]).ok_or(TraceParseError::Format)?;
    let flags = parse_hex(&value[53..55]).ok_or(TraceParseError::Format)? as u8;
    if trace_id == 0 || parent_id == 0 {
        return Err(TraceParseError::ZeroId);
    }
    Ok(TraceContext {
        trace_id: TraceId(trace_id),
        span_id: SpanId(parent_id as u64),
        parent_span_id: None,
        sampled: flags & 0x01 != 0,
        extra_flags: flags & 0x02,
        tracestate: None,
    })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    const VALID: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

    fn one(value: &str) -> impl Iterator<Item = &[u8]> {
        std::iter::once(value.as_bytes())
    }

    #[test]
    fn several_traceparent_headers_are_invalid() {
        let two = [VALID.as_bytes(), VALID.as_bytes()];
        assert!(TraceContext::incoming(two.into_iter(), std::iter::empty()).is_none());
        assert!(TraceContext::incoming(std::iter::empty(), std::iter::empty()).is_none());
    }

    #[test]
    fn many_duplicate_headers_are_read_at_most_twice() {
        let calls = Cell::new(0_usize);
        let counting = std::iter::from_fn(|| {
            calls.set(calls.get() + 1);
            Some(VALID.as_bytes())
        })
        .take(10_000);
        assert!(TraceContext::incoming(counting, std::iter::empty()).is_none());
        assert!(calls.get() <= 3, "read {} items", calls.get());

        let calls = Cell::new(0_usize);
        let state = std::iter::from_fn(|| {
            calls.set(calls.get() + 1);
            Some(b"a=b".as_slice())
        })
        .take(10_000);
        let ctx = TraceContext::incoming(one(VALID), state).expect("traceparent is valid");
        assert_eq!(ctx.tracestate(), None);
        assert!(calls.get() <= 3, "read {} items", calls.get());
    }

    #[test]
    fn non_utf8_or_non_ascii_bytes_are_invalid() {
        let mut bytes = VALID.as_bytes().to_vec();
        bytes[10] = 0xff;
        assert!(
            TraceContext::incoming(std::iter::once(bytes.as_slice()), std::iter::empty()).is_none()
        );
        let non_ascii = VALID.replace("4bf9", "4bé");
        assert!(TraceContext::incoming(one(&non_ascii), std::iter::empty()).is_none());
    }

    #[test]
    fn tracestate_is_kept_only_with_a_valid_traceparent_and_one_printable_value_of_at_most_512_bytes()
     {
        let state = |values: &[&[u8]]| {
            TraceContext::incoming(one(VALID), values.iter().copied())
                .expect("the traceparent is valid")
                .tracestate()
                .map(str::to_owned)
        };
        assert_eq!(
            state(&[b"vendor=value,other=1"]).as_deref(),
            Some("vendor=value,other=1")
        );
        let at_limit = "a".repeat(512);
        assert_eq!(
            state(&[at_limit.as_bytes()]).as_deref(),
            Some(at_limit.as_str())
        );
        let over = "a".repeat(513);
        assert_eq!(state(&[over.as_bytes()]), None);
        assert_eq!(state(&[b"a= b"]).as_deref(), Some("a= b"));
        assert_eq!(state(&[b"a=\x1fb"]), None);
        assert_eq!(state(&[b"a=\x7f"]), None);
        assert_eq!(state(&[b"a=\n"]), None);
        assert_eq!(state(&[b"a=\t"]), None);
        assert_eq!(state(&[b"a=\xff"]), None);
        assert_eq!(state(&[b"a=b", b"c=d"]), None);
        assert_eq!(state(&[]), None);
        assert_eq!(state(&[b""]), None);
        let invalid = "00-00000000000000000000000000000000-00f067aa0ba902b7-01";
        assert!(TraceContext::incoming(one(invalid), std::iter::once(b"a=b".as_slice())).is_none());
    }

    #[test]
    fn debug_output_shows_only_the_tracestate_length() {
        let ctx = TraceContext::incoming(one(VALID), std::iter::once(b"vendor=secret".as_slice()))
            .expect("valid");
        let text = format!("{ctx:?}");
        assert!(text.contains("tracestate_len: Some(13)"), "{text}");
        assert!(!text.contains("secret"), "{text}");
    }
}
