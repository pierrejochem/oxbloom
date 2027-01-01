//! The loop that runs the tools a model asks for until it answers.

use std::collections::HashSet;
use std::error::Error;
use std::fmt;
use std::future::Future;
use std::pin::Pin;

use tracing::Instrument as _;

use crate::{
    AiError, ChatModel, ChatRequest, ChatResponse, ContentPart, Message, StopReason, Tool,
    ToolCall, ToolResult, Usage,
};

const MAX_ROUNDS: u32 = 10;
const FAILED: &str = "the call failed";
const REFUSED: &str = "the call was not approved";

/// The answer of [`ToolLoop::approve`] to one call.
type Approving<'a> = Pin<Box<dyn Future<Output = bool> + Send + 'a>>;
type Approve<'a> = Box<dyn Fn(&ToolCall) -> Approving<'a> + Send + Sync + 'a>;

/// Calls a model, runs the tools it asks for, sends the results back and repeats until the reply
/// asks for no tool.
///
/// A *round* is one reply with calls and the running of them. The calls of a reply run one after
/// another, in order. Only a reply with [`StopReason::ToolUse`] is acted on: the calls of a reply
/// that was cut off are not run. A tool that fails, a name that is not known and arguments that do
/// not fit tell the model `the call failed`, and nothing else.
///
/// Every tool that was added may run, unless [`approve`](Self::approve) refuses the call. The
/// model chooses when, and with what arguments.
///
/// Each call has a span `tool_call` with the name of the tool and the outcome, and a warning when
/// it is not `ok`. Arguments, results and the errors of tools are not logged. A call of a tool that
/// does not exist has the name `unknown`, because the name it asked for is the model's own text.
///
/// # Examples
///
/// ```
/// use async_trait::async_trait;
/// use oxbloom_ai::{
///     AiError, ChatModel, ChatRequest, ChatResponse, Message, StopReason, ToolLoop, Usage,
/// };
///
/// struct Model;
///
/// #[async_trait]
/// impl ChatModel for Model {
///     async fn chat(&self, _request: ChatRequest) -> Result<ChatResponse, AiError> {
///         let reply = Message::assistant("done");
///         Ok(ChatResponse::new(reply, StopReason::End, Usage::default(), "m"))
///     }
/// }
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let done = ToolLoop::new(&Model).run(ChatRequest::user("Hi")).await?;
/// assert_eq!(done.response.text(), "done");
/// # Ok(())
/// # }
/// ```
pub struct ToolLoop<'a> {
    model: &'a dyn ChatModel,
    tools: Vec<Tool>,
    max_rounds: u32,
    approve: Option<Approve<'a>>,
}

impl<'a> ToolLoop<'a> {
    /// A loop over `model`, without tools and with at most 10 rounds.
    ///
    /// ```
    /// # use oxbloom_ai::{ChatModel, ToolLoop};
    /// fn for_model(model: &dyn ChatModel) -> ToolLoop<'_> {
    ///     ToolLoop::new(model)
    /// }
    /// ```
    pub fn new(model: &'a dyn ChatModel) -> Self {
        Self {
            model,
            tools: Vec::new(),
            max_rounds: MAX_ROUNDS,
            approve: None,
        }
    }

    /// Adds a tool. Two tools of one name make [`run`](Self::run) fail.
    ///
    /// ```
    /// # use oxbloom_ai::{Tool, ToolLoop};
    /// fn with<'a>(tools: ToolLoop<'a>, tool: Tool) -> ToolLoop<'a> {
    ///     tools.tool(tool)
    /// }
    /// ```
    pub fn tool(mut self, tool: Tool) -> Self {
        self.tools.push(tool);
        self
    }

    /// Adds several tools.
    ///
    /// ```
    /// # use oxbloom_ai::{Tool, ToolLoop};
    /// fn with<'a>(tools: ToolLoop<'a>, more: Vec<Tool>) -> ToolLoop<'a> {
    ///     tools.tools(more)
    /// }
    /// ```
    pub fn tools(mut self, tools: impl IntoIterator<Item = Tool>) -> Self {
        self.tools.extend(tools);
        self
    }

