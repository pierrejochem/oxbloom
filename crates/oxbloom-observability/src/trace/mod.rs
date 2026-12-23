//! W3C trace context: ids, the `traceparent` parser, the task-local context, the request
//! filter and its settings.

mod context;
mod filter;
mod id;
#[cfg(feature = "otlp")]
mod otlp;
mod otlp_settings;
#[cfg(feature = "http-client")]
mod propagation;
mod settings;
mod sink;

pub use context::{TraceContext, TraceParseError};
pub use filter::TracingFilter;
pub use id::{SpanId, TraceId};
#[cfg(feature = "otlp")]
pub use otlp::OtlpExporter;
pub use otlp_settings::OtlpSettings;
#[cfg(feature = "http-client")]
pub use propagation::TracePropagation;
pub use settings::TracingSettings;
pub use sink::{FinishedSpan, SpanSink};
