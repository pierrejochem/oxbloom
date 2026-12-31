# ADR 0110: Tool calls and structured output use an own schema derive, and nothing is run

- **Status:** Accepted
- **Date:** 2026-12-31
- **Source:** the design spec `2026-12-31-ai-tools-design.md` (a local file, not linked), its plan `2026-12-31-ai-tools.md` and the implementation of that plan

## Context

An application wants to let a model call its functions, and to get a typed value back instead of free text. Both need a JSON schema of a Rust type, and both put text that a model wrote into the hands of the application. [ADR 0107](0107-ai.md) set the message types and the rules for logs and errors.

This record covers slice AI 3a: tool calls and structured output. A `#[tool]` attribute and the loop that runs tools until the model answers are slice AI 3b.

## Decision

**An own derive for the schema.** `#[derive(Schema)]` lives in `oxbloom-macros` and implements `oxbloom_ai::Schema`. It covers structs with named fields, enums with unit variants, `bool`, `String`, the integers up to 64 bit, `f32`, `f64`, `Vec` and `Option`. It follows the `serde` attributes `rename` and `rename_all` and accepts `default`, `alias` and `deny_unknown_fields`. **Anything else is a compile error**, because a schema that says something other than what `serde` parses is worse than none. An object requires every field and allows no other, and an `Option` field may be `null`, which is the one form that the strict modes of both providers take.

**A schema keeps the order of the fields.** A model writes the fields of an answer in the order of the schema, so a struct that asks for the reasoning before the answer has to stay that way. `oxbloom-ai` therefore turns on the feature `preserve_order` of `serde_json`, which the `anthropic` feature already did.

**The messages carry calls and results.** `ContentPart::ToolUse` and `ContentPart::ToolResult` are new parts. A call is accepted back only in an assistant message and a result only in a user message. The provider blocks that may be echoed to Anthropic stay the three of ADR 0107.

**Nothing is run.** A reply with a call has `StopReason::ToolUse`, and the application decides what to do. A name and its arguments come from the model and are untrusted input.

**Only whole calls are handed out.** A stream gives each call once, complete, after the text. At the token limit a call that is not whole is left out: the OpenAI adapter drops a last call whose arguments are not finished, and the Anthropic adapter drops a `tool_use` at the end of the reply, finished or not.

**Structured output is checked by parsing.** `ChatRequest::output` sends the schema, and `ChatResponse::parse` accepts only a reply that the model finished. A cut, refused or different reply is `AiError::Output`, without content. There is no automatic retry, because it would be billed again.

## Consequences

Good:

- No new runtime dependency, and no change of the trait `ChatModel`.
- Arguments, results and replies stay out of logs, errors and `Debug`.

Bad:

- `preserve_order` holds for the whole application, also without the `anthropic` feature.
- The derive knows few types. There are no maps, tuples, enums with data or limits on numbers and lengths.
- The derive has to follow `serde` by hand.
- A compatible server may ignore the schema; the reply then fails to parse.
- The OpenAI protocol has no field for a failed result, so `is_error` is dropped there.

## Alternatives considered

- **The `schemars` library**: mature and much wider, but a public dependency whose versions every user would share.
- **Schemas written by hand**: every type twice, with nothing that keeps the two alike.
