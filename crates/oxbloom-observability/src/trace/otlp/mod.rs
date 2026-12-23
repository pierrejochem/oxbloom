//! OTLP/JSON export of finished spans.

mod encode;
mod endpoint;

pub(crate) use endpoint::traces_url;
