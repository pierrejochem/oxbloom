//! Between the types of this crate and those of the SDK.

use ::anthropic::types::beta::AnthropicBeta;
use ::anthropic::types::beta::messages::{
    BetaContentBlock, BetaContentBlockParam, BetaEffortLevel, BetaFallbacksParam,
    BetaJsonOutputFormat, BetaMessage, BetaMessageParam, BetaOutputConfig, BetaStopReason,
    BetaTextBlockParam, BetaTool, BetaToolInputSchema, BetaToolResultBlockParam, BetaToolUnion,
    BetaToolUseBlockParam, BetaUsage, MessageCreateParams,
};
use serde_json::Value;

use crate::http::temperature;
use crate::{
    AiError, ChatRequest, ChatResponse, ContentPart, Effort, Message, ProviderSettings, Role,
    StopReason, ToolCall, ToolSpec, Usage,
};

/// The kind of the provider and of its content parts.
pub(super) const KIND: &str = "anthropic";

/// The parameters of the call for `chat`, or [`AiError::InvalidRequest`] if it has no content or
/// a provider part that is not one of a reply.
pub(super) fn params(
    settings: &ProviderSettings,
    chat: &ChatRequest,
) -> Result<MessageCreateParams, AiError> {
    chat.check()?;
    let mut messages = Vec::new();
    let mut echoes_fallback = false;
    for message in &chat.messages {
        let blocks = blocks(message)?;
        echoes_fallback |= blocks.iter().any(is_fallback);
        if blocks.is_empty() {
            continue;
        }
        messages.push(match message.role {
            Role::User => BetaMessageParam::user(blocks),
            Role::Assistant => BetaMessageParam::assistant(blocks),
        });
    }
    if messages.is_empty() {
        return Err(AiError::InvalidRequest);
    }

    let model = chat.model.as_deref().unwrap_or(&settings.model);
    let max_tokens = chat.max_tokens.or(settings.max_tokens);
    let max_tokens = max_tokens.ok_or(AiError::Configuration)?;
    let mut params = MessageCreateParams::new(model, messages, i64::from(max_tokens));
    if let Some(system) = chat.system.as_deref().filter(|system| !system.is_empty()) {
        params = params.system(system);
    }
    if let Some(value) = chat.temperature {
        // The SDK has no field for it any more.
        params = params.extra_field("temperature", Value::Number(temperature(value)?));
    }
    if !chat.tools.is_empty() {
        let tools: Vec<BetaToolUnion> = chat.tools.iter().map(tool).collect();
        params = params.tools(tools);
    }
    if let Some(output) = output_config(settings.effort, chat.output.as_ref()) {
        params = params.output_config(output);
    }
    if settings.refusal_fallback {
        params = params.fallbacks(BetaFallbacksParam::Default);
    }
    // Without the beta the API refuses a `fallback` block of an earlier reply.
    if settings.refusal_fallback || echoes_fallback {
        params = params.betas(vec![AnthropicBeta::ServerSideFallback2026_07_01]);
    }
    Ok(params)
}

fn tool(tool: &ToolSpec) -> BetaToolUnion {
    let schema = BetaToolInputSchema::from_raw(tool.input_schema.clone());
    let tool = BetaTool::new(tool.name.as_str(), schema).description(tool.description.clone());
    BetaToolUnion::Custom(tool)
}

/// The one `output_config`, or `None` if neither the effort nor a schema is set.
fn output_config(effort: Option<Effort>, schema: Option<&Value>) -> Option<BetaOutputConfig> {
    if effort.is_none() && schema.is_none() {
        return None;
    }
    let mut config = BetaOutputConfig::new();
    if let Some(effort) = effort {
        config = config.effort(match effort {
            Effort::Low => BetaEffortLevel::Low,
            Effort::Medium => BetaEffortLevel::Medium,
            Effort::High => BetaEffortLevel::High,
            Effort::XHigh => BetaEffortLevel::XHigh,
            Effort::Max => BetaEffortLevel::Max,
        });
    }
    if let Some(schema) = schema {
        config = config.format(BetaJsonOutputFormat::new(schema.clone()));
    }
    Some(config)
}

