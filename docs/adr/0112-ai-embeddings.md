# ADR 0112: Embedding providers have their own trait, registry and configuration section

- **Status:** Accepted
- **Date:** 2027-01-02
- **Source:** the design spec `2027-01-02-ai-embeddings-design.md` (a local file, not linked), its plan `2027-01-02-ai-embeddings.md` and the implementation of that plan

## Context

Searching an application's own documents needs vectors of texts. [ADR 0107](0107-ai.md) gave `oxbloom-ai` chat only. The model for vectors is usually another one than for chat, and often on another server. This record covers slice AI 4a.

## Decision

**A trait of its own.** `EmbeddingModel` stands beside `ChatModel`, with the registry `AiEmbeddings` and `EmbeddingModelSource` as for chat.

**A configuration section of its own.** `ai.embeddings.*` is the provider `default`, `ai.embeddings.providers.<name>.*` a named one. Nothing is inherited from `ai.*`, so a key for the chat server is never sent to another one.

**One adapter, for the OpenAI-compatible protocol**, feature `openai`. Anthropic has no embeddings.

**A list goes in batches**, one after the other, of at most `max-batch-size` texts (32 by default). The call gives all vectors or none.

**A reply that does not line up is refused.** Vectors are placed by their `index`. A missing, repeated or unknown index, an empty vector, a number that does not fit an `f32` and vectors of different lengths are `Decode`, also across batches. A wrong vector would otherwise be stored and found only much later.

## Consequences

Good:

- An application that only embeds needs no chat provider, and the other way round.
- Retries, TLS, proxy rules and error mapping are those of chat. No new dependency.

Bad:

- A server that chat and embeddings share is configured twice.
- A failure in a late batch throws away what was already paid for.
- The protocol does not say how long a text may be, so a text that is too long fails at the server as `InvalidRequest`.

## Alternatives considered

- **A key `embedding-model` on the chat provider**: less to write, and then no other server for embeddings and none without a chat provider.
- **Providers in code only**: nothing to configure, and no change of model without a build.
- **Parallel batches**: faster, and then rate limits and partial failures to handle.
