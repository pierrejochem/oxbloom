//! A scripted embedding model for tests.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use oxbloom_ai::{AiError, EmbeddingModel, EmbeddingRequest, EmbeddingResponse, Usage};

/// The length of a vector, unless the test or the request says otherwise.
const DIMENSIONS: u32 = 8;

#[derive(Default)]
struct State {
    failures: VecDeque<AiError>,
    requests: Vec<EmbeddingRequest>,
}

/// An [`EmbeddingModel`] that needs no server: the same text gives the same vector, and another
/// text another one. The numbers mean nothing, so texts that are alike are not near each other.
///
/// Clones share their state, so a test can keep one and register the other. Like the adapters it
/// refuses an empty text. The `Debug` output shows counts only.
///
/// ```
/// use oxbloom_ai::EmbeddingModel;
/// use oxbloom_test::MockEmbeddingModel;
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), oxbloom_ai::AiError> {
/// let mock = MockEmbeddingModel::new();
/// assert_eq!(mock.embed_text("a cat").await?, mock.embed_text("a cat").await?);
/// assert_eq!(mock.requests().len(), 2);
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct MockEmbeddingModel {
    state: Arc<Mutex<State>>,
    dimensions: u32,
}

impl MockEmbeddingModel {
    /// A mock with vectors of length 8.
    ///
    /// ```
    /// use oxbloom_test::MockEmbeddingModel;
    ///
    /// assert!(MockEmbeddingModel::new().requests().is_empty());
    /// ```
    pub fn new() -> MockEmbeddingModel {
        MockEmbeddingModel {
            state: Arc::default(),
            dimensions: DIMENSIONS,
        }
    }

    /// With vectors of this length. A request that names a length still gets that one.
    ///
    /// ```
    /// use oxbloom_ai::EmbeddingModel;
    /// use oxbloom_test::MockEmbeddingModel;
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), oxbloom_ai::AiError> {
    /// let mock = MockEmbeddingModel::new().dimensions(3);
    /// assert_eq!(mock.embed_text("x").await?.len(), 3);
    /// # Ok(())
    /// # }
    /// ```
    pub fn dimensions(mut self, dimensions: u32) -> MockEmbeddingModel {
        self.dimensions = dimensions;
        self
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Makes the next call that is not yet scripted to fail fail with `error`.
    ///
    /// ```
    /// use oxbloom_ai::{AiError, EmbeddingModel};
    /// use oxbloom_test::MockEmbeddingModel;
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let mock = MockEmbeddingModel::new();
    /// mock.fail(AiError::Timeout);
    /// assert_eq!(mock.embed_text("x").await, Err(AiError::Timeout));
    /// assert!(mock.embed_text("x").await.is_ok());
    /// # }
    /// ```
    pub fn fail(&self, error: AiError) {
        self.state().failures.push_back(error);
    }

    /// The requests so far, the failed ones too.
    ///
    /// ```
    /// use oxbloom_ai::EmbeddingModel;
    /// use oxbloom_test::MockEmbeddingModel;
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), oxbloom_ai::AiError> {
    /// let mock = MockEmbeddingModel::new();
    /// mock.embed_text("x").await?;
    /// assert_eq!(mock.requests()[0].inputs, ["x"]);
    /// # Ok(())
    /// # }
    /// ```
    pub fn requests(&self) -> Vec<EmbeddingRequest> {
        self.state().requests.clone()
    }
}

impl Default for MockEmbeddingModel {
    fn default() -> MockEmbeddingModel {
        MockEmbeddingModel::new()
    }
}

/// `length` numbers from -1 to 1 that depend on `text` only: FNV-1a over the position and the
/// bytes of the text.
fn vector(text: &str, length: u32) -> Vec<f32> {
    (0..length)
        .map(|position| {
            let bytes = position.to_le_bytes().into_iter().chain(text.bytes());
            let hash = bytes.fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
            });
            // The high bits are the mixed ones.
            ((hash >> 40) as f32 / (1_u32 << 23) as f32) - 1.0
        })
        .collect()
}

#[async_trait]
impl EmbeddingModel for MockEmbeddingModel {
    async fn embed(&self, request: EmbeddingRequest) -> Result<EmbeddingResponse, AiError> {
        let failure = {
            let mut state = self.state();
            state.requests.push(request.clone());
            state.failures.pop_front()
        };
        if let Some(error) = failure {
            return Err(error);
        }
        if request.inputs.iter().any(String::is_empty) {
            return Err(AiError::InvalidRequest);
        }
        let length = request.dimensions.unwrap_or(self.dimensions);
        let vectors = request
            .inputs
            .iter()
            .map(|text| vector(text, length))
            .collect();
        let model = request.model.unwrap_or_else(|| "mock".to_owned());
        Ok(EmbeddingResponse::new(vectors, Usage::default(), model))
    }

    fn model(&self) -> Option<&str> {
        Some("mock")
    }
}

impl fmt::Debug for MockEmbeddingModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.state();
        f.debug_struct("MockEmbeddingModel")
            .field("failures", &state.failures.len())
            .field("requests", &state.requests.len())
            .finish()
    }
}
