//! [`ReqwestClient`] and its [`ClientBuilder`] (cargo feature `reqwest`, rustls only).

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::stream::unfold;
use http::HeaderValue;
use http::header::CONTENT_TYPE;

use crate::{Body, HttpClient, HttpClientError, Request, Response, StreamingResponse};

/// The default total timeout of a request: 10 seconds.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
/// The default largest accepted response body: 1 MiB.
const DEFAULT_MAX_BODY_BYTES: usize = 1_048_576;

/// The settings of a [`ReqwestClient`].
///
/// The defaults are a total timeout of 10 seconds, no separate connect timeout, a body limit
/// of 1 MiB, no redirects (a 3xx answer is returned as a response), no `User-Agent` header,
/// and the platform certificate verifier.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// use oxbloom_http_client::ClientBuilder;
///
/// let client = ClientBuilder::new()
///     .timeout(Duration::from_secs(5))
///     .connect_timeout(Duration::from_secs(2))
///     .max_body_bytes(64 * 1024)
///     .follow_redirects(3)
///     .user_agent("inventory-service/1.4")
///     .build()?;
/// # let _ = client;
/// # Ok::<(), oxbloom_http_client::HttpClientError>(())
/// ```
#[derive(Clone)]
pub struct ClientBuilder {
    timeout: Duration,
    connect_timeout: Option<Duration>,
    max_body_bytes: usize,
    follow_redirects: usize,
    user_agent: Option<String>,
    tls: Option<Arc<rustls::ClientConfig>>,
    no_proxy: bool,
}

impl Default for ClientBuilder {
    /// The same as [`ClientBuilder::new`].
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_http_client::ClientBuilder;
    ///
    /// let client = ClientBuilder::default().build()?;
    /// # let _ = client;
    /// # Ok::<(), oxbloom_http_client::HttpClientError>(())
    /// ```
    fn default() -> Self {
        Self::new()
    }
}

