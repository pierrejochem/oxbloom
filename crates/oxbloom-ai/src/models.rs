use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::error::Error;
use std::fmt;
use std::sync::Arc;
use std::time::Instant;

use std::pin::Pin;
use std::task::{Context, Poll};

use async_trait::async_trait;
use futures_core::Stream;
use tracing::field::{Empty, debug};
use tracing::{Instrument, Span, info_span};

use crate::chat::shown_model;
use crate::{AiError, ChatEvent, ChatModel, ChatRequest, ChatResponse, ChatStream, NamedChatModel};

/// The name of the provider configured at `ai.*`.
pub const DEFAULT_PROVIDER: &str = "default";

/// Two providers have the same name.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DuplicateName {
    /// The name that was given twice.
    pub name: String,
}

impl fmt::Display for DuplicateName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "two AI providers have the name `{}`", self.name)
    }
}

impl Error for DuplicateName {}

/// The models of an application, selected by name.
///
/// Each call through a model of the registry runs in the span `ai.chat` with the target
/// `oxbloom::ai`: provider name, kind, model, token counts, stop reason, the kind of an `error`
/// and `duration_ms`, no content. The duration includes the retries and the waits between them; a
/// call that is dropped has none.
///
/// ```
/// use std::sync::Arc;
/// # use async_trait::async_trait;
/// use oxbloom_ai::{
///     AiError, AiModels, ChatModel, ChatRequest, ChatResponse, DEFAULT_PROVIDER, NamedChatModel,
/// };
///
/// # struct Local;
/// # #[async_trait]
/// # impl ChatModel for Local {
/// #     async fn chat(&self, _: ChatRequest) -> Result<ChatResponse, AiError> {
/// #         Err(AiError::Unsupported)
/// #     }
/// # }
/// let models = AiModels::new(vec![NamedChatModel::new(DEFAULT_PROVIDER, Arc::new(Local))])?;
/// assert!(models.default_model().is_some());
/// # Ok::<(), oxbloom_ai::DuplicateName>(())
/// ```
#[non_exhaustive]
pub struct AiModels {
    models: BTreeMap<String, Arc<dyn ChatModel>>,
}

impl AiModels {
    /// A registry of `models`. A name that occurs twice is refused.
    ///
    /// ```
    /// use oxbloom_ai::AiModels;
    ///
    /// let models = AiModels::new(Vec::new())?;
    /// assert_eq!(models.names().count(), 0);
    /// # Ok::<(), oxbloom_ai::DuplicateName>(())
    /// ```
    pub fn new(models: Vec<NamedChatModel>) -> Result<Self, DuplicateName> {
        let mut by_name = BTreeMap::new();
        for NamedChatModel { name, model } in models {
            match by_name.entry(name) {
                Entry::Occupied(entry) => {
                    let name = entry.key().clone();
                    return Err(DuplicateName { name });
                }
                Entry::Vacant(entry) => {
                    let provider = entry.key().clone();
                    let traced: Arc<dyn ChatModel> = Arc::new(Traced { provider, model });
                    entry.insert(traced);
                }
            }
        }
        Ok(Self { models: by_name })
    }

    /// The model with this name.
    ///
    /// ```
    /// use oxbloom_ai::AiModels;
    ///
    /// assert!(AiModels::new(Vec::new())?.get("local").is_none());
    /// # Ok::<(), oxbloom_ai::DuplicateName>(())
    /// ```
    pub fn get(&self, name: &str) -> Option<Arc<dyn ChatModel>> {
        self.models.get(name).cloned()
    }

    /// The model with the name [`DEFAULT_PROVIDER`].
    ///
    /// ```
    /// use oxbloom_ai::AiModels;
    ///
    /// assert!(AiModels::new(Vec::new())?.default_model().is_none());
    /// # Ok::<(), oxbloom_ai::DuplicateName>(())
    /// ```
    pub fn default_model(&self) -> Option<Arc<dyn ChatModel>> {
        self.get(DEFAULT_PROVIDER)
    }