/// The content of `message` without the parts of other kinds and empty text.
fn blocks(message: &Message) -> Result<Vec<BetaContentBlockParam>, AiError> {
    let mut blocks = Vec::new();
    for part in &message.content {
        match part {
            ContentPart::Text(text) if text.is_empty() => {}
            ContentPart::Text(text) => blocks.push(BetaTextBlockParam::new(text.as_str()).into()),
            ContentPart::Provider { kind, value } if kind == KIND => {
                if message.role != Role::Assistant {
                    return Err(AiError::InvalidRequest);
                }
                blocks.push(echo(value)?);
            }
            ContentPart::Provider { .. } => {}
            ContentPart::ToolUse(call) => {
                let block = BetaToolUseBlockParam::builder()
                    .id(call.id.as_str())
                    .input(call.sent_input().into_owned())
                    .name(call.name.as_str())
                    .build();
                blocks.push(BetaContentBlockParam::ToolUse(block));
            }
            ContentPart::ToolResult(result) => {
                let mut block = BetaToolResultBlockParam::new(result.id.as_str())
                    .content(result.content.clone());
                if result.is_error {
                    block = block.is_error(true);
                }
                blocks.push(BetaContentBlockParam::ToolResult(block));
            }
        }
    }
    // The API refuses the thinking of a model that another one took over from.
    if let Some(last) = blocks.iter().rposition(is_fallback) {
        let mut index = 0;
        blocks.retain(|block| {
            let superseded = index < last && is_thinking(block);
            index += 1;
            !superseded
        });
    }
    // The API wants the results of the calls before anything else of their message.
    blocks.sort_by_key(|block| !matches!(block, BetaContentBlockParam::ToolResult(_)));
    Ok(blocks)
}

fn is_fallback(block: &BetaContentBlockParam) -> bool {
    matches!(block, BetaContentBlockParam::Fallback(_))
}

fn is_thinking(block: &BetaContentBlockParam) -> bool {
    matches!(
        block,
        BetaContentBlockParam::Thinking(_) | BetaContentBlockParam::RedactedThinking(_)
    )
}

/// The block of an earlier reply, to be sent back. Any other type is refused: a `document` block,
/// for example, would make the API fetch a URL.
fn echo(value: &Value) -> Result<BetaContentBlockParam, AiError> {
    let block = serde_json::from_value::<BetaContentBlock>(value.clone())
        .map_err(|_| AiError::InvalidRequest)?;
    if is_kept(&block) {
        Ok(block.into())
    } else {
        Err(AiError::InvalidRequest)
    }
}

/// Whether a block of a reply is kept as a provider part.
fn is_kept(block: &BetaContentBlock) -> bool {
    matches!(
        block,
        BetaContentBlock::Thinking(_)
            | BetaContentBlock::RedactedThinking(_)
            | BetaContentBlock::Fallback(_)
    )
}

/// The response for a reply. Only the tools of the request are offered, so no block of a tool
/// that the provider runs can occur.
pub(super) fn response(reply: BetaMessage) -> Result<ChatResponse, AiError> {
    let stop_reason = match &reply.stop_reason {
        Some(BetaStopReason::EndTurn) => StopReason::End,
        Some(BetaStopReason::MaxTokens) => StopReason::MaxTokens,
        Some(BetaStopReason::StopSequence) => StopReason::StopSequence,
        Some(BetaStopReason::ToolUse) => StopReason::ToolUse,
        Some(BetaStopReason::Refusal) => StopReason::Refusal,
        _ => StopReason::Other,
    };
    let mut content = Vec::new();
    let mut blocks = reply.content;
    // At the token limit a call at the end may be only half there.
    if stop_reason == StopReason::MaxTokens
        && matches!(blocks.last(), Some(BetaContentBlock::ToolUse(_)))
    {
        blocks.pop();
    }
    for block in blocks {
        match block {
            BetaContentBlock::Text(block) if block.text.is_empty() => {}
            BetaContentBlock::Text(block) => content.push(ContentPart::Text(block.text)),
            BetaContentBlock::ToolUse(block) => content.push(ContentPart::ToolUse(ToolCall::new(
                block.id,
                block.name,
                block.input,
            ))),
            block if is_kept(&block) => content.push(ContentPart::Provider {
                kind: KIND.to_owned(),
                value: serde_json::to_value(&block).map_err(|_| AiError::Decode)?,
            }),
            _ => {}
        }
    }
    Ok(ChatResponse::new(
        Message::new(Role::Assistant, content),
        stop_reason,
        usage(&reply.usage),
        reply.model.as_str(),
    ))
}

/// The tokens of all attempts. After a refusal fallback, the counts of `usage` itself are those of
/// the last attempt only, and `iterations` has one entry for each. Without an entry that has
/// counts, those of `usage` are taken.
fn usage(usage: &BetaUsage) -> Usage {
    let tokens = |count: i64| u64::try_from(count).unwrap_or(0);
    let attempts = usage.iterations.iter().flatten();
    attempts
        .filter_map(|attempt| Some((attempt.input_tokens()?, attempt.output_tokens()?)))
        .map(|(input, output)| Usage::new(tokens(input), tokens(output)))
        .reduce(|sum, attempt| {
            Usage::new(
                sum.input_tokens.saturating_add(attempt.input_tokens),
                sum.output_tokens.saturating_add(attempt.output_tokens),
            )
        })
        .unwrap_or_else(|| Usage::new(tokens(usage.input_tokens), tokens(usage.output_tokens)))
}
