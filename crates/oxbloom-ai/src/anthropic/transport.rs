//! The transport of the SDK over `oxbloom-http-client`.

use std::future::poll_fn;
use std::sync::Arc;
use std::time::Duration;

use ::anthropic::transport::{self, AttemptOptions, TransportError, http};
use futures_util::stream;
use oxbloom_http_client::{Body, ByteStream, HttpClient, HttpClientError, Request};
use url::{Origin, Url};

use super::quiet::audible;

/// Sends the requests of the SDK through `client`, to the origin of the base URL only: each one
/// carries the key.
pub(super) struct Transport {
    origin: Origin,
    client: Arc<dyn HttpClient>,
    /// The limits of a reply that is read while it arrives; `None` reads it whole.
    stream: Option<Limits>,
}

#[derive(Clone, Copy)]
struct Limits {
    /// The longest wait for more data.
    idle: Duration,
    /// The longest body, also for a client that has no limit of its own.
    max_bytes: usize,
}

impl Transport {
    /// `None` if `base_url` is not a URL.
    pub(super) fn new(base_url: &str, client: Arc<dyn HttpClient>) -> Option<Self> {
        let origin = Url::parse(base_url).ok()?.origin();
        Some(Self {
            origin,
            client,
            stream: None,
        })
    }

    /// A transport that returns the body of a reply while it arrives.
    pub(super) fn streaming(
        base_url: &str,
        client: Arc<dyn HttpClient>,
        idle: Duration,
        max_bytes: usize,
    ) -> Option<Self> {
        let mut transport = Self::new(base_url, client)?;
        transport.stream = Some(Limits { idle, max_bytes });
        Some(transport)
    }

    /// The request for the client, with every header of `request`.
    fn request(
        &self,
        request: http::Request<transport::Body>,
        options: &AttemptOptions,
    ) -> Result<Request, TransportError> {
        let (head, body) = request.into_parts();
        // The check reads the very string that is sent.
        let url = head.uri.to_string();
        if !Url::parse(&url).is_ok_and(|url| url.origin() == self.origin) {
            return Err(TransportError::other(
                "the request does not go to the origin of the base URL",
            ));
        }
        let body = body
            .try_into_bytes()
            .map_err(|_| TransportError::other("the request body is not in memory"))?;
        let mut request = Request::new(head.method, url).body(Body::Bytes(body.into()));
        if let Some(timeout) = options.timeout {
            request = request.timeout(timeout);
        }
        for name in head.headers.keys() {
            // `set_header` replaces, so the values of a repeated header are joined.
            let values: Result<Vec<_>, _> = head
                .headers
                .get_all(name)
                .iter()
                .map(|value| value.to_str())
                .collect();
            let value = values
                .map_err(|_| HttpClientError::InvalidRequest)
                .map_err(TransportError::other)?
                .join(", ");
            request
                .set_header(name.as_str(), &value)
                .map_err(TransportError::other)?;
        }
        Ok(request)
    }
}

impl transport::HttpClient for Transport {
    async fn send(
        &self,
        request: http::Request<transport::Body>,
        options: AttemptOptions,
    ) -> Result<http::Response<transport::Body>, TransportError> {
        let mut request = self.request(request, &options)?;
        // The SDK runs silenced; the client of the application does not.
        let (status, headers, body) = match self.stream {
            None => {
                let reply = audible(self.client.execute(request))
                    .await
                    .map_err(transport_failure)?;
                let body = reply.bytes().to_vec().into();
                (reply.status(), reply.headers().clone(), body)
            }
            Some(limits) => {
                request = request.idle_timeout(limits.idle);
                let reply = audible(self.client.execute_stream(request))
                    .await
                    .map_err(transport_failure)?;
                let (status, headers) = (reply.status(), reply.headers().clone());
                (status, headers, chunks(reply.into_body(), limits.max_bytes))
            }
        };
        let mut response = http::Response::new(body);
        *response.status_mut() = status;
        *response.headers_mut() = headers;
        Ok(response)
    }
}

fn transport_failure(error: HttpClientError) -> TransportError {
    match error {
        HttpClientError::Connect => TransportError::connect(error),
        HttpClientError::Timeout => TransportError::timeout(error),
        _ => TransportError::other(error),
    }
}

/// The body for the SDK: the chunks of the client, at most `max_bytes` of them, each read with
/// the subscriber of the caller.
fn chunks(body: ByteStream, max_bytes: usize) -> transport::Body {
    let start = Some((body, max_bytes));
    transport::Body::from_stream(stream::unfold(start, async |state| {
        let (mut body, left) = state?;
        let chunk = audible(poll_fn(|cx| body.as_mut().poll_next(cx))).await?;
        Some(match chunk {
            Ok(bytes) => match left.checked_sub(bytes.len()) {
                Some(left) => (Ok(bytes), Some((body, left))),
                None => (Err(HttpClientError::TooLarge), None),
            },
            Err(error) => (Err(error), None),
        })
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use ::anthropic::transport::{AttemptOptions, Body, HttpClient as _, http};
    use async_trait::async_trait;
    use oxbloom_http_client::{HttpClient, HttpClientError, Request, Response};

    use super::Transport;

    /// Counts the requests and answers each with an empty 200.
    #[derive(Default)]
    struct Counting(AtomicUsize);

    #[async_trait]
    impl HttpClient for Counting {
        async fn execute(&self, _: Request) -> Result<Response, HttpClientError> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(Response::new(
                http::StatusCode::OK,
                http::HeaderMap::new(),
                Vec::new(),
            ))
        }
    }

    #[tokio::test]
    async fn refuses_another_host_scheme_or_port() {
        let client = Arc::new(Counting::default());
        let transport = Transport::new("https://api.example/x", client.clone()).unwrap();
        let send = async |url: &str| {
            let request = http::Request::post(url).body(Body::empty()).unwrap();
            transport.send(request, AttemptOptions::default()).await
        };
        for url in [
            "https://other.example/v1/messages",
            "https://api.example.other.example/v1/messages",
            "https://api.example@other.example/v1/messages",
            "http://api.example/v1/messages",
            "https://api.example:8443/v1/messages",
            "/v1/messages",
        ] {
            assert!(send(url).await.is_err(), "{url}");
        }
        assert_eq!(client.0.load(Ordering::Relaxed), 0);

        for url in ["https://api.example/v1", "https://api.example:443/v1"] {
            assert!(send(url).await.is_ok(), "{url}");
        }
        assert_eq!(client.0.load(Ordering::Relaxed), 2);
    }
}
