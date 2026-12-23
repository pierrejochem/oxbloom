# Tracing

When one request crosses several services, nobody can tell which log lines belong together. Oxbloom gives every HTTP request a W3C trace context: a valid incoming `traceparent` header is continued, otherwise a new trace starts. The request runs inside the span `http.request`, the trace id and the span id are written into every log line of the request, application code can read the context with `TraceContext::current()`, and the interceptor `TracePropagation` carries the context into the calls of `oxbloom-http-client`. This is module M2, part b1. Part b2 sends the span of every sampled request to an OpenTelemetry collector over OTLP/HTTP with JSON; it is off by default and described in [Exporting spans (OTLP)](#exporting-spans-otlp).

```toml
# Cargo.toml
oxbloom-boot = { version = "0.1", features = ["tracing", "logging"] }   # `tracing` turns `web` on
oxbloom-observability = { version = "0.1", features = ["tracing"] }     # only to use `TraceContext` in your code
oxbloom-boot = { version = "0.1", features = ["otlp", "logging"] }      # also sends the spans to a collector
```

The decisions are in [ADR 0099](../adr/0099-tracing.md) and, for the export, [ADR 0100](../adr/0100-otlp-export.md), and every public item has an example in the [API reference](../API.md#417-oxbloom-observability). The metrics of the same crate are in [Metrics](30-metrics.md#metrics).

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

`TraceContext::new_root()` starts a trace for work that has no request, such as a scheduled task. `child()` makes the context of a new span below another one, `parse_traceparent(&str)` parses a header value, and `traceparent()` writes a context as a version `00` header value. The `sampled` flag is carried to the next hop, and with the OTLP export it decides whether a span is exported. A request that is not sampled still gets ids in the logs, and there is no sampling decision in Oxbloom.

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

## Exporting spans (OTLP)

With the cargo feature `otlp`, Oxbloom sends the server span `http.request` of every sampled request to an OpenTelemetry collector as OTLP/HTTP with JSON. The export is Oxbloom's own and small: it uses the shared `dyn HttpClient` bean, so no OpenTelemetry crate, `prost` or `tonic` comes into the build. It is off by default and never slows down or fails a request.

```toml
# Cargo.toml
oxbloom-boot = { version = "0.1", features = ["otlp", "logging"] }   # `otlp` turns on `tracing` and `http-client`
```

```toml
[management.tracing.otlp]
enabled  = true
endpoint = "https://collector.example.test:4318"

[management.tracing.otlp.headers]
authorization = "Bearer change-me"
```

The feature `otlp` of `oxbloom-observability` is `http-client`, `serde_json` and `http` (both are already dependencies of `oxbloom-http-client`) and the `sync` and `time` features of `tokio`. The feature `otlp` of `oxbloom-boot` is `tracing`, `http-client` and `oxbloom-observability/otlp`. A build without the feature is unchanged, and any `management.tracing.otlp` section in such a build, also one with `enabled = false`, fails the start with a `ConfigError::Invalid` on `management.tracing.otlp` that names the feature. A build with the feature and no `[management.tracing.otlp]` section exports nothing and reads one more key: `application.name`, for the default `service-name`, is read whenever `otlp` is compiled in, so a value that is not a string fails `TracingSettings::from_config`.

### Keys

| Key | Default | Meaning |
|---|---|---|
| `management.tracing.otlp.enabled` | `false` | Registers the exporter, its service and the filter sink. The bean condition compares the text with `true`. |
| `management.tracing.otlp.endpoint` | none | The base URL of the collector, required when `enabled` is `true`. An absolute `http` or `https` URL with a host, without user information, query or fragment, and not already ending in `/v1/traces`. Trailing `/` are trimmed and `/v1/traces` is added. It is checked also when `enabled` is `false`. |
| `management.tracing.otlp.headers` | none | A table of at most 16 header names to string values, for example a token. A name is at most 64 bytes, an HTTP token, unique ignoring case, and none of `content-type`, `content-length`, `host`, `transfer-encoding`, `connection`, `te`, `upgrade` and `traceparent`. A value is at most 1024 bytes of visible ASCII, spaces and tabs, without leading or trailing whitespace; an empty value is accepted. Names are stored in lowercase. The values are secrets. |
| `management.tracing.otlp.timeout` | `10s` | The limit of one export attempt and of the flush at the stop, from `1ms` to `60s`. |
| `management.tracing.otlp.batch-size` | `512`, or `max-queue-size` when that is smaller | Spans that make the worker send at once, from 1 to 4096 and at most `max-queue-size`. An explicit value above `max-queue-size` is an error. |
| `management.tracing.otlp.max-queue-size` | `2048` | Finished spans that wait for export, from 1 to 16384. Further spans are dropped. |
| `management.tracing.otlp.flush-interval` | `5s` | The longest a span waits for its batch to fill, from `100ms` to `60s`. |
| `management.tracing.otlp.service-name` | `application.name`, or `oxbloom` | The `service.name` of the spans, 1 to 128 bytes. The default is `application.name` cut at 128 bytes, and `oxbloom` when that is not set or empty. |

`max-queue-size = 100` alone is valid: the default `batch-size` is then 100. Types, unknown keys and limits are checked also when `enabled` is `false`. Every error is a `ConfigError::Invalid` that names the key and never shows a value. A problem with the headers that Oxbloom's settings find names `management.tracing.otlp.headers` and never a header name, because a mistyped table could put a credential in the name position. The config layer has its own error for two header names that differ only in case, and that error can name the duplicate key path. The keys are listed by `OtlpSettings::PROPERTIES` and, with the feature `otlp`, by `TracingAutoConfiguration::properties()`.

### Setting a token from the environment

A token belongs in the environment, not in a file in the repository. The keys work like TOML keys and stay redacted in every output. The default prefix of the environment variables is `APP` (the builder's `env_prefix` changes it), `__` separates the segments of a key, and a single `_` stays inside a name:

```sh
APP_MANAGEMENT__TRACING__OTLP__ENABLED=true
APP_MANAGEMENT__TRACING__OTLP__ENDPOINT=https://collector.example.test:4318
APP_MANAGEMENT__TRACING__OTLP__HEADERS__AUTHORIZATION="Bearer change-me"
```

Because a single `_` stays in the name, `APP_MANAGEMENT__TRACING__OTLP__HEADERS__X_API_KEY` gives the header `x_api_key`, not `x-api-key`. A variable with the wrong prefix or with single underscores between the segments is ignored without an error, and the export then stays off.

### What is exported

One body is one resource (the attribute `service.name`), one scope (`oxbloom-observability` with the crate version) and the spans of a batch, written with `serde_json` from typed structs, so every text is escaped. A span has:

| Field | Value |
|---|---|
| `traceId`, `spanId`, `parentSpanId` | The ids of the request span as lowercase hex. The parent id is there only when a valid incoming `traceparent` was continued. |
| `traceState` | The validated `tracestate` of the caller, only when the context has one. With `trust-incoming = false` there is none. |
| `name`, `kind` | `http.request`, 2 (server). |
| `startTimeUnixNano`, `endTimeUnixNano` | Decimal strings. The start is the wall clock when the filter was entered; the end is the start plus the monotonic elapsed time, and is never before the start. A clock before the epoch gives 0 and a larger value saturates at `u64::MAX`. |
| `http.request.method` | One of the nine standard methods, or `_OTHER`. |
| `http.route` | The pattern of the matched route, cut at 128 bytes at a character boundary. Left out when no route matched. |
| `http.response.status_code` | The status as an `intValue`. Left out for a dropped request. |
| `oxbloom.dropped` | `true`, only for a request whose future was dropped before it got an answer. Such a span has no status code. |
| `status` | `{"code":2}` (error) for a status from 500 to 599, left out otherwise. |

The raw path, the query string, header values and request text of a client are never exported. A request with `traceparent` flags that do not mark it as sampled is not exported.

### Delivery

The filter hands the span to the exporter with one non-blocking `try_send` into a queue of `max-queue-size` spans. Nothing on the request path logs, locks or waits for the exporter. A worker sends a batch when `batch-size` spans are waiting or `flush-interval` has passed since the first span of the batch; one export is in flight at a time.

| Answer | What happens |
|---|---|
| 2xx | Success. |
| 429, 5xx, a timeout, a network error | Retried: at most 3 attempts in total, with waits of 1 s and then 2 s. After the last one the batch is dropped. |
| 3xx, any other 4xx (a 413 for a batch that is too large included), any other client error | The batch is dropped without a retry. |

Each attempt runs in its own task under `timeout`, so a hanging or panicking client cannot stop the worker; a panic counts the batch as failed. The retry of `http.client.retry` never applies to the export, because it retries only idempotent methods and the export is a `POST`; the exporter's own attempts are the only retries.

### Dropped spans

Every dropped span is counted in the counter `oxbloom.tracing.spans.dropped` of the `MeterRegistry` bean (feature `metrics`), with the tag `reason`:

| `reason` | Meaning |
|---|---|
| `queue_full` | The queue held `max-queue-size` spans, so the new one was dropped. |
| `export_failed` | The batch was dropped after a failed attempt, a refused answer or a panic, or the worker was gone before a stop. The counter adds the spans of the batch. |
| `shutdown` | The span was unsent at the stop deadline, or was finished after the queue closed. |

The three counters are created, at 0, when the exporter is built. If the registry refuses the second or the third, the first stays registered at 0 and the exporter runs without counting, after one warning. Without a registry nothing is counted. The warning covers the `queue_full` drops and the `export_failed` drops that the worker makes (a failed or refused batch, a panic); an `export_failed` span that `finish` meets after the worker is gone, and every `shutdown` drop, are only counted and never logged.

A warning at the level `warn` and the target `oxbloom::trace::otlp` names the cause (`status 503`, the text of the client error, `queue full` or `panic`) and the number of spans dropped since the last warning. It is written from the worker, at most once per 60 seconds, and never holds the endpoint, a header or a span. When the endpoint is plain `http` to a host other than `localhost` or a loopback address, `start` logs one warning at the same target that names `management.tracing.otlp.endpoint`, because the spans and the header values then cross the network unencrypted.

### Start and stop

With the feature `otlp` and `enabled = true`, `TracingAutoConfiguration` registers the `OtlpExporter` bean (over the `dyn HttpClient` bean, and with the feature `metrics` over the `MeterRegistry` bean), the `OtlpExporterService` as a `dyn Service` and the default `TracingFilter` with the exporter as its sink. It runs after `HttpClientAutoConfiguration` and `MetricsAutoConfiguration`. Without a `dyn HttpClient` bean, for example when `HttpClientAutoConfiguration` is excluded and the application registers none, the start fails with an error on `management.tracing.otlp.enabled`.

The service has phase 0: it starts the worker before the web server and stops after it, when no more requests finish. It keeps no run alive, so an application without a server ends after its runners, and the spans they finished are sent at the stop. Spans finished before the start wait in the queue.

At the stop the exporter closes the queue and sends what is left, one attempt per batch, within `timeout` from the start of the stop. An attempt in flight is awaited until that deadline; if it fails, its batch is counted `export_failed` and gets no further attempt. A batch that waits in a backoff gets one final attempt. Spans still unsent at the deadline are counted `shutdown`. Boot's `shutdown_timeout` (default 30 seconds) is shared with the stop of the web server and the other services. If it ends first, the flush stops there, silently, and the rest of the spans is lost.

### Part of tracing, and your own beans

- **OTLP is a part of tracing.** With `management.tracing.enabled = false`, or any value other than `true`, the group registers neither the filter nor the exporter, and all `management.tracing.otlp` settings are ignored silently: they are not read and not checked, and a section without the feature `otlp` raises no error either.
- **Your own `TracingFilter` bean** replaces the filter of boot and gets no sink. The exporter and its service are still built and started, and then idle. Give the exporter to your filter yourself:

```rust
use std::sync::Arc;
use oxbloom_observability::{OtlpExporter, TracingFilter};

fn filter(exporter: Arc<OtlpExporter>) -> TracingFilter {
    TracingFilter::new().with_sink(exporter)
}
```

- **Your own `SpanSink`** can be given to `TracingFilter::with_sink` instead. `finish` runs on the request path and must never block or panic.
- **Redirects.** A redirect to another origin that the client follows keeps custom headers, so the token would go to a host you did not configure. The `ReqwestClient` follows no redirect by default, and then a 3xx answer is dropped and counted `export_failed`. Boot refuses to start with the export enabled while `http.client.follow-redirects` is above 0; the error names both keys. An application that registers its own `dyn HttpClient` bean is responsible for its redirect policy, and the check cannot see it.
- **Your own `dyn HttpClient` bean** is used as it is. If it wraps `TracePropagation`, the export call still carries no `traceparent`, also when `finish` runs inside a request. If it retries, its attempts multiply with the exporter's, and the timeout of each attempt keeps its bound. If it has an interceptor that adds credentials, such as an `Authorization` header for your own APIs, that header goes to the collector on every export.

### Memory

The queue holds at most `max-queue-size` spans, each of about 1 KiB at most: the ids, a `tracestate` of at most 512 bytes and a route of at most 128 bytes. While a batch is collected and sent, the exporter also holds that batch and its encoded body and the copy of the body that the attempt owns. The real bound is about `max-queue-size + batch-size` spans, and at most 2 × `max-queue-size` of them (`batch-size` is at most `max-queue-size`), plus two encoded batches in flight. With the defaults that is about 2560 spans and two bodies of at most 512 spans.

## Security

- Only validated ids are logged. A header that fails validation is dropped, so a client cannot put control characters, line feeds, quotes or long text into a log line, a span field or an error answer through `traceparent` or `tracestate`. The tests send such values, including a 10 KB value, invalid UTF-8 and duplicates, and check that neither the log output nor the response contains them.
- Memory and time are bounded: a value is read to at most 512 bytes, at most two values of each header are looked at, and validation does not allocate (a kept `tracestate` is copied once).
- The `tracestate` is never logged and never in a `Debug` output.
- No header is echoed: not in a normal answer and not in an error answer.
- With `trust-incoming = false` the headers are ignored. With `enabled = false` no filter is registered and a request is not changed.
- Nothing is sent anywhere unless you turn the export on. The ids are in your own logs and in the headers of the calls you make through the interceptor; with `management.tracing.otlp.enabled = true` the spans also go to the collector you name.
- No credential reaches a log line, an error, a `Debug` output or a metric: not a header value, user information of the endpoint, a query, and not the endpoint itself. The endpoint is refused when it holds user information, a query or a fragment, and header errors name the table and never a name or value. The tests send hostile paths, queries, headers and methods and check that none of them reaches the exported body.

## Not implemented

- Spans for application code, handlers, database calls and tasks, and the client spans of `TracePropagation`: only the server span `http.request` is exported. OTLP metrics and logs, Protobuf, gRPC and the `opentelemetry` crates (`tracing` stays the only facade).
- An own sampler or a sampling probability: the `sampled` flag is respected.
- A persistent queue, compression, `Retry-After` and the parsing of `partialSuccess` in the answer.
- More resource attributes (`telemetry.sdk.*`, `service.version`, `deployment.environment`), span links and events, a counter of exported spans, span names of the form `{method} {route}`, and a dedicated exporter client with its own `http.client`-like keys.
- A sampling decision. The `sampled` flag is carried, and the export respects it, but Oxbloom never decides it.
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
- **The export is best effort.** A full queue, three failed attempts, a stop that is too slow and a dying process lose spans. They are counted when a registry bean exists, and never queued without a bound.
- **The exporter adds no copy of the route to an answered request:** the `String` that the filter read from the route slot for the span is moved to the exporter. A request whose future is dropped reads the route from the slot once more, which is one clone. A sampled request with a sink also clones its `TraceContext`, which shares the `tracestate`.
- **A 2xx answer above `max-body-bytes` of the client** is `HttpClientError::TooLarge` and counts `export_failed` without a retry. It is rare, because a collector answers with a small body.
- **A large batch may exceed the body limit of a collector.** A full batch of 4096 spans can be refused with a 413; the batch is then dropped once and not retried. Lower `batch-size` for such a collector.
- **An application's own `TracingFilter` bean gets no sink,** and an exporter that boot built for it is idle.
- **The flush at the stop can end early.** Boot's shared `shutdown_timeout` can end it before `timeout`, silently.
- **Client spans are not exported.** `TracePropagation` sends a child `client_span_id` downstream, but only the server span is exported, so the exported server span of the next service has a `parentSpanId` that no exported span carries. A backend shows a missing parent between the services; the trace id still groups the spans.
- **The endpoint is never logged by Oxbloom's own events.** If you turn on the debug targets of `reqwest` or `hyper`, those libraries can log the host and port of the collector.
