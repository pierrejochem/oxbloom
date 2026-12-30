# ADR 0108: A model answer is streamed through `HttpClient::execute_stream`, ends in an event with the whole answer and is retried only while it opens

- **Status:** Accepted
- **Date:** 2026-12-30
- **Source:** the streaming design spec `2026-12-30-ai-streaming-design.md` (a local file, not linked), its plan `2026-12-30-ai-streaming.md` and the implementation of that plan

## Context

[ADR 0107](0107-ai.md) gave `oxbloom-ai` chat with a complete reply. An application wants to show the answer while the model writes it. `HttpClient` returned a buffered body only, and the Anthropic SDK logs what it reads and was silenced for one call at a time. This is slice AI 2a; server-sent events in `oxbloom-web` are a slice of their own.

## Decision

**One client type.** `HttpClient` gets `execute_stream`, whose default returns `HttpClientError::Unsupported`. `ReqwestClient`, `InterceptedClient`, the configured client of `oxbloom-boot` and `MockHttpClient` implement it, `RetryingClient` forwards it without a retry, and `BearerRetryClient` keeps the default. There is no fallback to `execute`: a "stream" that reads the whole reply first would look like streaming and not be it. `ChatModel::stream` has a default of `AiError::Unsupported` for the same reason.

**The last item holds the whole answer.** A `ChatStream` gives `Text` pieces, then `Part` blocks that only one provider understands, then `End` with the same `ChatResponse` that `chat` would return, or an error. `ChatStream` itself enforces this for every model: nothing follows `End` or an error, and a source that stops early gives `Unavailable`. A cut-off answer never looks complete.

**Retries only while opening.** `stream` returns when the provider has accepted the request, with the retry rule of ADR 0107. After that nothing is repeated, so no text arrives twice.

**Two time limits, one size limit.** `timeout` limits the wait for the response headers. There is no limit on the whole stream; `stream-idle-timeout` (default 60 seconds) limits each wait for more data, and the time the application takes between two reads does not count. `max-response-bytes` limits all bytes of the stream. Both adapters enforce it themselves, so it holds for a model built with `with_client` too, unlike in `chat`.

**The OpenAI adapter parses the events itself.** The format is small, and the adapter needs only the `data` of each event. A reply whose content type is not `text/event-stream` is a `Decode` error.

**A second SDK client for Anthropic.** The SDK builds the message with `create_stream(..).accumulate()`. A second client whose transport hands over the body as it arrives serves `stream`, so `chat` is unchanged. The stream of the SDK is polled **and dropped** under the silent subscriber of ADR 0107, and the HTTP client is heard while its chunks are read.

## Consequences

Good:

- An application reads an answer while it is written, and dropping the stream cancels the request.
- `chat` behaves as before.

Bad:

- Every wrapper of `HttpClient` has to forward `execute_stream`, or streaming through it is `Unsupported`. `BearerRetryClient` and wrappers of an application are such cases.
- After a refusal fallback the pieces already delivered may be those of the model that declined. `End` is authoritative.
- The span `ai.chat` lasts as long as the application takes to read the stream, so `duration_ms` includes its pauses.
- A second SDK client per provider.

## Alternatives considered

- **A second trait `StreamingHttpClient`**: explicit in the types, but adapters would need two client objects and `with_client` would change.
- **The adapters calling `reqwest` directly**: the smallest change, but it bypasses interceptors, mocks and the configured client.
- **A default that falls back to `execute`**: every client would "stream", and none of the added value would be there.
