//! Turning texts into vectors: the trait, its types and the registry of providers.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::error::Error;
use std::fmt;
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use tracing::field::Empty;
use tracing::{Instrument, info_span};

use crate::chat::shown_model;
use crate::models::record_duration;
use crate::{AiError, DEFAULT_PROVIDER, Usage};

/// The texts to turn into vectors.
///
/// The `Debug` output shows the number of texts, never their content.
///
/// # Examples
///
/// ```
/// use oxbloom_ai::EmbeddingRequest;
///
/// let request = EmbeddingRequest::new(["a cat", "a dog"]).dimensions(256);
/// assert_eq!(request.inputs.len(), 2);
/// assert!(!format!("{request:?}").contains("cat"));
/// ```
#[derive(Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct EmbeddingRequest {
    /// The texts. An empty one is refused by the adapters.
    pub inputs: Vec<String>,
    /// The model, instead of the one of the provider.
    pub model: Option<String>,
    /// The length of the vectors, for models that can shorten them.
    pub dimensions: Option<u32>,
}

impl EmbeddingRequest {
    /// A request for `inputs`.
    ///
    /// ```
    /// use oxbloom_ai::EmbeddingRequest;
    ///
    /// assert_eq!(EmbeddingRequest::new(["x"]).inputs, ["x"]);
    /// ```
    pub fn new(inputs: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            inputs: inputs.into_iter().map(Into::into).collect(),
            model: None,
            dimensions: None,
        }
    }

    /// With `model` instead of the one of the provider.
    ///
    /// ```
    /// use oxbloom_ai::EmbeddingRequest;
    ///
    /// let request = EmbeddingRequest::new(["x"]).model("m");
    /// assert_eq!(request.model.as_deref(), Some("m"));
    /// ```
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// With vectors of this length.
    ///
    /// ```
    /// use oxbloom_ai::EmbeddingRequest;
    ///
    /// assert_eq!(EmbeddingRequest::new(["x"]).dimensions(8).dimensions, Some(8));
    /// ```
    pub fn dimensions(mut self, dimensions: u32) -> Self {
        self.dimensions = Some(dimensions);
        self
    }
}

impl fmt::Debug for EmbeddingRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EmbeddingRequest")
            .field("inputs", &self.inputs.len())
            .field("model", &self.model.as_deref().map(shown_model))
            .field("dimensions", &self.dimensions)
            .finish()
    }
}

/// The vectors of a request, one per text and in the order of the texts.
///
/// The `Debug` output shows counts, never a number of a vector.
///
/// # Examples
///
/// ```
/// use oxbloom_ai::{EmbeddingResponse, Usage};
///
/// let response = EmbeddingResponse::new(vec![vec![0.25, 0.5]], Usage::new(3, 0), "m");
/// assert_eq!(response.vectors[0], [0.25, 0.5]);
/// assert!(!format!("{response:?}").contains("0.25"));
/// ```
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub struct EmbeddingResponse {
    /// One vector per text.
    pub vectors: Vec<Vec<f32>>,
    /// The tokens of the texts. `output_tokens` is 0.
    pub usage: Usage,
    /// The model that answered, as the server names it.
    pub model: String,
}

impl EmbeddingResponse {
    /// A response, for an own [`EmbeddingModel`].
    ///
    /// ```
    /// use oxbloom_ai::{EmbeddingResponse, Usage};
    ///
    /// let response = EmbeddingResponse::new(Vec::new(), Usage::default(), "m");
    /// assert!(response.vectors.is_empty());
    /// ```
    pub fn new(vectors: Vec<Vec<f32>>, usage: Usage, model: impl Into<String>) -> Self {
        Self {
            vectors,
            usage,
            model: model.into(),
        }
    }
}

impl fmt::Debug for EmbeddingResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EmbeddingResponse")
            .field("vectors", &self.vectors.len())
            .field("usage", &self.usage)
            .field("model", &shown_model(&self.model))
            .finish()
    }
}

