# ADR 0109: Server-sent events travel as a stream attached to a normal response

- **Status:** Accepted
- **Date:** 2026-12-30
- **Source:** the design spec `2026-12-30-web-sse-design.md` (a local file, not linked), its plan and the implementation of that plan

## Context

[ADR 0059](0059-whole-in-memory-bodies.md) keeps response bodies whole in memory, and `Response` is `http::Response<Bytes>` for every handler, filter and test. A model answer should reach the browser while it is written ([ADR 0108](0108-ai-streaming.md)).

## Decision

`Sse` turns into a `Response` with an empty body; the encoded event stream is in its extensions. After the filters the server takes it (`take_event_stream`) and sends it as the body. The pipeline treats an attached stream as a body: the error renderer leaves it alone and `HEAD` drops it. The server ends open streams when shutdown starts, and breaks the connection off when a stream panics. `TestClient` reads a stream to its end.

## Consequences

Good:

- No existing handler, filter or test changes, and security and header filters apply to event streams.

Bad:

- Filters cannot see or change events.
- A filter that reads the body sees an empty one.
- Still no streaming for downloads, static files or compression.
- Events not yet written when a stream panics are lost.

## Alternatives considered

- **A body type that is whole or streamed**: cleaner, and it would open downloads, but it breaks every user of `Response`.
- **Separate routes for event streams**: security and filters would have to be wired a second time.
