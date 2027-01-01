# ADR 0111: The tool loop runs what the application added and tells the model nothing about a failure

- **Status:** Accepted
- **Date:** 2027-01-01
- **Source:** the design spec `2027-01-01-ai-tool-loop-design.md` (a local file, not linked), its plan `2027-01-01-ai-tool-loop.md` and the implementation of that plan

## Context

[ADR 0110](0110-ai-tools-and-structured-output.md) gave the messages tool calls and results and ran nothing. Every application would write the same loop, and would have to get the limit on rounds, the errors and the logging right. This record covers slice AI 3b.

## Decision

**A `Tool` is a description and an async function.** `Tool::new` is the one way to make one; `#[tool]` on a function and `#[tools]` on an impl generate calls of it. The attribute reads the description from the doc comment, which is required, and the schema from the parameters.

**`ToolLoop` runs the calls.** It uses only `ChatModel::chat`, one call after another, for at most 10 rounds by default. Adding a tool allows it to run; `approve` can refuse a single call.

**Only a finished reply is acted on.** The calls of a reply that was cut off are not run. Of a reply whose calls are not run, the messages that the loop gives back keep only the text: no provider accepts a call without a result, and Anthropic does not accept a message that ends in thinking. A log line names only tools that exist, because any other name is the model's own text.

**Arguments that are no JSON do not end the run.** The OpenAI adapter gave `Decode` for them ([ADR 0110](0110-ai-tools-and-structured-output.md)), which some weaker models behind compatible servers cause. It now keeps the text as a string in `ToolCall::input`. The loop fails such a call like any other argument that is no object, and a call with no object goes back to a provider with `{}`, because a server may refuse anything else.

**A failure says nothing.** The model is told `the call failed` for an unknown name, arguments that do not fit, an error of the tool and a result that does not serialize. The error of a tool is dropped, not logged: it may hold what neither the model nor a log may see.

**A stopped loop keeps what happened.** `ToolLoopError` carries the messages and the usage, because tools that ran may have changed something.

## Consequences

Good:

- An application registers functions and gets an answer, and no content reaches a log.
- No new dependency and no change of `ChatModel`.

Bad:

- A developer sees that a tool failed and not why, unless the tool logs it.
- No streaming, no parallel calls, no plain functions, no timeout around a tool.
- A panic in a tool is not caught.

## Alternatives considered

- **Methods only or functions only**: one macro form less, and then either no access to services or two attributes for every small tool.
- **The loop as a `ChatModel`** that wraps another: it would fit behind the trait and lose the messages and the summed usage.
- **Sending the error's text to the model**: it could correct itself better, and would read whatever the error holds.