    /// The most rounds of one [`run`](Self::run). The calls of a further reply are not run.
    ///
    /// ```
    /// # use oxbloom_ai::ToolLoop;
    /// fn short(tools: ToolLoop<'_>) -> ToolLoop<'_> {
    ///     tools.max_rounds(3)
    /// }
    /// ```
    pub fn max_rounds(mut self, max_rounds: u32) -> Self {
        self.max_rounds = max_rounds;
        self
    }

    /// Asks `approve` before each call of a known tool. A refused call is not run, and the model
    /// is told `the call was not approved`.
    ///
    /// ```
    /// # use oxbloom_ai::ToolLoop;
    /// fn careful(tools: ToolLoop<'_>) -> ToolLoop<'_> {
    ///     tools.approve(|call| {
    ///         let allowed = call.name != "delete_account";
    ///         async move { allowed }
    ///     })
    /// }
    /// ```
    pub fn approve<F, Fut>(mut self, approve: F) -> Self
    where
        F: Fn(&ToolCall) -> Fut + Send + Sync + 'a,
        Fut: Future<Output = bool> + Send + 'a,
    {
        self.approve = Some(Box::new(move |call| Box::pin(approve(call))));
        self
    }

    /// Runs the loop for `request`, which must have no tools of its own. Its other settings hold
    /// for every call of the model.
    ///
    /// Dropping the future stops the loop where it is; a tool that already ran has run.
    ///
    /// # Errors
    ///
    /// [`ToolLoopError`] with [`AiError::InvalidRequest`] for a request with tools or for two
    /// tools of one name, [`AiError::ToolRounds`] when the model asks for one round too many, and
    /// any error of the model.
    ///
    /// ```
    /// # use oxbloom_ai::{ChatRequest, ToolLoop, ToolLoopError};
    /// async fn ask(tools: &ToolLoop<'_>) -> Result<String, ToolLoopError> {
    ///     let done = tools.run(ChatRequest::user("Hi")).await?;
    ///     Ok(done.response.text())
    /// }
    /// ```
    pub async fn run(&self, mut request: ChatRequest) -> Result<ToolRun, ToolLoopError> {
        let mut usage = Usage::default();
        let mut names = HashSet::new();
        let unique = self
            .tools
            .iter()
            .all(|tool| names.insert(&tool.spec().name));
        if !unique || !request.tools.is_empty() {
            return Err(ToolLoopError {
                error: AiError::InvalidRequest,
                messages: request.messages,
                usage,
            });
        }
        request.tools = self.tools.iter().map(|tool| tool.spec().clone()).collect();
        let mut rounds = 0;
        loop {
            let response = match self.model.chat(request.clone()).await {
                Ok(response) => response,
                Err(error) => {
                    return Err(ToolLoopError {
                        error,
                        messages: request.messages,
                        usage,
                    });
                }
            };
            usage.input_tokens = usage
                .input_tokens
                .saturating_add(response.usage.input_tokens);
            usage.output_tokens = usage
                .output_tokens
                .saturating_add(response.usage.output_tokens);
            let calls: Vec<ToolCall> = match response.stop_reason {
                StopReason::ToolUse => response.tool_calls().cloned().collect(),
                _ => Vec::new(),
            };
            if calls.is_empty() {
                keep_without_calls(&mut request.messages, &response.message);
                return Ok(ToolRun {
                    response,
                    messages: request.messages,
                    usage,
                });
            }
            if rounds == self.max_rounds {
                keep_without_calls(&mut request.messages, &response.message);
                return Err(ToolLoopError {
                    error: AiError::ToolRounds,
                    messages: request.messages,
                    usage,
                });
            }
            rounds += 1;
            request.messages.push(response.message);
            let mut results = Vec::with_capacity(calls.len());
            for call in calls {
                results.push(self.answer(call).await);
            }
            request.messages.push(Message::tool_results(results));
        }
    }