impl ClientBuilder {
    /// Creates a builder with the default settings.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_http_client::ClientBuilder;
    ///
    /// let client = ClientBuilder::new().build()?;
    /// # let _ = client;
    /// # Ok::<(), oxbloom_http_client::HttpClientError>(())
    /// ```
    pub fn new() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
            connect_timeout: None,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            follow_redirects: 0,
            user_agent: None,
            tls: None,
            no_proxy: false,
        }
    }

    /// Sets the total timeout of a request: connecting, sending, the response headers and
    /// the whole body must finish within it. The default is 10 seconds. A timeout set on a
    /// [`Request`] replaces it for that request.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use oxbloom_http_client::ClientBuilder;
    ///
    /// let client = ClientBuilder::new().timeout(Duration::from_secs(3)).build()?;
    /// # let _ = client;
    /// # Ok::<(), oxbloom_http_client::HttpClientError>(())
    /// ```
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets a separate timeout for opening the connection. Without it, only the total
    /// timeout applies.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use oxbloom_http_client::ClientBuilder;
    ///
    /// let client = ClientBuilder::new().connect_timeout(Duration::from_secs(1)).build()?;
    /// # let _ = client;
    /// # Ok::<(), oxbloom_http_client::HttpClientError>(())
    /// ```
    #[must_use]
    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = Some(timeout);
        self
    }

    /// Sets the largest accepted response body in bytes. The default is 1 MiB.
    ///
    /// A response whose `Content-Length` is larger is refused with
    /// [`HttpClientError::TooLarge`] before its body is read. Without a `Content-Length`,
    /// reading stops with the same error as soon as the limit is exceeded.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_http_client::ClientBuilder;
    ///
    /// let client = ClientBuilder::new().max_body_bytes(16 * 1024).build()?;
    /// # let _ = client;
    /// # Ok::<(), oxbloom_http_client::HttpClientError>(())
    /// ```
    #[must_use]
    pub fn max_body_bytes(mut self, max: usize) -> Self {
        self.max_body_bytes = max;
        self
    }

    /// Follows up to `max` redirects. The default is 0: a 3xx answer is returned as the
    /// response. When a request would need more than `max` redirects, the last 3xx answer
    /// is returned.
    ///
    /// Some redirects are never followed, and the 3xx answer is returned as if the budget
    /// had run out: a redirect from `https` to `http`, whatever its status, and a 307 or 308
    /// to another origin (scheme, host or port), because those two statuses send the method
    /// and the body again and a form body can hold a client secret, a refresh token or an
    /// authorization code. A 307 or 308 upgrade from `http` to `https` is stopped too,
    /// because the scheme differs. A `POST` answered by a cross-origin 301 or 302 becomes a
    /// `GET` without a body. A `PUT`, `PATCH` or `DELETE` keeps its method and its body on a
    /// 301 or 302, so leave redirects off (the default) for requests other than `POST` that
    /// carry a secret in the body. On a followed redirect to another origin, the
    /// `Authorization`, `Cookie`, `Cookie2`, `Proxy-Authorization` and `WWW-Authenticate`
    /// headers are removed, while other headers (for example a custom `X-Api-Key`) are kept,
    /// so do not put credentials in custom headers when redirects are on.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_http_client::ClientBuilder;
    ///
    /// let client = ClientBuilder::new().follow_redirects(5).build()?;
    /// # let _ = client;
    /// # Ok::<(), oxbloom_http_client::HttpClientError>(())
    /// ```
    #[must_use]
    pub fn follow_redirects(mut self, max: usize) -> Self {
        self.follow_redirects = max;
        self
    }

    /// Sends this `User-Agent` header with every request. By default none is sent.
    ///
    /// A value that is not a valid header value makes [`ClientBuilder::build`] fail.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_http_client::ClientBuilder;
    ///
    /// let client = ClientBuilder::new().user_agent("billing/2.0").build()?;
    /// # let _ = client;
    /// # Ok::<(), oxbloom_http_client::HttpClientError>(())
    /// ```
    #[must_use]
    pub fn user_agent(mut self, user_agent: &str) -> Self {
        self.user_agent = Some(user_agent.to_owned());
        self
    }

    /// Verifies servers with `client_config` instead of the platform certificate verifier.
    ///
    /// The configuration decides which CAs are trusted and whether a client certificate is
    /// sent, for example one built from an SSL bundle with
    /// `oxbloom_ssl::SslBundle::client_config`. A configuration with its own root store
    /// trusts only those CAs. Build it with the `aws-lc-rs` provider; the client is built
    /// once from the configuration as it is at [`ClientBuilder::build`].
    ///
    /// This client speaks HTTP/1.1 only: do not pass a configuration whose ALPN offers `h2`. When
    /// a server accepts it, the request panics inside the HTTP library. The client does not
    /// reject a configuration built on the `ring` provider, so callers must build it on
    /// `aws-lc-rs` themselves.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::sync::Arc;
    /// use oxbloom_http_client::ClientBuilder;
    /// use rustls::{ClientConfig, RootCertStore};
    ///
    /// # fn corporate_ca() -> rustls::pki_types::CertificateDer<'static> { unimplemented!() }
    /// // Trust only the corporate CA.
    /// let mut roots = RootCertStore::empty();
    /// roots.add(corporate_ca())?;
    /// let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    /// let client_config = ClientConfig::builder_with_provider(provider)
    ///     .with_safe_default_protocol_versions()?
    ///     .with_root_certificates(roots)
    ///     .with_no_client_auth();
    ///
    /// let client = ClientBuilder::new().tls(Arc::new(client_config)).build()?;
    /// # let _ = client;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn tls(mut self, client_config: Arc<rustls::ClientConfig>) -> Self {
        self.tls = Some(client_config);
        self
    }

    /// Connects to every server directly: the `HTTP_PROXY`, `HTTPS_PROXY` and `ALL_PROXY`
    /// environment variables are ignored. Without this, they apply even to loopback addresses
    /// unless `NO_PROXY` names them.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_http_client::ClientBuilder;
    ///
    /// let client = ClientBuilder::new().no_proxy().build()?;
    /// # let _ = client;
    /// # Ok::<(), oxbloom_http_client::HttpClientError>(())
    /// ```
    #[must_use]
    pub fn no_proxy(mut self) -> Self {
        self.no_proxy = true;
        self
    }

    /// Builds the client.
    ///
    /// # Errors
    ///
    /// Returns [`HttpClientError::Build`] when the settings cannot be applied, for example
    /// for a bad `User-Agent` value or when no usable TLS roots are found.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_http_client::{ClientBuilder, HttpClientError};
    ///
    /// assert!(ClientBuilder::new().build().is_ok());
    /// assert_eq!(
    ///     ClientBuilder::new().user_agent("bad\nvalue").build().unwrap_err(),
    ///     HttpClientError::Build,
    /// );
    /// ```
    pub fn build(self) -> Result<ReqwestClient, HttpClientError> {
        let mut builder = reqwest::Client::builder();
        if let Some(config) = self.tls {
            // reqwest takes the configuration by value; the clone shares the root store, the
            // verifier and the certificate resolver through their `Arc`s.
            builder = builder.tls_backend_preconfigured(Arc::unwrap_or_clone(config));
        }
        let max = self.follow_redirects;
        let redirect = if max == 0 {
            reqwest::redirect::Policy::none()
        } else {
            // `previous` holds the URLs requested so far, the first one included. Stopping
            // returns the 3xx answer instead of an error.
            reqwest::redirect::Policy::custom(move |attempt| {
                let unsafe_hop = attempt
                    .previous()
                    .last()
                    .is_some_and(|prev| must_stop(prev, attempt.url(), attempt.status()));
                if unsafe_hop || attempt.previous().len() > max {
                    attempt.stop()
                } else {
                    attempt.follow()
                }
            })
        };
        builder = builder.redirect(redirect).referer(false);
        if let Some(connect) = self.connect_timeout {
            builder = builder.connect_timeout(connect);
        }
        if let Some(user_agent) = self.user_agent {
            builder = builder.user_agent(user_agent);
        }
        if self.no_proxy {
            builder = builder.no_proxy();
        }
        let client = builder.build().map_err(|_| HttpClientError::Build)?;
        Ok(ReqwestClient {
            client,
            timeout: self.timeout,
            max_body_bytes: self.max_body_bytes,
            follows_redirects: max > 0,
        })
    }
}

