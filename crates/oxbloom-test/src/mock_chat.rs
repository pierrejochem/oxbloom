use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use oxbloom_ai::{
    AiError, ChatEvent, ChatModel, ChatRequest, ChatResponse, ChatStream, ContentPart, Message,
    StopReason, Usage,
};

enum Answer {
    Whole(Result<ChatResponse, AiError>),
    Pieces(Vec<String>, Option<AiError>),
}

#[derive(Default)]
struct State {
    answers: VecDeque<Answer>,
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
        self.respond(response(text.into()));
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
        self.state().answers.push_back(Answer::Whole(Ok(response)));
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
        self.state().answers.push_back(Answer::Whole(Err(error)));
    }

    /// Queues an answer that `stream` hands out in `pieces`; `chat` gets them joined.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_test::MockChatModel;
    ///
    /// MockChatModel::new().reply_in_pieces(&["Hel", "lo"]);
    /// ```
    pub fn reply_in_pieces(&self, pieces: &[&str]) {
        self.queue_pieces(pieces, None);
    }

    /// Queues a stream that breaks with `error` after `pieces`; `chat` gets the error.
    ///
    /// # Examples
    ///
    /// ```
    /// use oxbloom_ai::AiError;
    /// use oxbloom_test::MockChatModel;
    ///
    /// MockChatModel::new().fail_after(&["Hel"], AiError::Timeout);
    /// ```
    pub fn fail_after(&self, pieces: &[&str], error: AiError) {
        self.queue_pieces(pieces, Some(error));
    }

    fn queue_pieces(&self, pieces: &[&str], error: Option<AiError>) {
        let pieces = pieces.iter().map(|&piece| piece.to_owned()).collect();
        self.state()
            .answers
            .push_back(Answer::Pieces(pieces, error));
    }

    /// Records `request` and takes the next answer.
    fn next_answer(&self, request: ChatRequest) -> Answer {
        let mut state = self.state();
        state.requests.push(request);
        state
            .answers
            .pop_front()
            .unwrap_or(Answer::Whole(Err(AiError::Unavailable)))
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

fn response(text: String) -> ChatResponse {
    ChatResponse::new(
        Message::assistant(text),
        StopReason::End,
        Usage::default(),
        "mock",
    )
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
        match self.next_answer(request) {
            Answer::Whole(answer) => answer,
            Answer::Pieces(pieces, None) => Ok(response(pieces.concat())),
            Answer::Pieces(_, Some(error)) => Err(error),
        }
    }

    async fn stream(&self, request: ChatRequest) -> Result<ChatStream, AiError> {
        let events = match self.next_answer(request) {
            Answer::Whole(answer) => {
                let response = answer?;
                let content = &response.message.content;
                let text = content.iter().filter_map(|part| match part {
                    ContentPart::Text(text) => Some(ChatEvent::Text(text.clone())),
                    _ => None,
                });
                let parts = content
                    .iter()
                    .filter(|part| !matches!(part, ContentPart::Text(_)))
                    .map(|part| ChatEvent::Part(part.clone()));
                let mut events: Vec<_> = text.chain(parts).map(Ok).collect();
                events.push(Ok(ChatEvent::End(response)));
                events
            }
            Answer::Pieces(pieces, error) => {
                let end = error.map_or_else(|| Ok(ChatEvent::End(response(pieces.concat()))), Err);
                let pieces = pieces.into_iter().map(|piece| Ok(ChatEvent::Text(piece)));
                pieces.chain([end]).collect()
            }
        };
        Ok(ChatStream::new(futures_util::stream::iter(events)))
    }

    fn kind(&self) -> &str {
        "mock"
    }
}

#[cfg(test)]
mod tests {
    use futures_util::StreamExt as _;
    use oxbloom_ai::{
        AiError, ChatEvent, ChatModel, ChatRequest, ChatResponse, ContentPart, Message, Role,
        StopReason, ToolCall, ToolSpec, Usage,
    };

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
    async fn a_tool_call_is_streamed_as_a_part_and_its_request_kept() {
        let call = ContentPart::ToolUse(ToolCall::new("1", "now", serde_json::json!({})));
        let message = Message::new(Role::Assistant, vec![call.clone()]);
        let response = ChatResponse::new(message, StopReason::ToolUse, Usage::default(), "m");
        let mock = MockChatModel::new();
        mock.respond(response.clone());

        let request = ChatRequest::user("Hi").tool(ToolSpec::new::<bool>("now", "The time"));
        let mut stream = mock.stream(request.clone()).await.unwrap();
        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            events.push(event);
        }
        assert_eq!(
            events,
            [Ok(ChatEvent::Part(call)), Ok(ChatEvent::End(response))]
        );
        assert_eq!(mock.requests()[0].tools, request.tools);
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
