use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use oxbloom_ai::{AiError, ChatModel, ChatRequest, ChatResponse, Message, StopReason, Usage};

#[derive(Default)]
struct State {
    answers: VecDeque<Result<ChatResponse, AiError>>,
    requests: Vec<ChatRequest>,
}

/// A [`ChatModel`] with scripted answers, for tests of code that talks to a model.
///
/// [`reply`](Self::reply), [`respond`](Self::respond) and [`fail`](Self::fail) queue answers;
/// each call takes the next one. A call with an empty queue fails with
/// [`AiError::Unavailable`]. Every request is recorded and [`requests`](Self::requests)
/// returns them.
///
/// Clones share the queue and the requests, so a test keeps one and hands another to the code
/// under test. Available with the cargo feature `ai`. Its `Debug` shows the counts only, never
/// a prompt or a reply.
///
/// # Examples
///
/// ```
/// use oxbloom_ai::{ChatModel, ChatRequest};
/// use oxbloom_test::MockChatModel;
///
/// # tokio::runtime::Builder::new_current_thread().build()?.block_on(async {
/// let mock = MockChatModel::new();
/// mock.reply("Hello");
///
/// let response = mock.chat(ChatRequest::user("Hi")).await?;
/// assert_eq!(response.text(), "Hello");
/// assert_eq!(mock.requests()[0].messages[0].text(), "Hi");
/// # Ok::<(), oxbloom_ai::AiError>(())
/// # })?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Default)]
pub struct MockChatModel {
    state: Arc<Mutex<State>>,
}

impl MockChatModel {
    /// A mock without any answer: every call fails with [`AiError::Unavailable`].
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_test::MockChatModel;
    ///
    /// assert!(MockChatModel::new().requests().is_empty());
    /// ```
    pub fn new() -> MockChatModel {
        MockChatModel::default()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Queues a complete reply of `text`, with [`StopReason::End`], no usage and the model
    /// `mock`.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_ai::{ChatModel, ChatRequest};
    /// use oxbloom_test::MockChatModel;
    ///
    /// # tokio::runtime::Builder::new_current_thread().build()?.block_on(async {
    /// let mock = MockChatModel::new();
    /// mock.reply("Hello");
    /// assert_eq!(mock.chat(ChatRequest::user("Hi")).await?.text(), "Hello");
    /// # Ok::<(), oxbloom_ai::AiError>(())
    /// # })?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn reply(&self, text: impl Into<String>) {
        self.respond(ChatResponse::new(
            Message::assistant(text),
            StopReason::End,
            Usage::default(),
            "mock",
        ));
    }

    /// Queues `response` as it is.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_ai::{ChatModel, ChatRequest, ChatResponse, Message, StopReason, Usage};
    /// use oxbloom_test::MockChatModel;
    ///
    /// # tokio::runtime::Builder::new_current_thread().build()?.block_on(async {
    /// let mock = MockChatModel::new();
    /// mock.respond(ChatResponse::new(
    ///     Message::assistant("Hel"),
    ///     StopReason::MaxTokens,
    ///     Usage::new(1, 2),
    ///     "some-model",
    /// ));
    /// let response = mock.chat(ChatRequest::user("Hi")).await?;
    /// assert_eq!(response.stop_reason, StopReason::MaxTokens);
    /// # Ok::<(), oxbloom_ai::AiError>(())
    /// # })?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn respond(&self, response: ChatResponse) {
        self.state().answers.push_back(Ok(response));
    }

    /// Queues a failed call with `error`.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_ai::{AiError, ChatModel, ChatRequest};
    /// use oxbloom_test::MockChatModel;
    ///
    /// # tokio::runtime::Builder::new_current_thread().build()?.block_on(async {
    /// let mock = MockChatModel::new();
    /// mock.fail(AiError::Timeout);
    /// assert_eq!(mock.chat(ChatRequest::user("Hi")).await, Err(AiError::Timeout));
    /// # });
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn fail(&self, error: AiError) {
        self.state().answers.push_back(Err(error));
    }

    /// The requests received so far, in order, failed calls included.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_ai::{ChatModel, ChatRequest};
    /// use oxbloom_test::MockChatModel;
    ///
    /// # tokio::runtime::Builder::new_current_thread().build()?.block_on(async {
    /// let mock = MockChatModel::new();
    /// let _ = mock.chat(ChatRequest::user("Hi")).await;
    /// assert_eq!(mock.requests(), vec![ChatRequest::user("Hi")]);
    /// # });
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn requests(&self) -> Vec<ChatRequest> {
        self.state().requests.clone()
    }
}

impl fmt::Debug for MockChatModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.state();
        f.debug_struct("MockChatModel")
            .field("queued", &state.answers.len())
            .field("requests", &state.requests.len())
            .finish()
    }
}

#[async_trait]
impl ChatModel for MockChatModel {
    /// Records the request and takes the next queued answer, or fails with
    /// [`AiError::Unavailable`].
    async fn chat(&self, request: ChatRequest) -> Result<ChatResponse, AiError> {
        let mut state = self.state();
        state.requests.push(request);
        state
            .answers
            .pop_front()
            .unwrap_or(Err(AiError::Unavailable))
    }

    fn kind(&self) -> &str {
        "mock"
    }
}

#[cfg(test)]
mod tests {
    use oxbloom_ai::{AiError, ChatModel, ChatRequest, ChatResponse, Message, StopReason, Usage};

    use super::MockChatModel;

    #[tokio::test]
    async fn answers_come_back_in_the_order_queued() {
        let mock = MockChatModel::new();
        mock.reply("one");
        mock.fail(AiError::Timeout);
        mock.respond(ChatResponse::new(
            Message::assistant("two"),
            StopReason::MaxTokens,
            Usage::new(1, 2),
            "m",
        ));

        let first = mock.chat(ChatRequest::user("a")).await.unwrap();
        assert_eq!(first.text(), "one");
        assert_eq!(first.stop_reason, StopReason::End);
        let second = mock.chat(ChatRequest::user("b")).await;
        assert_eq!(second, Err(AiError::Timeout));
        let third = mock.chat(ChatRequest::user("c")).await.unwrap();
        assert_eq!(
            (third.text().as_str(), third.usage),
            ("two", Usage::new(1, 2))
        );
    }

    #[tokio::test]
    async fn an_empty_queue_is_unavailable() {
        let mock = MockChatModel::new();
        let answer = mock.chat(ChatRequest::user("a")).await;
        assert_eq!(answer, Err(AiError::Unavailable));
    }

    #[tokio::test]
    async fn clones_share_the_queue_and_the_requests() {
        let mock = MockChatModel::new();
        let clone = mock.clone();
        mock.reply("one");
        let request = ChatRequest::user("secret prompt").system("rules");

        assert_eq!(clone.chat(request.clone()).await.unwrap().text(), "one");
        assert_eq!(mock.requests(), vec![request]);
        assert_eq!(mock.kind(), "mock");
    }

    #[tokio::test]
    async fn debug_shows_counts_only() {
        let mock = MockChatModel::new();
        mock.reply("secret reply");
        mock.reply("secret reply");
        let _ = mock.chat(ChatRequest::user("secret prompt")).await;

        assert_eq!(
            format!("{mock:?}"),
            "MockChatModel { queued: 1, requests: 1 }"
        );
    }
}
