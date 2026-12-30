//! The adapter for Anthropic, on the official SDK.
//!
//! No `CallError`, `DecodeError` or `serde_json::Error` is kept, logged or formatted here: they
//! can quote the prompt and the reply.
//!
//! A stream has a client of its own, whose transport hands the body to the SDK as it arrives.

mod map;
mod quiet;
mod stream;
mod transport;

use std::fmt;
use std::sync::Arc;

use ::anthropic::types::beta::messages::MessageCreateParams;
use ::anthropic::{CallError, Client, ClientBuilder};
use async_trait::async_trait;
use oxbloom_http_client::{HttpClient, HttpClientError};

use self::quiet::silenced;
use self::transport::Transport;
use crate::http::{api_key, provider_client, transport_error};
use crate::retry::{Attempt, parse_retry_after, status_error, with_retries};
use crate::{AiError, ChatModel, ChatRequest, ChatResponse, ChatStream, ProviderSettings};

/// A model of Anthropic, called through the official SDK and the beta Messages API. The `Debug`
/// output shows no configured text.
///
/// Thinking and fallback blocks of a reply are kept as [`ContentPart::Provider`] parts of the
/// kind `anthropic`, so a reply can be pushed into the next request unchanged. Such a part is
/// accepted only in an assistant message; parts of other kinds are dropped, and so is a message
/// that has nothing left. A failed connection, 429 and 503 are retried up to `max-retries`
/// times; a timeout never is.
///
/// [`stream`](ChatModel::stream) reads server-sent events through the SDK; `timeout` then limits
/// the wait for the response headers, `stream-idle-timeout` each wait for more data, and
/// `max-response-bytes` the whole stream. Only opening the stream is retried.
///
/// The API version that the SDK uses refuses a request with a `temperature`: it is sent when the
/// request sets it, and the call then fails with [`AiError::InvalidRequest`].
///
/// The SDK logs prompts and replies, so none of its logs reach the subscriber of the application;
/// those of the HTTP client do. In an application that has no `tracing` subscriber but the feature
/// `log` of `tracing`, the first call ends the forwarding of all `tracing` events to the `log`
/// crate. The feature `log-always` of `tracing` must stay off: it would send the prompts to the
/// logger of the `log` crate.
///
/// [`ContentPart::Provider`]: crate::ContentPart::Provider
///
/// ```
/// use oxbloom_ai::{AiSettings, AnthropicModel, ChatModel};
/// use oxbloom_config::Config;
///
/// let config = Config::from_str(
///     "[ai]\nkind = \"anthropic\"\nmodel = \"some-model\"\napi-key = \"sk-1\"",
/// )?;
/// let mut settings = AiSettings::from_config(&config)?;
/// let model = AnthropicModel::new(settings.providers.remove(0), None)?;
/// assert_eq!((model.kind(), model.model()), ("anthropic", Some("some-model")));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[non_exhaustive]
pub struct AnthropicModel {
    settings: ProviderSettings,
    /// The error is that of settings the SDK does not accept.
    client: Result<Client, AiError>,
    /// The client of [`stream`](ChatModel::stream).
    streaming: Result<Client, AiError>,
}

impl AnthropicModel {
    /// A model with its own client, built from `settings`: its timeout and response limit, no
    /// redirects, and no proxy for a loopback host. `tls` holds the trust roots and client
    /// certificate of the `ssl-bundle`; without it the platform verifier is used. No environment
    /// variable of the SDK is read.
    ///
    /// # Errors
    ///
    /// Fails with [`AiError::Configuration`] if the key is missing or cannot be a header value,
    /// or if the client cannot be built.
    ///
    /// ```
    /// use oxbloom_ai::{AiSettings, AnthropicModel};
    /// use oxbloom_config::Config;
    ///
    /// let config =
    ///     Config::from_str("[ai]\nkind = \"anthropic\"\nmodel = \"m\"\napi-key = \"sk-1\"")?;
    /// let mut settings = AiSettings::from_config(&config)?;
    /// let model = AnthropicModel::new(settings.providers.remove(0), None)?;
    /// assert!(!format!("{model:?}").contains("sk-1"));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn new(
        settings: ProviderSettings,
        tls: Option<Arc<rustls::ClientConfig>>,
    ) -> Result<Self, AiError> {
        let http = provider_client(&settings, tls)?;
        let client = buffered_client(&settings, http.clone())?;
        let streaming = streaming_client(&settings, http)?;
        Ok(Self {
            settings,
            client: Ok(client),
            streaming: Ok(streaming),
        })
    }

    /// A model that sends through `client`. The timeout of `settings` is set on each request.
    /// The response limit, redirects and the proxy are the client's: it must not follow
    /// redirects, and it must not use a proxy when
    /// [`ProviderSettings::is_loopback`] is true.
    ///
    /// **For `chat`, `max_response_bytes` of `settings` has no effect here**, because a request
    /// cannot carry a limit. Set it on the client, with `ClientBuilder::max_body_bytes`. A stream
    /// counts its bytes itself, so there it applies.
    ///
    /// With settings that have no key, a key that cannot be a header value or no valid URL, each
    /// call fails with [`AiError::Configuration`].
    ///
    /// ```
    /// use std::sync::Arc;
    /// use oxbloom_ai::{AiSettings, AnthropicModel, ChatModel};
    /// use oxbloom_config::Config;
    /// use oxbloom_http_client::ClientBuilder;
    ///
    /// let config =
    ///     Config::from_str("[ai]\nkind = \"anthropic\"\nmodel = \"m\"\napi-key = \"sk-1\"")?;
    /// let mut settings = AiSettings::from_config(&config)?;
    /// let client = Arc::new(ClientBuilder::new().build()?);
    /// let model = AnthropicModel::with_client(settings.providers.remove(0), client);
    /// assert_eq!(model.model(), Some("m"));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn with_client(settings: ProviderSettings, client: Arc<dyn HttpClient>) -> Self {
        let streaming = streaming_client(&settings, client.clone());
        let client = buffered_client(&settings, client);
        Self {
            settings,
            client,
            streaming,
        }
    }
}

