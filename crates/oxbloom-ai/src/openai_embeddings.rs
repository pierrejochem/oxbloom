//! The adapter for the OpenAI-compatible embeddings protocol, `POST {base-url}/embeddings`.
//!
//! No `serde_json::Error` and no body leaves this module: both can quote a text.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use oxbloom_http_client::{Body, HttpClient, Request, Response};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::http::{http_client, sendable_key};
use crate::openai::{failed, refused};
use crate::retry::{Attempt, with_retries};
use crate::{
    AiError, EmbeddingModel, EmbeddingRequest, EmbeddingResponse, EmbeddingSettings, Usage,
};

/// An embedding model behind the OpenAI-compatible protocol, of OpenAI or of any server that
/// speaks it. The `Debug` output shows no configured text.
///
/// A list longer than `max-batch-size` goes in several requests, one after the other; if one of
/// them fails after its retries, the whole call fails. A failed connection, 429 and 503 are
/// retried up to `max-retries` times; a timeout never is. An empty text is an
/// [`AiError::InvalidRequest`], and a reply that does not give one vector of one length per text
/// is an [`AiError::Decode`].
///
/// ```
/// use oxbloom_ai::{AiSettings, EmbeddingModel, OpenAiEmbeddings};
/// use oxbloom_config::Config;
///
/// let config = Config::from_str(
///     "[ai.embeddings]\nkind = \"openai\"\nmodel = \"nomic-embed-text\"\n\
///      base-url = \"http://localhost:11434/v1\"",
/// )?;
/// let mut settings = AiSettings::from_config(&config)?;
/// let model = OpenAiEmbeddings::new(settings.embeddings.remove(0), None)?;
/// assert_eq!((model.kind(), model.model()), ("openai", Some("nomic-embed-text")));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[non_exhaustive]
pub struct OpenAiEmbeddings {
    settings: EmbeddingSettings,
    client: Arc<dyn HttpClient>,
}

impl OpenAiEmbeddings {
    /// A model with its own client, built from `settings`: its timeout and response limit, no
    /// redirects, and no proxy for a loopback host. `tls` holds the trust roots and client
    /// certificate of the `ssl-bundle`; without it the platform verifier is used.
    ///
    /// # Errors
    ///
    /// Fails with [`AiError::Configuration`] if the key cannot be a header value or the client
    /// cannot be built.
    ///
    /// ```
    /// use oxbloom_ai::{AiSettings, OpenAiEmbeddings};
    /// use oxbloom_config::Config;
    ///
    /// let config = Config::from_str(
    ///     "[ai.embeddings]\nkind = \"openai\"\nmodel = \"m\"\napi-key = \"sk-1\"",
    /// )?;
    /// let mut settings = AiSettings::from_config(&config)?;
    /// let model = OpenAiEmbeddings::new(settings.embeddings.remove(0), None)?;
    /// assert!(!format!("{model:?}").contains("sk-1"));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn new(
        settings: EmbeddingSettings,
        tls: Option<Arc<rustls::ClientConfig>>,
    ) -> Result<Self, AiError> {
        sendable_key(&settings.api_key)?;
        let client = http_client(
            settings.timeout,
            settings.max_response_bytes,
            settings.is_loopback(),
            tls,
        )?;
        Ok(Self { settings, client })
    }

    /// A model that sends through `client`. The timeout of `settings` is set on each request.
    /// The response limit, redirects and the proxy are the client's: set the limit with
    /// `ClientBuilder::max_body_bytes`, follow no redirects, and use no proxy when
    /// [`EmbeddingSettings::is_loopback`] is true.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use oxbloom_ai::{AiSettings, EmbeddingModel, OpenAiEmbeddings};
    /// use oxbloom_config::Config;
    /// use oxbloom_http_client::ClientBuilder;
    ///
    /// let config = Config::from_str("[ai.embeddings]\nkind = \"openai\"\nmodel = \"m\"")?;
    /// let mut settings = AiSettings::from_config(&config)?;
    /// let client = Arc::new(ClientBuilder::new().build()?);
    /// let model = OpenAiEmbeddings::with_client(settings.embeddings.remove(0), client);
    /// assert_eq!(model.model(), Some("m"));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn with_client(settings: EmbeddingSettings, client: Arc<dyn HttpClient>) -> Self {
        Self { settings, client }
    }

    /// The request for the texts of one batch.
    fn request(
        &self,
        texts: &[String],
        model: &str,
        dimensions: Option<u32>,
    ) -> Result<Request, AiError> {
        let mut body = Map::new();
        body.insert("model".into(), model.into());
        body.insert("input".into(), texts.into());
        // The default of some servers is base64.
        body.insert("encoding_format".into(), "float".into());
        if let Some(dimensions) = dimensions {
            body.insert("dimensions".into(), dimensions.into());
        }
        let url = format!("{}/embeddings", self.settings.base_url);
        let mut request = Request::post(url)
            .timeout(self.settings.timeout)
            .body(Body::Json(Value::Object(body)));
        if let Some(key) = sendable_key(&self.settings.api_key)? {
            request = request.header("authorization", &format!("Bearer {key}"));
        }
        Ok(request)
    }

    /// Sends `request` once.
    async fn attempt(&self, request: Request) -> Attempt<Response> {
        match self.client.execute(request).await {
            Ok(response) if response.status().is_success() => Attempt::Done(Ok(response)),
            Ok(response) => refused(response.status(), response.headers()),
            Err(error) => failed(&error),
        }
    }
}

