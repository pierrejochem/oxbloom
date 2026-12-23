//! OTLP/JSON export of finished spans.

mod encode;
mod endpoint;
mod exporter;
mod worker;

pub(crate) use endpoint::traces_url;
pub use exporter::OtlpExporter;