    /// The result of one call, in a span of its own.
    async fn answer(&self, call: ToolCall) -> ToolResult {
        let tool = self.tools.iter().find(|tool| tool.spec().name == call.name);
        // The name of a tool that does not exist is the model's own text, so it is not logged.
        let name = tool.map_or("unknown", |tool| tool.spec().name.as_str());
        let span = tracing::info_span!(
            target: "oxbloom::ai",
            "tool_call",
            tool.name = name,
            outcome = tracing::field::Empty,
        );
        let running = async {
            let (outcome, result) = self.outcome(tool, &call).await;
            // On the handle: with this span filtered out, the current one is the caller's.
            span.record("outcome", outcome);
            if outcome != "ok" {
                tracing::warn!(
                    target: "oxbloom::ai",
                    { tool.name = name, outcome },
                    "a tool call gave no result"
                );
            }
            result
        };
        match running.instrument(span.clone()).await {
            Ok(content) => ToolResult::new(call.id, content),
            Err(text) => ToolResult::error(call.id, text),
        }
    }

    /// The word for the log, and what the model is told.
    async fn outcome(
        &self,
        tool: Option<&Tool>,
        call: &ToolCall,
    ) -> (&'static str, Result<String, &'static str>) {
        let Some(tool) = tool else {
            return ("unknown", Err(FAILED));
        };
        if let Some(approve) = &self.approve
            && !approve(call).await
        {
            return ("refused", Err(REFUSED));
        }
        match tool.call(call.input.clone()).await {
            Ok(content) => ("ok", Ok(content)),
            Err(()) => ("failed", Err(FAILED)),
        }
    }
}

/// Keeps a reply whose calls are not run. A call without a result would make the conversation one
/// that no provider accepts again, so the calls are left out. What is left of such a reply is its
/// text: a message that ends in a provider's own block, as thinking, is not accepted either.
fn keep_without_calls(messages: &mut Vec<Message>, reply: &Message) {
    let mut reply = reply.clone();
    let calls = |part: &ContentPart| matches!(part, ContentPart::ToolUse(_));
    if reply.content.iter().any(calls) {
        reply
            .content
            .retain(|part| matches!(part, ContentPart::Text(text) if !text.is_empty()));
    }
    if !reply.content.is_empty() {
        messages.push(reply);
    }
}

impl fmt::Debug for ToolLoop<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolLoop")
            .field("tools", &self.tools)
            .field("max_rounds", &self.max_rounds)
            .finish_non_exhaustive()
    }
}

/// What a [`ToolLoop`] ends with.
///
/// `Debug` shows no content.
///
/// # Examples
///
/// ```
/// # use oxbloom_ai::ToolRun;
/// fn answer(done: &ToolRun) -> (String, u64) {
///     (done.response.text(), done.usage.output_tokens)
/// }
/// ```
#[derive(Clone)]
#[non_exhaustive]
pub struct ToolRun {
    /// The last reply, the one that asks for no tool or whose calls were not run.
    pub response: ChatResponse,
    /// The messages of the request and then every reply and result, ready for a further
    /// request. Of a reply whose calls were not run, only its text is kept.
    pub messages: Vec<Message>,
    /// The tokens of all calls of the model.
    pub usage: Usage,
}

impl fmt::Debug for ToolRun {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolRun")
            .field("response", &self.response)
            .field("messages", &self.messages.len())
            .field("usage", &self.usage)
            .finish()
    }
}

/// Why a [`ToolLoop`] stopped without an answer, and what had happened until then: tools that ran
/// may have changed something.
///
/// `Debug` shows no content. It converts into its [`AiError`].
///
/// # Examples
///
/// ```
/// # use oxbloom_ai::{AiError, ToolLoopError};
/// fn reason(error: ToolLoopError) -> AiError {
///     println!("stopped after {} tokens", error.usage.output_tokens);
///     error.into()
/// }
/// ```
#[derive(Clone)]
#[non_exhaustive]
pub struct ToolLoopError {
    /// Why it stopped.
    pub error: AiError,
    /// The messages of the request and then every reply and result so far.
    pub messages: Vec<Message>,
    /// The tokens of the calls of the model so far.
    pub usage: Usage,
}

impl fmt::Debug for ToolLoopError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolLoopError")
            .field("error", &self.error)
            .field("messages", &self.messages.len())
            .field("usage", &self.usage)
            .finish()
    }
}

impl fmt::Display for ToolLoopError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error.fmt(f)
    }
}

impl Error for ToolLoopError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.error)
    }
}

impl From<ToolLoopError> for AiError {
    fn from(error: ToolLoopError) -> Self {
        error.error
    }
}
