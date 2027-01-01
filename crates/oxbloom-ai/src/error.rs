use std::error::Error;
use std::fmt;
use std::time::Duration;

/// Why a call to a model failed. No variant holds text of a request or of a reply.
///
/// A model that refuses to answer is not an error: see [`StopReason`](crate::StopReason).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AiError {
    /// The provider did not accept the key.
    Authentication,
    /// The provider limits the calls; `retry_after` is the wait it asked for.
    RateLimited {
        /// The wait the provider asked for, if it did.
        retry_after: Option<Duration>,
    },
    /// The provider refused the request.
    InvalidRequest,
    /// The provider could not be reached or failed.
    Unavailable,
    /// The call took too long. The provider may still have done the work and billed it.
    Timeout,
    /// The reply is larger than the configured limit.
    ResponseTooLarge,
    /// The reply could not be read.
    Decode,
    /// The provider cannot do what was asked.
    Unsupported,
    /// The provider is not configured correctly.
    Configuration,
    /// The reply does not match the schema asked for, or is not complete.
    Output,
    /// A [`ToolLoop`](crate::ToolLoop) reached its most rounds and the model asked for more.
    ToolRounds,
}

impl AiError {
    /// The name of the variant for the span of a call.
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::Authentication => "authentication",
            Self::RateLimited { .. } => "rate_limited",
            Self::InvalidRequest => "invalid_request",
            Self::Unavailable => "unavailable",
            Self::Timeout => "timeout",
            Self::ResponseTooLarge => "response_too_large",
            Self::Decode => "decode",
            Self::Unsupported => "unsupported",
            Self::Configuration => "configuration",
            Self::Output => "output",
            Self::ToolRounds => "tool_rounds",
        }
    }
}

impl fmt::Display for AiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Authentication => "the provider did not accept the key",
            Self::RateLimited { .. } => "the provider limits the calls",
            Self::InvalidRequest => "the provider refused the request",
            Self::Unavailable => "the provider is not available",
            Self::Timeout => "the call to the provider timed out",
            Self::ResponseTooLarge => "the reply of the provider is too large",
            Self::Decode => "the reply of the provider could not be read",
            Self::Unsupported => "the provider does not support this",
            Self::Configuration => "the provider is not configured correctly",
            Self::Output => "the reply does not match the schema",
            Self::ToolRounds => "the model asked for more rounds of tool calls than allowed",
        })
    }
}

impl Error for AiError {}