/// A model that turns texts into vectors.
///
/// # Examples
///
/// ```
/// use async_trait::async_trait;
/// use oxbloom_ai::{AiError, EmbeddingModel, EmbeddingRequest, EmbeddingResponse, Usage};
///
/// /// One number per text: its length.
/// struct Lengths;
///
/// #[async_trait]
/// impl EmbeddingModel for Lengths {
///     async fn embed(&self, request: EmbeddingRequest) -> Result<EmbeddingResponse, AiError> {
///         let vectors = request.inputs.iter().map(|text| vec![text.len() as f32]).collect();
///         Ok(EmbeddingResponse::new(vectors, Usage::default(), "lengths"))
///     }
/// }
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), AiError> {
/// assert_eq!(Lengths.embed_text("four").await?, [4.0]);
/// # Ok(())
/// # }
/// ```
#[async_trait]
pub trait EmbeddingModel: Send + Sync {
    /// The vectors of the texts of `request`.
    ///
    /// # Errors
    ///
    /// Fails with an [`AiError`] that holds neither a text nor a vector.
    async fn embed(&self, request: EmbeddingRequest) -> Result<EmbeddingResponse, AiError>;

    /// The vector of one text.
    ///
    /// # Errors
    ///
    /// Fails as [`embed`](Self::embed) does, and with [`AiError::Decode`] if the model does not
    /// give exactly one vector.
    async fn embed_text(&self, text: &str) -> Result<Vec<f32>, AiError> {
        let mut vectors = self.embed(EmbeddingRequest::new([text])).await?.vectors;
        match vectors.pop() {
            Some(vector) if vectors.is_empty() => Ok(vector),
            _ => Err(AiError::Decode),
        }
    }

    /// The protocol, for logs: `custom` for an own model.
    fn kind(&self) -> &str {
        "custom"
    }

    /// The model of a request that names none, if known.
    fn model(&self) -> Option<&str> {
        None
    }
}

/// A model with the name it is selected by.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
/// # use async_trait::async_trait;
/// use oxbloom_ai::{
///     AiError, EmbeddingModel, EmbeddingRequest, EmbeddingResponse, NamedEmbeddingModel,
/// };
///
/// # struct Local;
/// # #[async_trait]
/// # impl EmbeddingModel for Local {
/// #     async fn embed(&self, _: EmbeddingRequest) -> Result<EmbeddingResponse, AiError> {
/// #         Err(AiError::Unsupported)
/// #     }
/// # }
/// let named = NamedEmbeddingModel::new("local", Arc::new(Local));
/// assert_eq!(named.name, "local");
/// ```
#[derive(Clone)]
#[non_exhaustive]
pub struct NamedEmbeddingModel {
    /// The name.
    pub name: String,
    /// The model.
    pub model: Arc<dyn EmbeddingModel>,
}

impl NamedEmbeddingModel {
    /// `model` under `name`.
    ///
    /// ```
    /// use std::sync::Arc;
    /// # use async_trait::async_trait;
    /// # use oxbloom_ai::{AiError, EmbeddingModel, EmbeddingRequest, EmbeddingResponse};
    /// use oxbloom_ai::NamedEmbeddingModel;
    /// # struct Local;
    /// # #[async_trait]
    /// # impl EmbeddingModel for Local {
    /// #     async fn embed(&self, _: EmbeddingRequest) -> Result<EmbeddingResponse, AiError> {
    /// #         Err(AiError::Unsupported)
    /// #     }
    /// # }
    ///
    /// assert_eq!(NamedEmbeddingModel::new("a", Arc::new(Local)).model.kind(), "custom");
    /// ```
    pub fn new(name: impl Into<String>, model: Arc<dyn EmbeddingModel>) -> Self {
        Self {
            name: name.into(),
            model,
        }
    }
}

impl fmt::Debug for NamedEmbeddingModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NamedEmbeddingModel")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Gives embedding models to the registry of an application.
///
/// # Examples
///
/// ```
/// use oxbloom_ai::{EmbeddingModelSource, NamedEmbeddingModel};
///
/// struct None_;
/// impl EmbeddingModelSource for None_ {
///     fn embedding_models(&self) -> Vec<NamedEmbeddingModel> {
///         Vec::new()
///     }
/// }
/// assert!(None_.embedding_models().is_empty());
/// ```
pub trait EmbeddingModelSource: Send + Sync {
    /// The models, each with its name.
    fn embedding_models(&self) -> Vec<NamedEmbeddingModel>;
}

/// Two embedding providers have the same name.
///
/// # Examples
///
/// ```
/// use oxbloom_ai::AiEmbeddings;
///
/// assert!(AiEmbeddings::new(Vec::new()).is_ok());
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DuplicateEmbeddingName {
    /// The name that was given twice.
    pub name: String,
}

impl fmt::Display for DuplicateEmbeddingName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "two AI embedding providers have the name `{}`",
            self.name
        )
    }
}