#[async_trait]
impl EmbeddingModel for OpenAiEmbeddings {
    async fn embed(&self, request: EmbeddingRequest) -> Result<EmbeddingResponse, AiError> {
        if request.inputs.iter().any(String::is_empty) {
            return Err(AiError::InvalidRequest);
        }
        let asked = request.model.as_deref().unwrap_or(&self.settings.model);
        let dimensions = request.dimensions.or(self.settings.dimensions);
        let mut vectors: Vec<Vec<f32>> = Vec::with_capacity(request.inputs.len());
        let mut tokens = 0_u64;
        let mut served = None;
        // The field is public, so it can be 0, which `chunks` refuses.
        for batch in request.inputs.chunks(self.settings.max_batch_size.max(1)) {
            let http = self.request(batch, asked, dimensions)?;
            let response =
                with_retries(self.settings.max_retries, || self.attempt(http.clone())).await?;
            let reply: Reply =
                serde_json::from_slice(response.bytes()).map_err(|_| AiError::Decode)?;
            tokens = tokens.saturating_add(reply.usage.and_then(|u| u.prompt_tokens).unwrap_or(0));
            served = served.or(reply.model);
            vectors.extend(in_order(reply.data, batch.len())?);
        }
        // Across the batches too. Some servers ignore `dimensions`, so what was asked is
        // compared as well.
        let length = match dimensions {
            Some(dimensions) => usize::try_from(dimensions).ok(),
            None => vectors.first().map(Vec::len),
        };
        if vectors.iter().any(|vector| Some(vector.len()) != length) {
            return Err(AiError::Decode);
        }
        Ok(EmbeddingResponse::new(
            vectors,
            Usage::new(tokens, 0),
            served.unwrap_or_else(|| asked.to_owned()),
        ))
    }

    fn kind(&self) -> &str {
        "openai"
    }

    fn model(&self) -> Option<&str> {
        Some(&self.settings.model)
    }
}

impl fmt::Debug for OpenAiEmbeddings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiEmbeddings")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct Reply {
    data: Vec<Item>,
    model: Option<String>,
    usage: Option<ReplyUsage>,
}

#[derive(Deserialize)]
struct Item {
    index: usize,
    embedding: Vec<f64>,
}

#[derive(Deserialize)]
struct ReplyUsage {
    prompt_tokens: Option<u64>,
}

/// The vectors of `data` at their `index`, one for each of the `count` texts of the batch.
fn in_order(data: Vec<Item>, count: usize) -> Result<Vec<Vec<f32>>, AiError> {
    if data.len() != count {
        return Err(AiError::Decode);
    }
    let mut vectors: Vec<Option<Vec<f32>>> = vec![None; count];
    for item in data {
        let slot = vectors.get_mut(item.index).ok_or(AiError::Decode)?;
        let vector: Vec<f32> = item.embedding.iter().map(|&x| x as f32).collect();
        // A number too large for `f32` becomes infinite.
        if slot.is_some() || vector.is_empty() || !vector.iter().all(|x| x.is_finite()) {
            return Err(AiError::Decode);
        }
        *slot = Some(vector);
    }
    // `count` items with distinct indexes below `count` fill every slot.
    vectors
        .into_iter()
        .map(|vector| vector.ok_or(AiError::Decode))
        .collect()
}
