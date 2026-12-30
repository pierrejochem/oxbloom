use std::fmt;
use std::pin::Pin;

use bytes::Bytes;
use futures_core::Stream;
use http::{HeaderMap, StatusCode};

use crate::HttpClientError;

/// The body of a [`StreamingResponse`]: the chunks in the order they arrive. An error is the
/// last item. Dropping it cancels the request.
///
/// # Examples
///
/// ```
/// use oxbloom_http_client::ByteStream;
///
/// let empty: ByteStream = Box::pin(futures_util::stream::empty());
/// ```
pub type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, HttpClientError>> + Send>>;

/// A response whose body is read while it arrives, from
/// [`HttpClient::execute_stream`](crate::HttpClient::execute_stream). A status that is not 2xx
/// is a normal response. Its `Debug` shows the status only.
///
/// # Examples
///
/// ```
/// use oxbloom_http_client::StreamingResponse;
///
/// let body = Box::pin(futures_util::stream::empty());
/// let response = StreamingResponse::new(http::StatusCode::OK, http::HeaderMap::new(), body);
/// assert_eq!(response.status(), http::StatusCode::OK);
/// ```
#[non_exhaustive]
pub struct StreamingResponse {
    status: StatusCode,
    headers: HeaderMap,
    body: ByteStream,
}

impl StreamingResponse {
    /// A response of a client implementation or a test.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_http_client::StreamingResponse;
    ///
    /// let body = Box::pin(futures_util::stream::empty());
    /// StreamingResponse::new(http::StatusCode::OK, http::HeaderMap::new(), body);
    /// ```
    pub fn new(status: StatusCode, headers: HeaderMap, body: ByteStream) -> Self {
        Self {
            status,
            headers,
            body,
        }
    }

    /// The status.
    ///
    /// # Examples
    ///
    /// ```
    /// # use oxbloom_http_client::StreamingResponse;
    /// # let body = Box::pin(futures_util::stream::empty());
    /// let response = StreamingResponse::new(http::StatusCode::OK, http::HeaderMap::new(), body);
    /// assert!(response.status().is_success());
    /// ```
    pub fn status(&self) -> StatusCode {
        self.status
    }

    /// The headers.
    ///
    /// # Examples
    ///
    /// ```
    /// # use oxbloom_http_client::StreamingResponse;
    /// # let body = Box::pin(futures_util::stream::empty());
    /// let response = StreamingResponse::new(http::StatusCode::OK, http::HeaderMap::new(), body);
    /// assert!(response.headers().is_empty());
    /// ```
    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// The body.
    ///
    /// # Examples
    ///
    /// ```
    /// # use oxbloom_http_client::StreamingResponse;
    /// # let body = Box::pin(futures_util::stream::empty());
    /// let response = StreamingResponse::new(http::StatusCode::OK, http::HeaderMap::new(), body);
    /// let chunks = response.into_body();
    /// ```
    pub fn into_body(self) -> ByteStream {
        self.body
    }
}

impl fmt::Debug for StreamingResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamingResponse")
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}
