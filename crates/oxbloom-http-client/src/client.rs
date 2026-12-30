use async_trait::async_trait;

use crate::{HttpClientError, Request, Response, StreamingResponse};

/// Sends a [`Request`] and returns the [`Response`].
///
/// The trait is object safe, so applications hold an `Arc<dyn HttpClient>`. A status that is
/// not 2xx is returned as a normal response, not as an error.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
/// use oxbloom_http_client::{HttpClient, HttpClientError, Request, Response};
///
/// struct Stub;
///
/// #[async_trait::async_trait]
/// impl HttpClient for Stub {
///     async fn execute(&self, _request: Request) -> Result<Response, HttpClientError> {
///         Ok(Response::new(http::StatusCode::OK, http::HeaderMap::new(), b"ok".to_vec()))
///     }
/// }
///
/// let client: Arc<dyn HttpClient> = Arc::new(Stub);
/// let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
/// let response = rt.block_on(client.execute(Request::get("https://api.example.test/")))?;
/// assert_eq!(response.text()?, "ok");
/// # Ok::<(), HttpClientError>(())
/// ```
#[async_trait]
pub trait HttpClient: Send + Sync {
    /// Sends the request.
    ///
    /// # Errors
    ///
    /// Returns an [`HttpClientError`] when the request cannot be completed.
    async fn execute(&self, request: Request) -> Result<Response, HttpClientError>;

    /// Sends the request and returns as soon as the response headers are there; the body is
    /// read while it arrives. The request timeout limits the wait for the headers only, and
    /// [`Request::idle_timeout`] each wait for data.
    ///
    /// A client that does not implement this returns [`HttpClientError::Unsupported`]; it never
    /// reads the whole body and hands it out as a stream.
    ///
    /// # Errors
    ///
    /// Returns an [`HttpClientError`] when the request cannot be completed.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_http_client::{HttpClient, HttpClientError, Request, Response};
    ///
    /// struct Buffered;
    ///
    /// #[async_trait::async_trait]
    /// impl HttpClient for Buffered {
    ///     async fn execute(&self, _request: Request) -> Result<Response, HttpClientError> {
    ///         Err(HttpClientError::Network)
    ///     }
    /// }
    ///
    /// # let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    /// let request = Request::get("https://api.example.test/");
    /// let error = rt.block_on(Buffered.execute_stream(request)).unwrap_err();
    /// assert_eq!(error, HttpClientError::Unsupported);
    /// ```
    async fn execute_stream(&self, request: Request) -> Result<StreamingResponse, HttpClientError> {
        drop(request);
        Err(HttpClientError::Unsupported)
    }
}
