//! A reply that is read while it is written. The SDK builds the message from the events.

use std::collections::VecDeque;

use ::anthropic::StreamError;
use ::anthropic::streaming::BetaMessageStream;
use ::anthropic::types::beta::messages::MessageCreateParams;
use ::anthropic::{CallError, Client};
use futures_util::stream;
use oxbloom_http_client::HttpClientError;

use super::quiet::{SilencedStream, silenced};
use super::{call_error, map};
use crate::http::transport_error;
use crate::retry::Attempt;
use crate::{AiError, ChatEvent, ChatStream, ContentPart};

/// Asks for a stream once, and returns as soon as the reply has started.
pub(super) async fn open(client: &Client, params: &MessageCreateParams) -> Attempt<ChatStream> {
    let call = async {
        let messages = client.beta().messages();
        messages.create_stream(params).accumulate().await
    };
    let reply = match silenced(call).await {
        Ok(reply) => reply,
        Err(error) => return failed(&error),
    };
    // A proxy page, or a server that ignores `stream`, must not pass for an answer.
    let is_events = reply
        .header("content-type")
        .is_some_and(|value| value.starts_with("text/event-stream"));
    // The SDK logs when it is dropped, too.
    let events = SilencedStream::new(stream::unfold(State::Reading(Box::new(reply)), next));
    if is_events {
        Attempt::Done(Ok(ChatStream::new(events)))
    } else {
        Attempt::Done(Err(AiError::Decode))
    }
}

fn failed(error: &CallError) -> Attempt<ChatStream> {
    match call_error(error) {
        (error, true, after) => Attempt::Retry { error, after },
        (error, false, _) => Attempt::Done(Err(error)),
    }
}

enum State {
    Reading(Box<BetaMessageStream>),
    /// What follows the last piece of text.
    Ending(VecDeque<ChatEvent>),
    Failed,
}

/// The next event of the answer, for [`stream::unfold`].
async fn next(mut state: State) -> Option<(Result<ChatEvent, AiError>, State)> {
    loop {
        state = match state {
            State::Reading(mut reply) => match reply.try_next().await {
                Ok(Some(event)) => match event.text_delta() {
                    Some(piece) if !piece.is_empty() => {
                        let piece = ChatEvent::Text(piece.to_owned());
                        return Some((Ok(piece), State::Reading(reply)));
                    }
                    _ => State::Reading(reply),
                },
                Ok(None) => match ending(*reply).await {
                    Ok(events) => State::Ending(events),
                    Err(error) => return Some((Err(error), State::Failed)),
                },
                Err(error) => return Some((Err(stream_error(&error)), State::Failed)),
            },
            State::Ending(mut events) => {
                let event = events.pop_front()?;
                return Some((Ok(event), State::Ending(events)));
            }
            State::Failed => return None,
        };
    }
}

/// The blocks that only Anthropic understands, then the whole answer.
async fn ending(reply: BetaMessageStream) -> Result<VecDeque<ChatEvent>, AiError> {
    let message = reply
        .final_message()
        .await
        .map_err(|error| stream_error(&error))?;
    let response = map::response(message)?;
    let mut events: VecDeque<_> = response
        .message
        .content
        .iter()
        .filter(|part| !matches!(part, ContentPart::Text(_)))
        .map(|part| ChatEvent::Part(part.clone()))
        .collect();
    events.push_back(ChatEvent::End(response));
    Ok(events)
}

/// The error of a reply that broke off.
fn stream_error(error: &StreamError) -> AiError {
    // The error of the client says best what happened.
    if let Some(error) = error.downcast_ref::<HttpClientError>() {
        return transport_error(error).0;
    }
    match error {
        StreamError::Timeout(_) => AiError::Timeout,
        StreamError::Decode(error) if error.is_too_large() => AiError::ResponseTooLarge,
        StreamError::Event(_) | StreamError::Connection(_) => AiError::Unavailable,
        _ => AiError::Decode,
    }
}
