//! The HTTP side that the adapters share: the client of a provider and its failures.

use std::sync::Arc;

use oxbloom_http_client::{ClientBuilder, HttpClient, HttpClientError};

use crate::{AiError, ProviderSettings};

/// The client of one provider: its timeout and response limit, TLS from `tls` if given, and no
/// redirects. A loopback provider is reached without a proxy, `http` or `https`, so its key and
/// prompt stay on the machine.
pub(crate) fn provider_client(
    settings: &ProviderSettings,
    tls: Option<Arc<rustls::ClientConfig>>,
) -> Result<Arc<dyn HttpClient>, AiError> {
    // Without redirects the client can tell a failed connection, which may be retried.
    let mut builder = ClientBuilder::new()
        .timeout(settings.timeout)
        .max_body_bytes(settings.max_response_bytes)
        .follow_redirects(0);
    if let Some(tls) = tls {
        builder = builder.tls(tls);
    }
    if settings.is_loopback() {
        builder = builder.no_proxy();
    }
    let client = builder.build().map_err(|_| AiError::Configuration)?;
    Ok(Arc::new(client))
}

/// The error of a call that got no response, and whether it may be repeated: only when the
/// connection was never opened.
pub(crate) fn transport_error(error: &HttpClientError) -> (AiError, bool) {
    match error {
        HttpClientError::Connect => (AiError::Unavailable, true),
        HttpClientError::Timeout => (AiError::Timeout, false),
        HttpClientError::TooLarge => (AiError::ResponseTooLarge, false),
        HttpClientError::InvalidRequest => (AiError::InvalidRequest, false),
        _ => (AiError::Unavailable, false),
    }
}