    /// The names of the models, sorted.
    ///
    /// ```
    /// use oxbloom_ai::AiModels;
    ///
    /// assert_eq!(AiModels::new(Vec::new())?.names().next(), None);
    /// # Ok::<(), oxbloom_ai::DuplicateName>(())
    /// ```
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.models.keys().map(String::as_str)
    }
}

impl fmt::Debug for AiModels {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AiModels")
            .field("names", &self.models.keys())
            .finish()
    }
}

/// A model of the registry: each call gets a span.
struct Traced {
    provider: String,
    model: Arc<dyn ChatModel>,
}

impl Traced {
    /// The span of a call, and whether the model of the request is already known.
    fn span(&self, request: &ChatRequest) -> (Span, bool) {
        let span = info_span!(
            target: "oxbloom::ai",
            "ai.chat",
            provider = self.provider.as_str(),
            kind = self.model.kind(),
            model = Empty,
            input_tokens = Empty,
            output_tokens = Empty,
            stop_reason = Empty,
            error = Empty,
            duration_ms = Empty,
        );
        let asked = request.model.as_deref().or(self.model.model());
        if let Some(model) = asked {
            span.record("model", shown_model(model));
        }
        (span, asked.is_some())
    }
}

pub(crate) fn record_duration(span: &Span, start: Instant) {
    let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    span.record("duration_ms", duration_ms);
}

fn record_response(span: &Span, asked_known: bool, response: &ChatResponse) {
    if !asked_known {
        span.record("model", shown_model(&response.model));
    }
    span.record("input_tokens", response.usage.input_tokens);
    span.record("output_tokens", response.usage.output_tokens);
    span.record("stop_reason", debug(response.stop_reason));
}

#[async_trait]
impl ChatModel for Traced {
    async fn chat(&self, request: ChatRequest) -> Result<ChatResponse, AiError> {
        let (span, asked_known) = self.span(&request);
        let start = Instant::now();
        let result = self.model.chat(request).instrument(span.clone()).await;
        record_duration(&span, start);
        match &result {
            Ok(response) => record_response(&span, asked_known, response),
            Err(error) => {
                span.record("error", error.kind());
            }
        }
        result
    }

    async fn stream(&self, request: ChatRequest) -> Result<ChatStream, AiError> {
        let (span, asked_known) = self.span(&request);
        let mut traced = TracedStream {
            inner: None,
            span: span.clone(),
            asked_known,
            start: Instant::now(),
            ended: false,
        };
        match self.model.stream(request).instrument(span).await {
            Ok(inner) => traced.inner = Some(inner),
            Err(error) => {
                traced.end(Err(&error));
                return Err(error);
            }
        }
        Ok(ChatStream::new(traced))
    }

    fn kind(&self) -> &str {
        self.model.kind()
    }

    fn model(&self) -> Option<&str> {
        self.model.model()
    }
}

/// A stream inside its span, which ends with the stream.
struct TracedStream {
    inner: Option<ChatStream>,
    span: Span,
    asked_known: bool,
    start: Instant,
    ended: bool,
}

impl TracedStream {
    fn end(&mut self, result: Result<&ChatResponse, &AiError>) {
        record_duration(&self.span, self.start);
        match result {
            Ok(response) => record_response(&self.span, self.asked_known, response),
            Err(error) => {
                self.span.record("error", error.kind());
            }
        }
        self.ended = true;
    }
}

impl Stream for TracedStream {
    type Item = Result<ChatEvent, AiError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        let Some(inner) = this.inner.as_mut() else {
            return Poll::Ready(None);
        };
        let item = this.span.in_scope(|| Pin::new(inner).poll_next(cx));
        match &item {
            Poll::Ready(Some(Ok(ChatEvent::End(response)))) => this.end(Ok(response)),
            Poll::Ready(Some(Err(error))) => this.end(Err(error)),
            _ => {}
        }
        item
    }
}

impl Drop for TracedStream {
    fn drop(&mut self) {
        // Only a stream that was opened can be cancelled.
        if !self.ended && self.inner.is_some() {
            record_duration(&self.span, self.start);
            self.span.record("error", "cancelled");
        }
        let inner = self.inner.take();
        self.span.in_scope(|| drop(inner));
    }
}
