# Server-sent events

A handler can send events to a browser one at a time, for example the answer of a model while it is written. The decisions are in [ADR 0109](../adr/0109-server-sent-events.md). It needs no feature of `oxbloom-web`.

## Sending events

Return `Sse` with a stream of `Event`s.

```rust
use oxbloom_web::{Event, Sse};

async fn countdown() -> Sse {
    Sse::new(futures_util::stream::iter([
        Event::data("two").id("2"),
        Event::data("one").id("1"),
        Event::data("").event("done"),
    ]))
}
```

`Event::data` is the payload; `event` names it, `id` numbers it and `retry` tells the browser how long to wait before it reconnects. `Event::comment` is ignored by browsers. A line break in the data starts a new `data` line, so text from outside cannot forge an event.

The response has status 200, `content-type: text/event-stream`, `cache-control: no-cache` and `x-accel-buffering: no`.

## A model answer

`oxbloom-web` knows nothing about [AI models](38-ai.md#ai-models). The application maps a `ChatStream` to events:

```rust
use futures_util::stream;
use oxbloom_ai::{ChatEvent, ChatStream};
use oxbloom_web::{Event, Sse};

fn answer(chat: ChatStream) -> Sse {
    Sse::new(stream::unfold(Some(chat), |state| async move {
        let mut chat = state?;
        loop {
            match chat.next().await? {
                Ok(ChatEvent::Text(piece)) => return Some((Event::data(piece), Some(chat))),
                Ok(ChatEvent::End(_)) => return Some((Event::data("").event("done"), None)),
                Ok(_) => {}
                Err(_) => return Some((Event::data("").event("failed"), None)),
            }
        }
    }))
}
```

Call `ChatModel::stream` in the handler, before you return `Sse`: an error there can still be answered with a status. A real application also looks at the `stop_reason` of `End`; see [Streaming](38-ai.md#streaming).

## In the browser

- **Send a last event** such as `done`, and close there. `EventSource` reconnects when a stream ends, which would ask the model again and cost again.
- **`EventSource` can only send `GET`.** Send a prompt with `fetch` and `POST` and read the body, not in the query string, which lands in logs. With [CSRF protection](22-csrf.md) on, the `POST` needs the token.

## The life of a stream

- The server takes the next event only when it can write, so a slow browser does not fill memory.
- **Keep-alive:** after 15 seconds without an event a comment is sent; see `Sse::keep_alive` and `no_keep_alive`.
- **Disconnect:** the stream is dropped, and with it for example the request to the model. On a quiet stream the server notices no later than with the next keep-alive.
- **Shutdown:** open streams end when it starts. Only a client that has stopped reading can hold one until `shutdown_timeout`. The browser sees an end without your `done` event.
- **Panic:** the connection is broken off, so the answer does not look complete. Events that were not written yet are lost. The panic message is not logged by the server.
- **The stream runs outside the request.** There is no security principal or trace context inside it; read what you need before.

## Filters

Security, CORS and your own filters see the response before the stream is sent, with an empty body: they can change status and headers, not events. A filter that returns another response drops the stream. `HEAD` gets the headers only.

The access log and the metrics measure until the response headers, not the length of the stream.

## Testing

`TestClient` reads a stream to its end, so `text()` is what was sent:

```text
id: 2
data: two

```

For an endless stream call `App::handle` and read the chunks of `take_event_stream(&mut response)` yourself.

## Limits

There is no limit on the number or the length of open streams, and no write timeout for a client that stops reading. There are no other streaming bodies and no WebSockets.
