use std::fmt;

use serde_json::Value;

use crate::{ToolCall, ToolResult};

/// Who wrote a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Role {
    /// The application or its user.
    User,
    /// The model.
    Assistant,
}

/// One part of a message. `Debug` output shows no content.
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub enum ContentPart {
    /// Plain text.
    Text(String),
    /// A block that only one kind of provider understands. An adapter drops the parts of other
    /// kinds. The value is trusted input: do not build it from data of a client.
    Provider {
        /// The kind of provider the block belongs to.
        kind: String,
        /// The block as the provider sent it.
        value: Value,
    },
    /// A tool call of a model. Only an assistant message can send it back.
    ToolUse(ToolCall),
    /// The result of a tool call. Only a user message can send it.
    ToolResult(ToolResult),
}

impl fmt::Debug for ContentPart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(text) => f.debug_struct("Text").field("len", &text.len()).finish(),
            Self::Provider { kind, .. } => f
                .debug_struct("Provider")
                .field("kind", kind)
                .finish_non_exhaustive(),
            Self::ToolUse(call) => f.debug_tuple("ToolUse").field(call).finish(),
            Self::ToolResult(result) => f.debug_tuple("ToolResult").field(result).finish(),
        }
    }
}

/// A message of a conversation. `Debug` output shows no content.
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub struct Message {
    /// Who wrote the message.
    pub role: Role,
    /// The parts, in order.
    pub content: Vec<ContentPart>,
}

impl Message {
    /// A message with any parts.
    ///
    /// ```
    /// use oxbloom_ai::{ContentPart, Message, Role};
    ///
    /// let message = Message::new(Role::User, vec![ContentPart::Text("Hi".into())]);
    /// assert_eq!(message, Message::user("Hi"));
    /// ```
    pub fn new(role: Role, content: Vec<ContentPart>) -> Self {
        Self { role, content }
    }

    /// A user message with one text part.
    ///
    /// ```
    /// use oxbloom_ai::{Message, Role};
    ///
    /// assert_eq!(Message::user("Hi").role, Role::User);
    /// ```
    pub fn user(text: impl Into<String>) -> Self {
        Self::new(Role::User, vec![ContentPart::Text(text.into())])
    }

    /// An assistant message with one text part.
    ///
    /// ```
    /// use oxbloom_ai::{Message, Role};
    ///
    /// assert_eq!(Message::assistant("Hello").role, Role::Assistant);
    /// ```
    pub fn assistant(text: impl Into<String>) -> Self {
        Self::new(Role::Assistant, vec![ContentPart::Text(text.into())])
    }

    /// A user message with the results of tool calls.
    ///
    /// ```
    /// use oxbloom_ai::{Message, Role, ToolResult};
    ///
    /// let message = Message::tool_results([ToolResult::new("call-1", "rain")]);
    /// assert_eq!(message.role, Role::User);
    /// ```
    pub fn tool_results(results: impl IntoIterator<Item = ToolResult>) -> Self {
        let parts = results.into_iter().map(ContentPart::ToolResult).collect();
        Self::new(Role::User, parts)
    }

    /// The text parts, joined without a separator.
    ///
    /// ```
    /// use oxbloom_ai::Message;
    ///
    /// assert_eq!(Message::user("Hi").text(), "Hi");
    /// ```
    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(|part| match part {
                ContentPart::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }
}

impl fmt::Debug for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Message")
            .field("role", &self.role)
            .field("parts", &self.content.len())
            .field("content", &self.content)
            .finish()
    }
}