impl fmt::Debug for ClientBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientBuilder")
            .field("timeout", &self.timeout)
            .field("connect_timeout", &self.connect_timeout)
            .field("max_body_bytes", &self.max_body_bytes)
            .field("follow_redirects", &self.follow_redirects)
            .field("custom_tls", &self.tls.is_some())
            .field("no_proxy", &self.no_proxy)
            .finish_non_exhaustive()
    }
}

/// An [`HttpClient`] over `reqwest` with rustls (`aws-lc-rs`, never `ring`), built with a
/// [`ClientBuilder`].
///
/// Behavior: the `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` and `NO_PROXY` environment
/// variables are honored (read when the client is built) unless [`ClientBuilder::no_proxy`] is
/// set; there is no cookie store; no
/// `Referer` header is sent; the body is read incrementally within the size limit; a
/// timeout is [`HttpClientError::Timeout`]; a bad URL, or a URL whose scheme is not `http`
/// or `https` (for example `file:` or `ftp:`), is [`HttpClientError::InvalidRequest`], and so
/// is a followed redirect whose `Location` is malformed or not `http`/`https`; a connection that
/// could not be opened is [`HttpClientError::Connect`]; every other transport failure is
/// [`HttpClientError::Network`]. A client that follows redirects never reports `Connect`,
/// because the connection that failed may belong to a later hop, after the request was already
/// sent: it reports `Network`. Credentials in the URL
/// (`https://user:password@host/`) are turned into a `Basic` authorization header; prefer
/// headers. Clones share one connection pool.
///
/// # Examples
///
/// ```no_run
/// use oxbloom_http_client::{ClientBuilder, HttpClient, Request};
///
/// # async fn demo() -> Result<(), oxbloom_http_client::HttpClientError> {
/// let client = ClientBuilder::new().build()?;
/// let response = client
///     .execute(Request::get("https://api.example.test/status").header("accept", "application/json"))
///     .await?
///     .error_for_status()?;
/// let status: serde_json::Value = response.json()?;
/// # let _ = status;
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct ReqwestClient {
    client: reqwest::Client,
    timeout: Duration,
    max_body_bytes: usize,
    follows_redirects: bool,
}

