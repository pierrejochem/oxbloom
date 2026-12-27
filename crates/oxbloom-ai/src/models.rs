use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::error::Error;
use std::fmt;
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use tracing::field::{Empty, debug};
use tracing::{Instrument, info_span};

use crate::chat::shown_model;
use crate::{AiError, ChatModel, ChatRequest, ChatResponse, NamedChatModel};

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

#[async_trait]
impl ChatModel for Traced {
    async fn chat(&self, request: ChatRequest) -> Result<ChatResponse, AiError> {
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
        let asked_known = asked.is_some();
        if let Some(model) = asked {
            span.record("model", shown_model(model));
        }
        let start = Instant::now();
        let result = self.model.chat(request).instrument(span.clone()).await;
        let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        span.record("duration_ms", duration_ms);
        match &result {
            Ok(response) => {
                if !asked_known {
                    span.record("model", shown_model(&response.model));
                }
                span.record("input_tokens", response.usage.input_tokens);
                span.record("output_tokens", response.usage.output_tokens);
                span.record("stop_reason", debug(response.stop_reason));
            }
            Err(error) => {
                span.record("error", error.kind());
            }
        }
        result
    }

    fn kind(&self) -> &str {
        self.model.kind()
    }

    fn model(&self) -> Option<&str> {
        self.model.model()
    }
}
