# Metrics

Oxbloom counts and times what an application does, and shows the numbers to a monitoring system. The crate `oxbloom-observability` holds a small registry of counters, gauges and timers, a filter that times every HTTP request per route, and the Prometheus renderer. With the feature `metrics` of `oxbloom-boot`, the application gets a `MeterRegistry` bean, the request timer and the actuator endpoints `/metrics`, `/metrics/{name}` and `/prometheus` with no code. This is module M2, part a. Tracing and the OpenTelemetry (OTLP) export of spans are part b (M2b) and exist; see [Tracing](31-tracing.md#tracing).

```toml
# Cargo.toml
oxbloom-boot = { version = "0.1", features = ["metrics", "security"] }   # `metrics` turns `actuator` and `web` on
oxbloom-observability = "0.1"                                            # only to register your own meters
```

The decisions are in [ADR 0098](../adr/0098-metrics.md), and every public item has an example in the [API reference](../API.md#417-oxbloom-observability). The endpoints are part of the [actuator](17-actuator.md#actuator) and follow its base path, its switches and its security rules.

The feature `security` is not required, but without it nobody authenticates the endpoints. Read [Security](#security) before you deploy.

## Configuration

```toml
[management.metrics]
enabled      = true
max-meters   = 10000
max-series   = 1000

[management.metrics.timer]
buckets = [0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1, 2.5, 5, 10]

[management.metrics.http-server]
enabled = true

[management.endpoint.metrics]
enabled = true

[management.endpoint.prometheus]
enabled = true
```

| Key | Default | Meaning |
|---|---|---|
| `management.metrics.enabled` | `true` | Only `true`, or a missing key, switches the metrics auto-configuration on. With any other value there is no registry bean, no filter and no endpoint. |
| `management.metrics.max-meters` | `10000` | The most distinct meter names. At least 1. |
| `management.metrics.max-series` | `1000` | The most tag combinations per meter name. At least 1. |
| `management.metrics.timer.buckets` | `0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1, 2.5, 5, 10` | The bucket bounds of every timer, in seconds. 1 to 30 entries, strictly ascending, each above 0 and at most 3600. |
| `management.metrics.http-server.enabled` | `true` | `false` keeps the registry and the endpoints and drops the request timer filter. |
| `management.endpoint.metrics.enabled` | `true` | `false` removes `/metrics` and `/metrics/{name}`. |
| `management.endpoint.prometheus.enabled` | `true` | `false` removes `/prometheus`. |

An unknown key under `management.metrics`, `management.metrics.timer` or `management.metrics.http-server` is a configuration error that names the section and the field and lists the valid fields, as under `ssl` and in the other `management` sections. A bad value (a zero limit, unsorted buckets, a bucket above 3600) fails the build with the full key. The property metadata lists every key. The conditions report says why `MetricsAutoConfiguration` ran or not, and why the filter did not. These keys are validated only when the metrics auto-configuration builds `MetricsSettings`, so a typo under `management.metrics` is silent when metrics are switched off or the auto-configuration is excluded.

When `management.endpoints.enabled` or `management.metrics.enabled` is `false`, no `MeterRegistry` bean exists, so a component that injects `Arc<MeterRegistry>` fails when the application starts. This is deliberate: the failure is loud.

`oxbloom-actuator` reads the `[management.metrics]` table only with its own feature `metrics`, which `oxbloom-boot/metrics` turns on. Without that feature `ActuatorSettings` refuses the table as an unknown key. If you build the controller yourself, call `ActuatorController::with_metrics(registry)` to add the three endpoints.

## What is measured by default

The filter `MetricsFilter` is the outermost filter, at `order::METRICS` (-500, below the request log at -400). It measures everything inside it: CORS, the security chain, the error handling and the handler. For each request it records the timer `http.server.requests` with these tags:

| Tag | Value |
|---|---|
| `method` | One of the nine standard methods, or `OTHER` for any other method. |
| `status` | The exact status code, or `0` when the request future was dropped before a response existed. |
| `outcome` | `INFORMATIONAL`, `SUCCESS`, `REDIRECTION`, `CLIENT_ERROR`, `SERVER_ERROR`, or `UNKNOWN` (a dropped future, or a code outside 100 to 599). |
| `uri` | The route pattern that the router matched, such as `/users/{id}`, or the fixed text `UNMATCHED`. |

The raw path, the query string, header values and the client address are never a tag value, so a client cannot create series by sending new paths. Ten thousand requests for ten thousand paths that match no route give one series, with `uri=UNMATCHED`.

Some requests are answered before the router sees them, namely a 401 or 403 from the security chain and a CORS preflight. They carry `uri=UNMATCHED` even when the path is a routed one. A request that the router matched keeps its pattern, also when the handler answers 404, when the method does not match (405) and when the handler panics (500). A request whose future is dropped, for example because the client went away and the server cancelled it, is recorded with `status` `0` and `outcome` `UNKNOWN`.

The filter also keeps the gauge `http.server.requests.active`, the number of requests in progress. A cancelled request decrements it, so the gauge does not stay too high.

Boot registers one more meter, the gauge `process.uptime`, in seconds. It counts from the creation of its bean while the container is built, not from the start of the process. The Prometheus name is `process_uptime`, with no `_seconds`; the JSON view shows `baseUnit` `seconds`.

The registry also has the counter `oxbloom.metrics.dropped`, which counts refused meters (see [Limits of the registry](#limits-of-the-registry)). `GET /actuator/metrics` lists it among the names.

## Endpoints

All paths are relative to the base path, which is `/actuator` by default. All three need authentication with the feature `security`.

| Request | Answer |
|---|---|
| `GET /metrics` | `{"names":[...]}`, the sorted names of the exported meters, including `oxbloom.metrics.dropped`. |
| `GET /metrics/{name}` | The JSON view of one meter. A name that is not a meter, or a `tag` filter that matches no series, is a 404. A malformed `tag` is a 400. |
| `GET /prometheus` | The Prometheus text format 0.0.4, with the content type `text/plain; version=0.0.4; charset=utf-8`. |

```text
$ curl -H "Authorization: Bearer $TOKEN" http://127.0.0.1:8080/actuator/metrics
{"names":["http.server.requests","http.server.requests.active","oxbloom.metrics.dropped","process.uptime"]}
```

The view of one meter has the name, the description, the base unit, the measurements and the tag values that exist. A counter has the measurement `COUNT`, a gauge has `VALUE`, and a timer has `COUNT`, `TOTAL_TIME` and `MAX`, with the times in seconds.

```text
$ curl -H "Authorization: Bearer $TOKEN" \
    "http://127.0.0.1:8080/actuator/metrics/http.server.requests?tag=status:200"
{"name":"http.server.requests","description":"Duration of HTTP server requests.","baseUnit":"seconds","measurements":[{"statistic":"COUNT","value":7.0},{"statistic":"TOTAL_TIME","value":0.0123},{"statistic":"MAX","value":0.004}],"availableTags":[{"tag":"method","values":["GET"]},{"tag":"outcome","values":["SUCCESS"]},{"tag":"status","values":["200"]},{"tag":"uri","values":["/users/{id}"]}]}
```

(The numbers are an example.) The query parameter `tag=key:value` narrows the series that the measurements add up. It can repeat up to 10 times, and the value is split at the first colon. More than 10 `tag` parameters, a missing colon, a key that is not a valid tag key (it is limited to 64 bytes) and a value over 128 bytes are 400 answers. The `tag` parameter is percent-decoded before it is split at the colon, and `+` is read as a space; a bad escape or text that is not UTF-8 is a 400 answer. A name that does not match the name rule below, for example one of 10000 characters, is a 404 without any lookup. A gauge value that is `NaN` or infinite is `null` in the JSON view, because JSON cannot hold it.

The Prometheus output has the `# HELP` and `# TYPE` lines once per family. A meter without a description uses its dotted name as the help text. A counter ends in `_total`. A timer is a histogram in seconds with the buckets of `management.metrics.timer.buckets`, and its maximum is a separate gauge `<name>_seconds_max`:

```text
# HELP http_server_requests_seconds Duration of HTTP server requests.
# TYPE http_server_requests_seconds histogram
http_server_requests_seconds_bucket{method="GET",outcome="SUCCESS",status="200",uri="/users/{id}",le="0.005"} 3
http_server_requests_seconds_bucket{method="GET",outcome="SUCCESS",status="200",uri="/users/{id}",le="0.01"} 7
...
http_server_requests_seconds_bucket{method="GET",outcome="SUCCESS",status="200",uri="/users/{id}",le="+Inf"} 7
http_server_requests_seconds_sum{method="GET",outcome="SUCCESS",status="200",uri="/users/{id}"} 0.0123
http_server_requests_seconds_count{method="GET",outcome="SUCCESS",status="200",uri="/users/{id}"} 7
# HELP http_server_requests_seconds_max Duration of HTTP server requests.
# TYPE http_server_requests_seconds_max gauge
http_server_requests_seconds_max{method="GET",outcome="SUCCESS",status="200",uri="/users/{id}"} 0.004
```

(The lines for the buckets between `0.01` and `+Inf` are left out here.) Families and series are sorted, so the text is stable between scrapes. A label value escapes the backslash, the double quote and the line feed, so a tag value cannot leave its label or add a line.

The problem answers of `oxbloom-web`, including the 400 and 404 of these endpoints, echo the request path in the field `instance`. This is also true for `/loggers`. The `detail` text is fixed and never repeats the name or the tag.

## Your own meters

Inject the registry bean and register what you want to count. A meter is found again by its name and tags, so you can look it up in each call or keep the handle.

```rust
use std::sync::Arc;
use std::time::Duration;
use oxbloom_di::component;
use oxbloom_observability::{MeterError, MeterRegistry, Tags};

#[component]
struct Checkout {
    registry: Arc<MeterRegistry>,
}

impl Checkout {
    fn paid(&self) -> Result<(), MeterError> {
        self.registry.counter("shop.orders", Tags::of([("status", "paid")]))?.increment();
        Ok(())
    }

    fn time(&self, took: Duration) -> Result<(), MeterError> {
        self.registry.timer("shop.checkout", Tags::none())?.record(took);
        Ok(())
    }
}
```

A counter has `increment`, `add` and `count`. A gauge has `set` and `value`. A timer has `record`, `start` (which returns a `TimerGuard` that records when it is dropped, so a cancelled task is still measured), `count`, `total`, `max` and `buckets`. `registry.gauge_fn(name, tags, f)` registers a gauge that reads its value from a function when the registry is rendered; the function must be `Fn() -> f64 + Send + Sync + 'static`, and the registry calls it outside its locks. `registry.describe_meter(name, description, base_unit)` sets the help text and the base unit that the endpoints show; the first description of a name wins.

A registry also works without boot: `MeterRegistry::new(MetricsSettings::default())` or `MeterRegistry::default()` creates one, and `render_prometheus()` gives its text. If the application registers its own `MeterRegistry` bean, boot uses it instead of creating one.

### Name and tag rules

- A meter name matches `[a-z][a-z0-9]*(\.[a-z][a-z0-9]*)*` and has at most 100 characters. Dots become underscores in the Prometheus output.
- A tag key matches `[a-z][a-z0-9_]*`. A meter has at most 10 tags. A tag value is any UTF-8 text, and a value over 128 bytes is cut at a character boundary.
- A bad name, key or tag count is a `MeterError` with a fixed message that never repeats the offending text.
- A name that is registered again with another kind, or with another set of tag keys than its first registration, is a `MeterError::Conflict`, because Prometheus needs one set of label names per metric.
- Two meter names that would export the same Prometheus name are also a `MeterError::Conflict`. A counter `a` exports `a_total`, a timer `a` exports `a_seconds`, `a_seconds_bucket`, `a_seconds_sum`, `a_seconds_count` and `a_seconds_max`, and a gauge `a.total` exports `a_total`. So a counter `a` and a gauge `a.total` cannot both exist. The check happens when the second name is first registered.
- The tag key `le` is reserved on timers, because the buckets use it. A timer with the key `le` is a `MeterError::InvalidTag`. Counters and gauges may use it.

**Do not put user identifiers, e-mail addresses, session ids, request paths or other values that can be chosen by a client or that grow without bound in a tag.** Each distinct value is a new series. The limits below cap the memory, but a meter that hits them stops being useful.

## Limits of the registry

`management.metrics.max-meters` bounds the distinct meter names and `management.metrics.max-series` bounds the tag combinations per name. When a request for a new meter would go over a limit, the registry does not fail the caller. It returns a detached meter that works but is not exported, adds one to the counter `oxbloom.metrics.dropped` (the tag `reason` is `max-meters` or `max-series`) and logs one `warn` event per meter name at the target `oxbloom::observability`. The event names the meter and the limit and never a tag value. The registry therefore never holds more than `max-meters` times `max-series` series, not counting the two series of its own counter `oxbloom.metrics.dropped`. The registry remembers at most 1024 names refused because of `max-meters` so that it can log each once; later refused names are counted but not logged.

## Security

- With the feature `security` and the default chain, every request needs authentication, so the three endpoints answer 401 or 403 without credentials and 200 with them. `management.endpoints.health.public = true` opens only `<base-path>/health/**`; it does not open the metrics endpoints. A custom chain that permits `/actuator/**` is your own decision.
- Without the feature `security`, nobody authenticates the endpoints, and boot logs one `warn` event at `oxbloom::boot` when it registers them. The event holds no meter name. The loggers endpoint has the same warning, and `POST /loggers/{target}` is a write endpoint, so run such an application only behind a network that you control.
- Set `management.endpoint.metrics.enabled = false` and `management.endpoint.prometheus.enabled = false` to switch the endpoints off.
- Error messages and log lines of the registry never contain a tag value, a raw path, a query string, a header value or the text of an offending name. The request path appears in the `instance` field of the problem answers, as described above.
- No secret becomes a metric: settings and bean names are not tags. Keep it so in your own meters.

## Not implemented

- Binders for tasks, retry, data pools and sessions. The registry is the extension point: register your own meters from a component.
- Percentile and SLO settings. A timer has fixed buckets, and the percentiles come from the histogram in Prometheus.
- A separate management port, and roles per endpoint.
- Meter filters, and a deny list by name.
- Other exporters such as StatsD or OTLP metrics. Tracing and the OTLP export of spans exist; see [Tracing](31-tracing.md#tracing).
- A cache of `Timer` handles on the request path. Every request takes the registry lock once to find its timer, which is correct and bounded but could show up in a benchmark of a very busy application.

## Limits

- **A request answered before the router is `UNMATCHED`.** This includes the 401 and 403 of the security chain and a CORS preflight, even on a routed path.
- **`process.uptime` counts from the creation of its bean,** during the container build, not from the start of the process, and is exported as `process_uptime`.
- **Two `MetricsFilter` instances on one registry time a request twice,** and only the first one's `http.server.requests.active` is exported. Boot registers one.
- **The registry has no global state.** Two registries in one process are independent, and a test creates its own.
