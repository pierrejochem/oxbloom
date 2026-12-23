# Tracing

When one request crosses several services, nobody can tell which log lines belong together. Oxbloom gives every HTTP request a W3C trace context: a valid incoming `traceparent` header is continued, otherwise a new trace starts. The request runs inside the span `http.request`, the trace id and the span id are written into every log line of the request, application code can read the context with `TraceContext::current()`, and the interceptor `TracePropagation` carries the context into the calls of `oxbloom-http-client`. This is module M2, part b1. Nothing is exported: sending spans to an OpenTelemetry collector is part b2 and is not built.

```toml
# Cargo.toml
oxbloom-boot = { version = "0.1", features = ["tracing", "logging"] }   # `tracing` turns `web` on
oxbloom-observability = { version = "0.1", features = ["tracing"] }     # only to use `TraceContext` in your code
```

The decisions are in [ADR 0099](../adr/0099-tracing.md), and every public item has an example in the [API reference](../API.md#417-oxbloom-observability). The metrics of the same crate are in [Metrics](30-metrics.md#metrics).

The cargo feature `tracing` of `oxbloom-observability` adds the module and the filter; it needs the feature `web` and the `rt` feature of `tokio`, and no other third-party crate. The feature `tracing` of `oxbloom-boot` turns on `web` and registers `TracingAutoConfiguration`. The feature `http-client` of `oxbloom-observability` adds `TracePropagation` and implies `tracing`. A build without these features is unchanged.

## Configuration

```toml
[management.tracing]
enabled         = true
trust-incoming  = true
```

| Key | Default | Meaning |
|---|---|---|
| `management.tracing.enabled` | `true` | Only `true`, or a missing key, registers the filter. The key is read as text and compared with `true`, so any other value, for example `yes`, `1` or `false`, silently skips the whole group with no error and no filter; the skip shows up in the conditions report. Metrics behave the same way. |
| `management.tracing.trust-incoming` | `true` | `false` ignores the headers `traceparent` and `tracestate` and starts a new trace for every request. |

An unknown key under `management.tracing`, or a value of `trust-incoming` that is not a boolean, fails the start with an error that names the key and never shows the value. `ActuatorSettings` accepts the table `management.tracing` with the feature `tracing` of `oxbloom-actuator`, which the feature `tracing` of `oxbloom-boot` turns on when the actuator is in use. The keys are listed by `TracingSettings::PROPERTIES` and by `TracingAutoConfiguration::properties()`.

Set `trust-incoming = false` on a service that faces the internet. Anyone can send a `traceparent`, so a trusted header lets a client choose the trace id that appears in your logs and join your requests to a trace of its own. The ids are still checked (see [Header rules](#header-rules)), so the worst case is a trace id the client picked, never text of the client's choosing. With `false`, the incoming `traceparent` is neither continued nor logged. Services behind an edge service keep the default so the trace runs through the whole system.

If the application registers a `TracingFilter` of its own, boot does not add a second one.

## The span

`TracingFilter` runs the rest of the chain inside the span `http.request`. The span has the level ERROR and the target `oxbloom::trace`, and these fields:

| Field | Value |
|---|---|
| `trace_id` | 32 lowercase hex digits. The caller's id when a valid `traceparent` was continued, otherwise a new one. |
| `span_id` | 16 lowercase hex digits. Always new for this request. |
| `parent_span_id` | The caller's span id. Present only when a valid incoming `traceparent` was continued. |
| `method` | One of the nine standard methods (`GET`, `HEAD`, `POST`, `PUT`, `DELETE`, `CONNECT`, `OPTIONS`, `TRACE`, `PATCH`), or `OTHER`. |
| `uri` | The pattern of the matched route, for example `/users/{id}`, or `UNMATCHED`. Never the raw path. |
| `status` | The status code of the answer. |

`uri` and `status` are known only when the chain has answered. The filter records them on the span after the chain returns. They are therefore on the span, which a span consumer sees when it closes, and not on the log lines written inside the request. The request log line (see [Logging](07-logging.md#request-logging)) runs inside the chain: it carries the ids through the span and keeps its own `status` field, but the span's `uri` and `status` are not yet set when it is written. The raw path, the query string, header values and the `tracestate` never become a field.

A request future that is dropped before the chain returns, for example because the client went away, closes the span without `uri` and `status`. No context is left behind for the next request on the thread. Error handling (-300) sits inside the tracing slot, so a handler panic is answered 500 inside the chain and the span gets that status, and the `request panicked` event and the request log line carry the ids. A panic in a filter between the tracing slot and error handling is caught outside the whole chain and answered 500, and it leaves the span without `uri` and `status`.

The filter adds no header to the response and never echoes a trace header, also not in an error answer.

### Where the filter sits

The slot is `order::TRACING`, -450. It is inside the metrics timer (`METRICS`, -500) and outside the request log (-400), CORS, error handling and the security chain, so those and the handler run inside the span and `TraceContext::current()` works in a handler behind authentication. A request that the security chain rejects with 401 or 403 is logged with the ids too. The slots are in [Errors and filter order](09-errors-and-filter-order.md#filter-order).

## Trace ids in log lines

Log lines take the ids from the span scope, not from the task-local context: `oxbloom-logging` reads the fields `trace_id` and `span_id` of the nearest enclosing span that declares both as string fields. A nearer application or library span that declares both therefore wins over `http.request`. A line written inside a child span of the request therefore has them too. A line outside any request is unchanged.

**JSON.** The line has the top-level keys `trace_id` and `span_id` (the line below is illustrative, not captured output):

```json
{"level":"info","message":"created todo","span":{"method":"POST","name":"http.request","span_id":"d4ac0a8a2f3e10c4","trace_id":"4bf92f3577b34da6a3ce929d0e0e4736"},"span_id":"d4ac0a8a2f3e10c4","target":"todos","thread":"tokio-runtime-worker","timestamp":"2026-12-23T09:30:12.481Z","trace_id":"4bf92f3577b34da6a3ce929d0e0e4736"}
```

The two keys are written last and win over an event field of the same name, and over a built-in field that `logging.json.names` renamed to `trace_id` or `span_id`, so a forged `trace_id` event field of the application never replaces the ids of the span. This holds for event fields only: a span of the application that declares both fields is the nearest one and supplies the ids itself. They also appear when `logging.json.fields.span` is `false`. A nearer span that declares both fields but has not recorded both, or whose value is not a string, is skipped for an outer one.

**Text.** The three text formats are the stock `tracing-subscriber` formatters, and they print the fields of the enclosing span in their own way. Oxbloom did not change them. With the span fields `trace_id` and `span_id`, as checked in the tests of `oxbloom-logging`:

| Format | Shape |
|---|---|
| `full` | `<time>  INFO http.request{trace_id=<T> span_id=<S>}: app: inside` |
| `compact` | `<time>  INFO http.request: app: inside trace_id=<T> span_id=<S>` |
| `pretty` | `<time>  INFO app: inside`, then a line `at <file>:<line>` and a line `in oxbloom::trace::http.request with trace_id: <T>, span_id: <S>` |

The span of a real request has more fields than these two. The formatters also print `method` and, for a continued trace, `parent_span_id`; the order of the fields is the formatters' business. `uri` and `status` come only after the chain has returned, so they are not on a line inside the request. Use the JSON format for machine use; the three text formats are for reading.

### The level rule

The span is created at level ERROR with the target `oxbloom::trace`. A span is skipped when its level or its target is switched off, so:

- A root level such as `warn`, and a level directive for another target, keep the span; so does a directive for `oxbloom::trace` itself at `info`, `warn` or `error`. The ids are in the log lines at every root level except `off`.
- A directive that turns the target `oxbloom::trace` off, or a root level of `off`, removes the span, and the log lines then have no ids. Do not set it unless you want that:

```toml
[logging.level]
"oxbloom::trace" = "off"
```

## Reading the context in your code

`TraceContext::current()` returns the context of the running request, or `None` outside a request. It has the public fields `trace_id`, `span_id`, `parent_span_id` and `sampled`. `TraceId` and `SpanId` print as lowercase hex and parse from it.

```rust
use oxbloom_observability::TraceContext;

async fn handler() -> String {
    TraceContext::current().map(|c| c.trace_id.to_string()).unwrap_or_default()
}
```

The context lives in a `tokio` task-local. A task that the handler starts with `tokio::spawn` is a new task and does not inherit it, so `current()` is `None` there and a `TracePropagation` call sends no header. Carry the context over with `TraceContext::scope`:

```rust
use oxbloom_observability::TraceContext;

async fn handler_with_background_work() {
    if let Some(context) = TraceContext::current() {
        tokio::spawn(context.scope(async {
            // `TraceContext::current()` works here.
        }));
    }
}
```

The log lines of a spawned task carry the ids only if the task also runs inside the span, for example with `tracing::Instrument` and `Span::current()` taken in the handler. `scope` carries the task-local context only.

`TraceContext::new_root()` starts a trace for work that has no request, such as a scheduled task. `child()` makes the context of a new span below another one, `parse_traceparent(&str)` parses a header value, and `traceparent()` writes a context as a version `00` header value. The `sampled` flag is carried to the next hop and does nothing else: a request that is not sampled still gets ids in the logs, and there is no sampling decision in Oxbloom.

## Header rules

The filter reads the headers `traceparent` and `tracestate` of a request, and only when `trust-incoming` is `true`. It reads at most two values of each header, so a request with many duplicate headers costs the same as one with two.

A `traceparent` is continued only when there is exactly one and it is valid (W3C Trace Context, level 1):

- The form is `version-traceid-parentid-flags` in lowercase hex. Uppercase hex, a wrong length and a missing or misplaced `-` are invalid.
- Version `00` is exactly 55 bytes; extra fields make it invalid. A higher version other than `ff` is accepted when the first four fields parse and the value is exactly 55 bytes or is longer with a `-` after the flags. Version `ff` is invalid.
- A trace id or a parent id of all zeros is invalid.
- A value over 512 bytes is invalid and is not parsed.
- Several `traceparent` headers are invalid.

An invalid or missing header starts a new trace with the flags `01` (sampled). A continued trace keeps the caller's flags, masked with `0x03`. The new request has a new span id, and the caller's id is its `parent_span_id`. An invalid header is dropped: its text is never logged, never put in a span field and never repeated in an error message.

A `tracestate` is continued unchanged only when the `traceparent` was valid, there is exactly one `tracestate` header, and its value is 1 to 512 bytes of printable ASCII (0x20 to 0x7e). Otherwise it is dropped. It is handed on to outgoing calls but is never logged and never shown by the `Debug` output of a `TraceContext`.

Trace ids are random 128-bit values and span ids random 64-bit values from `std::hash::RandomState`, mixed with a counter and the clock. They are not cryptographic: do not use a trace id as a secret or a session token. An id is never all zeros.

## Outgoing calls

`TracePropagation` (feature `http-client`) is an `Interceptor` of `oxbloom-http-client`. Boot does not register it. Add it to the client yourself:

```rust
use std::sync::Arc;
use oxbloom_http_client::{HttpClient, InterceptedClient};
use oxbloom_observability::TracePropagation;

fn traced(client: Arc<dyn HttpClient>) -> InterceptedClient {
    InterceptedClient::new(client).with(Arc::new(TracePropagation::new()))
}
```

Inside a request, or inside `TraceContext::scope`, the interceptor takes a child of the current context and sets the `traceparent` header of the call: the trace id of the request, a new span id and the flags of the request. It sets the `tracestate` header when the context has one and removes a `tracestate` that the caller set. A `traceparent` that the caller set is replaced. It never forwards a header value that it did not build from the context. It logs one `debug` event at the target `oxbloom::trace` with the fields `trace_id`, `client_span_id` (the new span id) and `method`, and never the URL or a header value.

- **One new span id per logical call.** `InterceptedClient` over `RetryingClient` runs the interceptor once, so the attempts of a retry all carry the same span id. With `RetryingClient` over `InterceptedClient`, every attempt goes through the interceptor and gets its own span id.
- **Outside a request** there is no context, and the request is left exactly as it was. A `traceparent` that the caller set stays and is forwarded; nothing is added or removed.
- **A spawned task** carries no header unless it runs in `TraceContext::scope`.
- **Every host gets the header.** The interceptor does not look at the target of the call. Register it only on clients that call services you run or trust to see your trace ids.

`Request::remove_header(name)` of `oxbloom-http-client`, which the interceptor uses, removes every value of a header in place and returns whether there was one.

## Security

- Only validated ids are logged. A header that fails validation is dropped, so a client cannot put control characters, line feeds, quotes or long text into a log line, a span field or an error answer through `traceparent` or `tracestate`. The tests send such values, including a 10 KB value, invalid UTF-8 and duplicates, and check that neither the log output nor the response contains them.
- Memory and time are bounded: a value is read to at most 512 bytes, at most two values of each header are looked at, and validation does not allocate (a kept `tracestate` is copied once).
- The `tracestate` is never logged and never in a `Debug` output.
- No header is echoed: not in a normal answer and not in an error answer.
- With `trust-incoming = false` the headers are ignored. With `enabled = false` no filter is registered and a request is not changed.
- Nothing is sent anywhere. The ids are in your own logs and in the headers of the calls you make through the interceptor.

## Not implemented

- Export of spans, including OTLP to an OpenTelemetry collector (M2b part 2, open). `tracing` stays the only facade; the export will hang on the span of this slice.
- A sampling decision. The `sampled` flag is only carried.
- Baggage, the B3 headers and the Jaeger headers.
- Spans for handlers, database calls, tasks or retries, and a tracing endpoint in the actuator.
- Automatic registration of `TracePropagation` in `HttpClientAutoConfiguration`.
- An id in the response headers. A client that wants to find its request in the logs sends its own `traceparent` to a service that trusts it.

## Limits

- **`uri` and `status` are on the span only,** after the chain returns, and not on the lines written inside the request. A dropped request leaves the span without them.
- **The context does not reach spawned tasks.** Use `TraceContext::scope`, and instrument the task with the span for its log lines.
- **A panic in a filter between the tracing slot (-450) and error handling (-300)** is caught and logged by the outer panic guard, outside the span, so that log line has no ids, and the span gets no `uri` and `status`. The answer is 500.
- **Two `TracingFilter`s nest, with sibling contexts.** Each filter builds its context from the incoming headers, not from the context of the other one, so both are children of the same incoming span (or two unrelated new traces when there is no valid header). The inner filter supplies `TraceContext::current` to the handler, and its span sits inside the span of the outer one, so the two spans have different ids. Register an application filter as a `TracingFilter` bean so that the filter of boot stands down.
- **A directive that switches `oxbloom::trace` off removes the ids from the log lines.**
- **A non-boolean `management.tracing.enabled` silently disables the group,** as it does for metrics.
- **The text formats show the ids as the stock formatters print span fields.** Only the JSON format has the top-level keys.
- **With the boot features `metrics` and `http-client` but not `tracing`,** the trace module is compiled in and nothing registers it.
- **Every request allocates the pattern `String` read from the route slot and the `Arc` of the slot.** This is the same cost as the metrics filter and is not cached.