impl Error for DuplicateEmbeddingName {}

/// The embedding models of an application, selected by name.
///
/// Each call through a model of the registry runs in the span `ai.embed` with the target
/// `oxbloom::ai`: provider name, kind, model, the number of texts, `input_tokens`, the kind of
/// an `error` and `duration_ms`, no content.
///
/// # Examples
///
/// ```
/// use oxbloom_ai::AiEmbeddings;
///
/// let models = AiEmbeddings::new(Vec::new())?;
/// assert!(models.default_model().is_none());
/// # Ok::<(), oxbloom_ai::DuplicateEmbeddingName>(())
/// ```
#[non_exhaustive]
pub struct AiEmbeddings {
    models: BTreeMap<String, Arc<dyn EmbeddingModel>>,
}

impl AiEmbeddings {
    /// A registry of `models`. A name that occurs twice is refused.
    ///
    /// ```
    /// use oxbloom_ai::AiEmbeddings;
    ///
    /// assert_eq!(AiEmbeddings::new(Vec::new())?.names().count(), 0);
    /// # Ok::<(), oxbloom_ai::DuplicateEmbeddingName>(())
    /// ```
    pub fn new(models: Vec<NamedEmbeddingModel>) -> Result<Self, DuplicateEmbeddingName> {
        let mut by_name = BTreeMap::new();
        for NamedEmbeddingModel { name, model } in models {
            match by_name.entry(name) {
                Entry::Occupied(entry) => {
                    let name = entry.key().clone();
                    return Err(DuplicateEmbeddingName { name });
                }
                Entry::Vacant(entry) => {
                    let provider = entry.key().clone();
                    let traced: Arc<dyn EmbeddingModel> = Arc::new(Traced { provider, model });
                    entry.insert(traced);
                }
            }
        }
        Ok(Self { models: by_name })
    }

    /// The model with this name.
    ///
    /// ```
    /// use oxbloom_ai::AiEmbeddings;
    ///
    /// assert!(AiEmbeddings::new(Vec::new())?.get("local").is_none());
    /// # Ok::<(), oxbloom_ai::DuplicateEmbeddingName>(())
    /// ```
    pub fn get(&self, name: &str) -> Option<Arc<dyn EmbeddingModel>> {
        self.models.get(name).cloned()
    }

    /// The model with the name [`DEFAULT_PROVIDER`].
    ///
    /// ```
    /// use oxbloom_ai::AiEmbeddings;
    ///
    /// assert!(AiEmbeddings::new(Vec::new())?.default_model().is_none());
    /// # Ok::<(), oxbloom_ai::DuplicateEmbeddingName>(())
    /// ```
    pub fn default_model(&self) -> Option<Arc<dyn EmbeddingModel>> {
        self.get(DEFAULT_PROVIDER)
    }

    /// The names of the models, sorted.
    ///
    /// ```
    /// use oxbloom_ai::AiEmbeddings;
    ///
    /// assert_eq!(AiEmbeddings::new(Vec::new())?.names().next(), None);
    /// # Ok::<(), oxbloom_ai::DuplicateEmbeddingName>(())
    /// ```
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.models.keys().map(String::as_str)
    }
}

impl fmt::Debug for AiEmbeddings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AiEmbeddings")
            .field("names", &self.models.keys())
            .finish()
    }
}

/// A model of the registry: each call gets a span.
struct Traced {
    provider: String,
    model: Arc<dyn EmbeddingModel>,
}

#[async_trait]
impl EmbeddingModel for Traced {
    async fn embed(&self, request: EmbeddingRequest) -> Result<EmbeddingResponse, AiError> {
        let span = info_span!(
            target: "oxbloom::ai",
            "ai.embed",
            provider = self.provider.as_str(),
            kind = self.model.kind(),
            model = Empty,
            inputs = request.inputs.len(),
            input_tokens = Empty,
            error = Empty,
            duration_ms = Empty,
        );
        let asked = request.model.as_deref().or(self.model.model());
        let asked_known = asked.is_some();
        if let Some(model) = asked {
            span.record("model", shown_model(model));
        }
        let start = Instant::now();
        let result = self.model.embed(request).instrument(span.clone()).await;
        record_duration(&span, start);
        match &result {
            Ok(response) => {
                if !asked_known {
                    span.record("model", shown_model(&response.model));
                }
                span.record("input_tokens", response.usage.input_tokens);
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