impl ReqwestClient {
    /// Sends the request and reads the response within the size limit.
    fn builder(&self, request: &Request) -> Result<reqwest::RequestBuilder, HttpClientError> {
        let mut builder = self
            .client
            .request(request.method(), request.url())
            .headers(request.headers().clone());
        if let Some((bytes, content_type)) = encode(request.body_ref())? {
            if let Some(content_type) = content_type
                && !request.headers().contains_key(CONTENT_TYPE)
            {
                builder = builder.header(CONTENT_TYPE, HeaderValue::from_static(content_type));
            }
            builder = builder.body(bytes);
        }
        Ok(builder)
    }

    /// The response, unless it already declares a body over the limit.
    async fn start(
        &self,
        builder: reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, HttpClientError> {
        let response = builder.send().await.map_err(|e| self.map_error(e))?;
        if response
            .content_length()
            .is_some_and(|len| len > self.max_body_bytes as u64)
        {
            return Err(HttpClientError::TooLarge);
        }
        Ok(response)
    }

    async fn send(&self, request: Request, timeout: Duration) -> Result<Response, HttpClientError> {
        // reqwest's own timeout, per request: a client-level one would cut a stream.
        let builder = self.builder(&request)?.timeout(timeout);
        let mut response = self.start(builder).await?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| self.map_error(e))? {
            if body.len() + chunk.len() > self.max_body_bytes {
                return Err(HttpClientError::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Response::new(
            response.status(),
            response.headers().clone(),
            body,
        ))
    }

    /// The next chunk of a streamed body, within `idle`. `received` counts the whole body.
    async fn next_chunk(
        &self,
        response: &mut reqwest::Response,
        idle: Duration,
        received: &mut usize,
    ) -> Result<Option<Bytes>, HttpClientError> {
        let chunk = tokio::time::timeout(idle, response.chunk())
            .await
            .map_err(|_| HttpClientError::Timeout)?
            .map_err(|e| self.map_error(e))?;
        if let Some(chunk) = &chunk {
            *received = received.saturating_add(chunk.len());
            if *received > self.max_body_bytes {
                return Err(HttpClientError::TooLarge);
            }
        }
        Ok(chunk)
    }

    fn map_error(&self, error: reqwest::Error) -> HttpClientError {
        if error.is_timeout() {
            HttpClientError::Timeout
        } else if error.is_builder() {
            HttpClientError::InvalidRequest
        } else if error.is_connect() && !self.follows_redirects {
            // With redirects on, the refused connection may be that of a later hop.
            HttpClientError::Connect
        } else {
            HttpClientError::Network
        }
    }
}

/// Whether a redirect from `prev` to `next` with `status` must not be followed, so that the
/// 3xx answer is returned instead.
///
/// A hop from `https` to `http` is never followed, whatever the status. A 307 or 308 to
/// another origin (scheme, host or port) is not followed either, because those statuses make
/// the client send the method and the body again, and a form body can carry a client secret,
/// a refresh token or an authorization code. A 301, 302 or 303 to another origin is
/// followed. This function cannot see the method: the redirect machinery turns only a `POST`
/// into a `GET` without a body on a 301 or 302, while `PUT`, `PATCH` and `DELETE` keep their
/// method and body.
fn must_stop(prev: &reqwest::Url, next: &reqwest::Url, status: http::StatusCode) -> bool {
    if prev.scheme() == "https" && next.scheme() == "http" {
        return true;
    }
    let cross_origin = prev.scheme() != next.scheme()
        || prev.host_str() != next.host_str()
        || prev.port_or_known_default() != next.port_or_known_default();
    cross_origin
        && matches!(
            status,
            http::StatusCode::TEMPORARY_REDIRECT | http::StatusCode::PERMANENT_REDIRECT
        )
}

/// The bytes of an encoded body and the content type that goes with them, if any.
type Encoded = (Vec<u8>, Option<&'static str>);

/// Encodes a body, or returns `None` for no body.
fn encode(body: &Body) -> Result<Option<Encoded>, HttpClientError> {
    Ok(match body {
        Body::Empty => None,
        Body::Bytes(bytes) => Some((bytes.clone(), None)),
        Body::Form(pairs) => {
            let encoded = form_urlencoded::Serializer::new(String::new())
                .extend_pairs(pairs)
                .finish();
            Some((
                encoded.into_bytes(),
                Some("application/x-www-form-urlencoded"),
            ))
        }
        #[cfg(feature = "json")]
        Body::Json(value) => Some((
            serde_json::to_vec(value).map_err(|_| HttpClientError::InvalidRequest)?,
            Some("application/json"),
        )),
    })
}

#[async_trait]
impl HttpClient for ReqwestClient {
    async fn execute(&self, request: Request) -> Result<Response, HttpClientError> {
        request.validate()?;
        let timeout = request.timeout_value().unwrap_or(self.timeout);
        // reqwest's own timeout covers the whole exchange; this outer deadline is a backstop
        // so a slow-drip body can never outlive it.
        tokio::time::timeout(timeout, self.send(request, timeout))
            .await
            .unwrap_or(Err(HttpClientError::Timeout))
    }

    async fn execute_stream(&self, request: Request) -> Result<StreamingResponse, HttpClientError> {
        request.validate()?;
        let timeout = request.timeout_value().unwrap_or(self.timeout);
        let idle = request.idle_timeout_value().unwrap_or(self.timeout);
        let builder = self.builder(&request)?;
        let response = tokio::time::timeout(timeout, self.start(builder))
            .await
            .unwrap_or(Err(HttpClientError::Timeout))?;
        let status = response.status();
        let headers = response.headers().clone();
        let state = Some((self.clone(), response, 0));
        let body = unfold(state, move |state| async move {
            let (client, mut response, mut received) = state?;
            match client.next_chunk(&mut response, idle, &mut received).await {
                Ok(Some(chunk)) => Some((Ok(chunk), Some((client, response, received)))),
                Ok(None) => None,
                Err(error) => Some((Err(error), None)),
            }
        });
        Ok(StreamingResponse::new(status, headers, Box::pin(body)))
    }
}

impl fmt::Debug for ReqwestClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReqwestClient")
            .field("timeout", &self.timeout)
            .field("max_body_bytes", &self.max_body_bytes)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::must_stop;
    use http::StatusCode;

    fn url(text: &str) -> reqwest::Url {
        reqwest::Url::parse(text).unwrap()
    }

    #[test]
    fn a_downgrade_to_http_is_stopped_whatever_the_status() {
        for status in [
            StatusCode::MOVED_PERMANENTLY,
            StatusCode::FOUND,
            StatusCode::SEE_OTHER,
            StatusCode::TEMPORARY_REDIRECT,
            StatusCode::PERMANENT_REDIRECT,
        ] {
            assert!(must_stop(
                &url("https://auth.example.test/token"),
                &url("http://auth.example.test/token"),
                status
            ));
        }
    }

    #[test]
    fn a_cross_origin_307_or_308_is_stopped() {
        let prev = url("https://auth.example.test/token");
        for next in [
            "https://other.example.test/token",
            "https://auth.example.test:8443/token",
        ] {
            assert!(must_stop(&prev, &url(next), StatusCode::TEMPORARY_REDIRECT));
            assert!(must_stop(&prev, &url(next), StatusCode::PERMANENT_REDIRECT));
        }
    }

    #[test]
    fn a_cross_origin_301_302_303_and_any_same_origin_redirect_are_followed() {
        let prev = url("https://auth.example.test/token");
        let other = url("https://other.example.test/token");
        for status in [
            StatusCode::MOVED_PERMANENTLY,
            StatusCode::FOUND,
            StatusCode::SEE_OTHER,
        ] {
            assert!(!must_stop(&prev, &other, status));
        }
        // An explicit default port is the same origin.
        let same = url("https://auth.example.test:443/v2/token");
        assert!(!must_stop(&prev, &same, StatusCode::TEMPORARY_REDIRECT));
        assert!(!must_stop(&prev, &same, StatusCode::PERMANENT_REDIRECT));
        // An upgrade from http to https is another origin, so a 307 is stopped, a 302 is not.
        let plain = url("http://auth.example.test/token");
        assert!(must_stop(&plain, &prev, StatusCode::TEMPORARY_REDIRECT));
        assert!(!must_stop(&plain, &prev, StatusCode::FOUND));
    }
}
