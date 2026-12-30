use std::fmt;
use std::future::poll_fn;
use std::pin::Pin;
use std::task::{Context, Poll};

use futures_core::Stream;

use crate::{AiError, ChatResponse, ContentPart};

/// One item of a [`ChatStream`]. Its `Debug` never shows text of the answer.
///
/// # Examples
///
/// ```
/// use oxbloom_ai::ChatEvent;
///
/// let event = ChatEvent::Text("Hel".to_owned());
/// if let ChatEvent::Text(piece) = &event {
///     print!("{piece}");
/// }
/// assert_eq!(format!("{event:?}"), "Text { len: 3 }");
/// ```
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub enum ChatEvent {
    /// A piece of the answer.
    Text(String),
    /// A complete block that only one provider understands.
    Part(ContentPart),
    /// The whole answer with stop reason, usage and model; the last item.
    End(ChatResponse),
}

impl fmt::Debug for ChatEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(text) => f.debug_struct("Text").field("len", &text.len()).finish(),
            Self::Part(part) => f.debug_tuple("Part").field(part).finish(),
            Self::End(response) => f.debug_tuple("End").field(response).finish(),
        }
    }
}

type Source = Pin<Box<dyn Stream<Item = Result<ChatEvent, AiError>> + Send>>;

/// The answer of a model while it is written, from
/// [`ChatModel::stream`](crate::ChatModel::stream). The last item is [`ChatEvent::End`] or an
/// error; a source that stops before that gives [`AiError::Unavailable`], so a cut-off answer
/// never looks complete. Dropping it cancels the request.
///
/// # Examples
///
/// ```
/// use oxbloom_ai::{AiError, ChatEvent, ChatStream};
///
/// # tokio::runtime::Builder::new_current_thread().build()?.block_on(async {
/// let cut_off = [Ok(ChatEvent::Text("Hel".to_owned()))];
/// let mut stream = ChatStream::new(futures_util::stream::iter(cut_off));
/// assert!(matches!(stream.next().await, Some(Ok(ChatEvent::Text(_)))));
/// assert_eq!(stream.next().await, Some(Err(AiError::Unavailable)));
/// assert_eq!(stream.next().await, None);
/// # });
/// # Ok::<(), std::io::Error>(())
/// ```
#[must_use = "dropping it cancels the request"]
pub struct ChatStream {
    /// `None` after the last item.
    source: Option<Source>,
}

impl ChatStream {
    /// The stream of a model of your own.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_ai::{ChatEvent, ChatStream};
    ///
    /// let events = [Ok(ChatEvent::Text("Hi".to_owned()))];
    /// let stream = ChatStream::new(futures_util::stream::iter(events));
    /// ```
    pub fn new(source: impl Stream<Item = Result<ChatEvent, AiError>> + Send + 'static) -> Self {
        Self {
            source: Some(Box::pin(source)),
        }
    }

    /// The next event, or `None` after the last one. The same as the `Stream` implementation,
    /// without a stream extension trait.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_ai::{ChatModel, ChatRequest, ChatEvent, AiError};
    ///
    /// async fn print(model: &dyn ChatModel) -> Result<(), AiError> {
    ///     let mut stream = model.stream(ChatRequest::user("Hi")).await?;
    ///     while let Some(event) = stream.next().await {
    ///         if let ChatEvent::Text(piece) = event? {
    ///             print!("{piece}");
    ///         }
    ///     }
    ///     Ok(())
    /// }
    /// ```
    pub async fn next(&mut self) -> Option<Result<ChatEvent, AiError>> {
        poll_fn(|cx| Pin::new(&mut *self).poll_next(cx)).await
    }
}

impl Stream for ChatStream {
    type Item = Result<ChatEvent, AiError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let Some(source) = self.source.as_mut() else {
            return Poll::Ready(None);
        };
        let item = match source.as_mut().poll_next(cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(item) => item.unwrap_or(Err(AiError::Unavailable)),
        };
        if matches!(item, Ok(ChatEvent::End(_)) | Err(_)) {
            self.source = None;
        }
        Poll::Ready(Some(item))
    }
}

impl fmt::Debug for ChatStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatStream")
            .field("open", &self.source.is_some())
            .finish()
    }
}
