//! W3C trace context: ids, the `traceparent` parser and the task-local context.

mod context;
mod id;

pub use context::{TraceContext, TraceParseError};
pub use id::{SpanId, TraceId};