/// The client of `chat`: it reads the whole reply.
fn buffered_client(
    settings: &ProviderSettings,
    client: Arc<dyn HttpClient>,
) -> Result<Client, AiError> {
    let transport = Transport::new(&settings.base_url, client).ok_or(AiError::Configuration)?;
    build(sdk_client(settings)?.http_client(transport))
}

/// The client of `stream`: it reads the reply as it arrives.
fn streaming_client(
    settings: &ProviderSettings,
    client: Arc<dyn HttpClient>,
) -> Result<Client, AiError> {
    let idle = settings.stream_idle_timeout;
    let max_bytes = settings.max_response_bytes;
    let transport = Transport::streaming(&settings.base_url, client, idle, max_bytes)
        .ok_or(AiError::Configuration)?;
    build(
        sdk_client(settings)?
            .read_timeout(idle)
            .http_client(transport),
    )
}

fn build(builder: ClientBuilder) -> Result<Client, AiError> {
    builder.build().map_err(|_| AiError::Configuration)
}

/// The client of the SDK, without its transport. `ClientBuilder::new` reads no environment variable, unlike `from_env`.
///
/// An application can turn on the OpenTelemetry support of the SDK through feature unification.
/// Its spans hold no content unless the builder or a variable read by `from_env` asks for it, but
/// they do carry the URL of the request, with the path of `base-url`, in `url.path` and
/// `url.full`. The SDK would also send the headers of the global propagator to the provider.
/// Removing the three of W3C stops them, `baggage` with its application data included; a
/// propagator with other header names still gets through.
fn sdk_client(settings: &ProviderSettings) -> Result<ClientBuilder, AiError> {
    let key = api_key(settings)?.ok_or(AiError::Configuration)?;
    Ok(ClientBuilder::new()
        .api_key(key)
        .base_url(settings.base_url.as_str())
        .timeout(settings.timeout)
        .max_retries(0)
        .max_redirects(0)
        .remove_default_header("baggage")
        .remove_default_header("tracestate")
        .remove_default_header("traceparent"))
}

async fn attempt(client: &Client, params: &MessageCreateParams) -> Attempt<ChatResponse> {
    let call = async { client.beta().messages().create(params).await };
    let error = match silenced(call).await {
        Ok(reply) => return Attempt::Done(map::response(reply)),
        Err(error) => error,
    };
    match call_error(&error) {
        (error, true, after) => Attempt::Retry { error, after },
        (error, false, _) => Attempt::Done(Err(error)),
    }
}

/// The error of a failed call, whether the call may be repeated, and the wait the server asked
/// for.
fn call_error(error: &CallError) -> (AiError, bool, Option<std::time::Duration>) {
    let (error, retry) = match error {
        // The API reported an error in a successful response.
        CallError::Api(error) if error.status().is_success() => (AiError::Decode, false),
        CallError::Api(error) => {
            // The SDK gives `None` for zero, which is kept, and for a number that is too large,
            // which is a long wait.
            let header = || {
                let after = error.header("retry-after").and_then(parse_retry_after);
                after.filter(|after| !after.is_zero())
            };
            let after = error.retry_after().or_else(header);
            let (error, retry) = status_error(error.status().as_u16(), after);
            return (error, retry, after);
        }
        CallError::Timeout(_) => (AiError::Timeout, false),
        // The error of the client is found with `downcast_ref`: `source` skips a cause whose text
        // is already part of the message.
        CallError::Connection(_) => match error.downcast_ref::<HttpClientError>() {
            Some(error) => transport_error(error),
            None => (AiError::Unavailable, false),
        },
        CallError::Decode(_) => (AiError::Decode, false),
        CallError::Request(_) => (AiError::InvalidRequest, false),
        _ => (AiError::Unavailable, false),
    };
    (error, retry, None)
}

#[async_trait]
impl ChatModel for AnthropicModel {
    async fn chat(&self, chat: ChatRequest) -> Result<ChatResponse, AiError> {
        let client = self.client.as_ref().map_err(Clone::clone)?;
        let params = map::params(&self.settings, &chat)?;
        with_retries(self.settings.max_retries, || attempt(client, &params)).await
    }

    async fn stream(&self, chat: ChatRequest) -> Result<ChatStream, AiError> {
        let client = self.streaming.as_ref().map_err(Clone::clone)?;
        let params = map::params(&self.settings, &chat)?;
        let max_retries = self.settings.max_retries;
        with_retries(max_retries, || stream::open(client, &params)).await
    }

    fn kind(&self) -> &str {
        map::KIND
    }

    fn model(&self) -> Option<&str> {
        Some(&self.settings.model)
    }
}

impl fmt::Debug for AnthropicModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnthropicModel")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}
