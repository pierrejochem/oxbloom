//! The HTTP side that the adapters share: the client of a provider and its failures.

use std::sync::Arc;
use std::time::Duration;

use oxbloom_config::Secret;
use oxbloom_http_client::{ClientBuilder, HttpClient, HttpClientError};
use serde_json::Number;

use crate::settings::fits_a_header;
use crate::{AiError, ProviderSettings};

/// The client of one provider: its timeout and response limit, TLS from `tls` if given, and no
/// redirects. A loopback provider is reached without a proxy, `http` or `https`, so its key and
/// prompt stay on the machine.
pub(crate) fn provider_client(
    settings: &ProviderSettings,
    tls: Option<Arc<rustls::ClientConfig>>,
) -> Result<Arc<dyn HttpClient>, AiError> {
    http_client(
        settings.timeout,
        settings.max_response_bytes,
        settings.is_loopback(),
        tls,
    )
}

/// As [`provider_client`], from the single settings.
pub(crate) fn http_client(
    timeout: Duration,
    max_response_bytes: usize,
    loopback: bool,
    tls: Option<Arc<rustls::ClientConfig>>,
) -> Result<Arc<dyn HttpClient>, AiError> {
    // Without redirects the client can tell a failed connection, which may be retried.
    let mut builder = ClientBuilder::new()
        .timeout(timeout)
        .max_body_bytes(max_response_bytes)
        .follow_redirects(0);
    if let Some(tls) = tls {
        builder = builder.tls(tls);
    }
    if loopback {
        builder = builder.no_proxy();
    }
    let client = builder.build().map_err(|_| AiError::Configuration)?;
    Ok(Arc::new(client))
}

/// The key of `settings`, or [`AiError::Configuration`] if it cannot be sent in a header.
/// `AiSettings` refuses such a key, but the field is public.
pub(crate) fn api_key(settings: &ProviderSettings) -> Result<Option<&str>, AiError> {
    sendable_key(&settings.api_key)
}

/// As [`api_key`], from the key itself.
pub(crate) fn sendable_key(key: &Option<Secret<String>>) -> Result<Option<&str>, AiError> {
    match key {
        Some(key) if !fits_a_header(key.expose()) => Err(AiError::Configuration),
        key => Ok(key.as_ref().map(|key| key.expose().as_str())),
    }
}

/// `temperature` as the shortest decimal that reads back as the same `f32`: `0.7`, not
/// `0.699999988079071`. JSON has no NaN or infinity, so these are an
/// [`AiError::InvalidRequest`].
pub(crate) fn temperature(temperature: f32) -> Result<Number, AiError> {
    let shortest: Option<f64> = temperature.to_string().parse().ok();
    shortest
        .and_then(Number::from_f64)
        .ok_or(AiError::InvalidRequest)
}

/// The error of a call that got no response, and whether it may be repeated: only when the
/// connection was never opened.
pub(crate) fn transport_error(error: &HttpClientError) -> (AiError, bool) {
    match error {
        HttpClientError::Connect => (AiError::Unavailable, true),
        HttpClientError::Timeout => (AiError::Timeout, false),
        HttpClientError::TooLarge => (AiError::ResponseTooLarge, false),
        HttpClientError::InvalidRequest => (AiError::InvalidRequest, false),
        HttpClientError::Unsupported => (AiError::Unsupported, false),
        _ => (AiError::Unavailable, false),
    }
}
