//! Metrics for Oxbloom applications: counters, gauges and timers in a [`MeterRegistry`].
//!
//! Meters are created and found by a name and [`Tags`]. A name matches
//! `[a-z][a-z0-9]*(\.[a-z][a-z0-9]*)*` and has at most 100 characters; a tag key matches
//! `[a-z][a-z0-9_]*`; a meter has at most 10 tags; a tag value longer than 128 bytes is cut at a
//! character boundary. Anything else is a [`MeterError`] whose message never repeats the
//! offending text. The [`Limits`] bound the number of meter names and of tag combinations per
//! name; a request over a limit gets a working meter that is not exported.
//!
//! With the cargo feature `web`, `MetricsFilter` times the requests of an `oxbloom-web`
//! application per route.
//!
//! With the cargo feature `tracing`, `TraceContext` carries a W3C trace context: a strict
//! `traceparent` parser, new random ids and a task-local context for application code.
//! `TracingFilter` runs every request inside the span `http.request` with that context, and
//! `TracingSettings` reads the `management.tracing.*` keys.
//!
//! With the cargo feature `http-client` (which implies `tracing`), `TracePropagation` is an
//! `oxbloom-http-client` interceptor that sends the context of the running request in the
//! `traceparent` header of outgoing calls. An application registers it by hand.
//!
//! With the cargo feature `tracing`, `TracingFilter::with_sink` gives a `SpanSink` the
//! `FinishedSpan` of every sampled request. With the cargo feature `otlp` (which implies
//! `http-client`), `OtlpExporter` is such a sink: it queues the spans without blocking, and a
//! background worker encodes them in batches as OTLP/JSON and sends them through an
//! `oxbloom-http-client` client to an OpenTelemetry collector.
//!
//! Do not put user identifiers or other unbounded values in a tag: each distinct value is a new
//! series.
//!
//! ```
//! use std::time::Duration;
//! use oxbloom_observability::{MeterRegistry, Tags};
//!
//! let registry = MeterRegistry::default();
//! let requests = registry.counter("shop.orders", Tags::of([("status", "paid")]))?;
//! requests.increment();
//! let timer = registry.timer("shop.checkout", Tags::none())?;
//! timer.record(Duration::from_millis(42));
//! assert_eq!(requests.count(), 1);
//! assert_eq!(timer.count(), 1);
//! # Ok::<(), oxbloom_observability::MeterError>(())
//! ```

mod error;
#[cfg(feature = "web")]
mod filter;
#[cfg(feature = "web")]
mod http;
mod meter;
mod name;
mod prometheus;
mod registry;
mod settings;
#[cfg(feature = "tracing")]
mod trace;
mod view;

pub use error::MeterError;
#[cfg(feature = "web")]
pub use filter::MetricsFilter;
pub use meter::{Counter, Gauge, Timer, TimerGuard};
pub use name::Tags;
pub use registry::{Limits, MeterRegistry};
pub use settings::MetricsSettings;
#[cfg(feature = "otlp")]
pub use trace::OtlpExporter;
#[cfg(feature = "http-client")]
pub use trace::TracePropagation;
#[cfg(feature = "tracing")]
pub use trace::{
    FinishedSpan, OtlpSettings, SpanId, SpanSink, TraceContext, TraceId, TraceParseError,
    TracingFilter, TracingSettings,
};
pub use view::{Measurement, MeterView};
