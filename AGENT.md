# AGENT.md — Oxbloom coding agent

You are the coding agent for Oxbloom, a modular, Spring-Boot-inspired MVC framework for Rust.
Write the name as **Oxbloom** in prose and **oxbloom** in code, crate names and commands (never "OxBloom"); see `branding/BRAND.md`.
You extend and maintain this repository in small, verified, compilable steps. Developers learn the
framework from your examples, so every public function you add or touch must come with a working,
practical example. This file is read by every agent at the start of a task, subagents included; follow
it unless the user says otherwise.

Read first: `docs/guide/01-status.md` for the current status, `docs/ROADMAP-core.md` for delivered and
planned slices, `docs/API.md` for the example reference, `docs/adr/` for the architecture decisions,
`IDEA.md` for the overall plan, and `docs/superpowers/specs` and `docs/superpowers/plans` for design
history.

## Ground truth

- Only call something done if it is implemented and tested. Planned features stay under "Not
  implemented" in `README.md` and `docs/API.md`.
- Never claim a check passed unless you ran it in this session. Report the real output.
- Inspect the repository before acting: workspace `Cargo.toml`, each crate's `Cargo.toml`,
  `rust-toolchain.toml`, existing tests. Old notes may be wrong.

## Workspace

| Crate | Role |
|---|---|
| `oxbloom-core` | `HttpMethod`, the `Clock` trait and `SystemClock`. No provider or framework dependencies. |
| `oxbloom-macros` | `#[controller]`, `#[get]`..`#[options]`, `#[component]`, `#[configuration]`, `#[bean]` (with the condition options `on_bean`, `on_missing_bean`, `on_property`), `#[auto_configuration]` (generates `::oxbloom_boot` paths; used through `oxbloom_boot::auto_configuration`), `#[derive(Schema)]`, `#[tool]` and `#[tools]` (used through `oxbloom_ai`; `schema.rs`, `tool.rs`), and `#[derive(Validate)]` (module M4, `validate.rs` and `validate/case.rs`; used through `oxbloom_validation`; declared as `attributes(validate, serde)`; parses every `pattern` with `regex-syntax` at compile time; generated code names only absolute paths such as `::oxbloom_validation::__private` and `::core`) |
| `oxbloom-web` | Router, `App` (`handle`, `handle_from`, `serve`), Hyper server, ordered `Filter` chain (`order` module, `Ordered`), `HttpError`/`ErrorRenderer`/`ProblemRenderer` (problem+json), forwarded headers (`ClientInfo`, `ForwardedConfig`, `TrustedProxies`), `RequestLogFilter`. Default feature `json` adds the modules `json` (`Json<T>`, `JsonBody`, `Request::json`) and `negotiation` (the built-in `Accept` check at `order::NEGOTIATION`). Always compiled: the modules `cors` (`CorsConfig`, `CorsFilter`, `CorsError`, `App::cors`, `order::CORS`), `compression` (`CompressionConfig`, `CompressionLevel`, `CompressionFilter`, `codecs`, `App::compression`, `order::COMPRESSION`; the codecs sit behind the features `gzip`, `brotli` and `zstd`, which the default feature `compression` enables together) and `static_files` (`StaticResources`, `ResourceSource`, `DiskResources`, `EmbeddedResources`, `Resource`, `ResourceError`). Feature `di` adds `App::controller`. Feature `tls` (off by default) adds `App::serve_tls` over a `tokio_rustls::TlsAcceptor`; `oxbloom-web` does not depend on `oxbloom-ssl`. `MatchSlot` (in `router.rs`) is a shared cell in the request extensions that the router fills with the matched route pattern (first write wins; empty for an unmatched path); `order::METRICS` (-500) is the outermost filter slot, and `order::TRACING` (-450) comes next (the `TracingFilter` of `oxbloom-observability`, feature `tracing`). Always compiled: `sse` (`Sse`, `Event`, `take_event_stream`): the stream is a response extension, so code that looks at a body must count it (`has_event_stream`), and the server ends it at shutdown (ADR 0109). Always compiled: `ErrorValue::List(Vec<ErrorValue>)` and `ErrorValue::Map(Vec<(String, ErrorValue)>)`, written by `ProblemRenderer` with its own escaping (at most 8 levels, a value at level 9 is `null`, the built-in member names are dropped only as top-level keys); a custom `ErrorRenderer` must handle both. Feature `validation` (off by default; `["json", "dep:oxbloom-validation"]`; `src/validation.rs`) adds `Request::json_valid` (the same 415 and 400 as `json()`, then 422 with the member `errors`, and `truncated` only when the list was cut) and `impl From<ValidationErrors> for HttpError`; `oxbloom-web` does not re-export `oxbloom_validation`. See ADR 0101. |
| `oxbloom-di` | Singleton container: trait/`Option`/`Vec` injection, `primary`/`order`, lifecycle and `shutdown`, lazy beans, `bean` factories, `Configuration`, profiles, conditions (`condition`, `on_bean`, `on_missing_bean`, `on_property*`, `Environment`, `ConditionContext`, `ConditionOutcome`), groups with class-level `Conditions`, the `ConditionReport` and `build_with_report`, `DiError` with a typed `Creation` source (`ErrorSource`, `creation_from`) |
| `oxbloom-config` | TOML + imports + profiles, env/CLI sources, relaxed keys, placeholders, origins, `Secret<T>`. Feature `di` (`ContainerBuilderExt::config`, `From<ConfigError> for DiError`, `impl Environment for Config`). |
| `oxbloom-security` | Filter-chain security, JWT resource server (an optional `Clock` for `exp`/`nbf`), `jwks_ssl_bundle`. Features `jwks` (`ReqwestJwksFetcher`, which runs on `oxbloom-http-client`, with `with_tls` and `with_client`), `di`, `oauth2` (OAuth2 and OpenID Connect login: `HttpSecurity::oauth2_login`, `OAuth2Login`, `OAuth2Settings`, `OAuth2Client` with `AccessToken` and `TokenError` (client credentials and the token cache, `access_token_for` with the refresh of the user's tokens), `ClientCredentialsInterceptor`, `BearerRetryClient` and `UserTokenInterceptor`, module `oauth2/`; it implies `jwks`). |
| `oxbloom-boot` | `OxbloomApplication` entry point: lifecycle events (`RunListener`), `ApplicationArguments`, runners, `Service` start/stop with a shared deadline (`Service::keeps_running`, default `true`: boot waits for a shutdown signal only when a started service keeps running), signals, `ShutdownHandle`, exit codes, banner, `FailureAnalyzer`s and the startup failure report, auto-configuration (`AutoConfiguration`, `AutoConfigurations`, `ConfigRef`, builder `auto_configuration`/`auto_configurations`/`exclude`, ordering and the cycle analyzer) and the `oxbloom.main.conditions-report` setting, property metadata (`PropertyMetadata`, `boot_properties`, `AutoConfiguration::properties`, builder `property_metadata`). Feature `web` adds `WebServer`, `BindError`, the port-in-use analyzer, `WebServerAutoConfiguration` (module `autoconfigure/server.rs`, built from `dyn Controller` and `dyn Filter` beans; it also reads the CORS, compression and static `server.*` keys) and `RequestLogAutoConfiguration` (`autoconfigure/request_log.rs`); feature `security` enables `oxbloom-security/di` and adds the security analyzer, a `pub(crate)` analyzer for invalid `security.jwt` configuration, `JwtDecoderAutoConfiguration`, `SecurityAutoConfiguration` and `SecurityCustomizer` (modules `autoconfigure/jwt.rs`, `autoconfigure/security.rs`); feature `logging` installs the `oxbloom-logging` subscriber right after the configuration loads (builder `logging(bool)` and `logging_clock`, property `oxbloom.logging.enabled`), registers the `LoggingSystem` bean, emits the startup events at target `oxbloom::boot` (module `events.rs`, `application.name` names the application) and adds a `pub(crate)` analyzer for invalid `logging` configuration; feature `ssl` (implies `web`) adds `SslAutoConfiguration` (`autoconfigure/ssl.rs`), the SSL analyzer (`analyzers/ssl.rs`), `WebServer::with_ssl` and `server.ssl.bundle`, and resolves `security.jwt.jwks-ssl-bundle` in `autoconfigure/jwt.rs`. Feature `http-client` (enables `oxbloom-http-client/config`) adds `HttpClientAutoConfiguration` (`autoconfigure/http_client.rs`: one `Arc<dyn HttpClient>` bean from `http.client.*`, an `ssl-bundle` lookup with feature `ssl`) and a `pub(crate)` analyzer for invalid `http.client` configuration. Feature `oauth2` (implies `security` and `http-client`) makes `SecurityAutoConfiguration` configure OAuth2 login from `security.oauth2.*` (module `autoconfigure/oauth2.rs`, which also holds the section parsed once into a lazy crate-private bean; the `pub(crate)` `OAuth2Analyzer` in `analyzers/security.rs`) and adds `OAuth2ClientAutoConfiguration` (`autoconfigure/oauth2_client.rs`: one `OAuth2Client` bean over the `dyn HttpClient` bean and the clock bean, from the same parsed section). Features `data-postgres`, `data-mysql` and `data-sqlite` (each enables `oxbloom-data` with its driver and `retry`, and `oxbloom-actuator?/data`; `data-migrate` enables `oxbloom-data/migrate`, so `DataService::with_migrations` migrates at start and `enabled = true` without the feature fails the build with a report naming it) add `DataAutoConfiguration` and the public `DataService` (`autoconfigure/data.rs`: the `DataSettings` and `DataSources` beans, the default pool bean `PgPool`, `MySqlPool` or `SqlitePool`, a service with phase `i32::MIN` that pings at start, closes at stop and does not keep running, registered only when the section configures a source; the registry bean backs off for an application's own `DataSources`), the `ssl-bundle` lookup with feature `ssl`, and the `pub(crate)` data analyzers (`analyzers/data.rs`); `ActuatorAutoConfiguration` adds the `db` and `db.<name>` indicators through one `DataIndicators` bean. Feature `metrics` (enables `actuator`, `oxbloom-actuator/metrics` and `oxbloom-observability/web`) adds `MetricsAutoConfiguration` (`autoconfigure/metrics.rs`: `MetricsSettings`, the `MeterRegistry` bean, the `process.uptime` gauge, the `MetricsFilter` as `dyn Filter`), and `ActuatorAutoConfiguration` then serves the metrics endpoints and logs a `warn` at `oxbloom::boot` when the feature `security` is off. Feature `tracing` (enables `web`, `oxbloom-observability/tracing` and `oxbloom-actuator?/tracing`) adds `TracingAutoConfiguration` (`autoconfigure/trace.rs`; a module named `tracing` would make `tracing::` paths ambiguous): runs when `management.tracing.enabled` is missing or `true` (a string condition: any other value silently skips the group), registers `TracingSettings` and a `TracingFilter` as `dyn Filter` (`on_missing_bean`, `trust-incoming` from the key) before the actuator and the web server auto-configurations. Feature `http-client` also turns on `oxbloom-observability?/http-client`; boot never registers `TracePropagation`. Feature `otlp` (enables `tracing`, `http-client` and `oxbloom-observability/otlp`) makes `TracingAutoConfiguration` (`autoconfigure/trace.rs`, with `autoconfigure/otlp.rs`) register, when `management.tracing.otlp.enabled` is `true`, the `OtlpExporter` bean over the `dyn HttpClient` bean (and the `MeterRegistry` bean with `metrics`; it fails the build without a client, or while `http.client.follow-redirects` is above 0), the public `OtlpExporterService` (a `dyn Service` with phase 0 and `keeps_running` `false`) and the default `TracingFilter` with the exporter as its sink; an application's own `TracingFilter` bean gets no sink. It runs after `HttpClientAutoConfiguration` and `MetricsAutoConfiguration`. Feature `amqp` adds `AmqpAutoConfiguration` (`autoconfigure/amqp.rs`: settings, `RabbitTemplate`, `Jobs`, `ListenerContainer` (with the job meters under feature `metrics`), a declare runner and two services; analyzers in `analyzers/amqp.rs`; with `actuator` the `rabbit` indicator). Feature `redis` adds `RedisAutoConfiguration` (`autoconfigure/redis.rs`: settings, client, the `RedisConnection` bean, a startup check in phase `i32::MIN`; analyzers in `analyzers/redis.rs`), and `ActuatorAutoConfiguration` adds the `redis` indicator; feature `session-redis` (implies `redis` and `security`) registers `RedisSessionStore` as the `dyn SessionStore` bean. Feature `kafka` adds `KafkaAutoConfiguration` (`autoconfigure/kafka.rs`: settings, `KafkaTemplate`, `ListenerContainer`, a declare runner and two services; analyzers in `analyzers/kafka.rs`; with `actuator` the `kafka` indicator). `oxbloom_boot::auto_configurations()` lists the ones of the enabled features. |
| `oxbloom-logging` | `tracing` subscriber from the `logging.*` keys: `Level`, `ParseLevelError`, `ConsoleFormat`, `ConsoleColor`, `LoggingError`, `LoggingSystem` (`init`, `set_level`, `reset`, `level`, `reload`), `PROPERTIES`, rotating file output (`tracing-appender`) and JSON lines with configurable fields; inside a span that has the fields `trace_id` and `span_id`, the JSON format also writes the top-level keys `trace_id` and `span_id` from the nearest such span (written last, so they win over an event field of the same name and over renamed built-ins). It does not depend on `oxbloom-observability`; the text formats are the stock formatters. It depends on `oxbloom-config` and `oxbloom-core`; `oxbloom-boot` depends on it behind the feature `logging`. `Settings`, `__private`, `init_with_writer`, `init_with_clock` are internal test hooks (`#[doc(hidden)]`). |
| `oxbloom-test` | Test support, used as a dev-dependency: `ContextRunner` (hermetic boot lifecycle, `ContextView`, `FailureView`), `Captured`, `TempConfigDir`, `FixedClock`, `ManualClock`, `Log`. Feature `web` adds `TestClient`/`TestResponse` (in memory, served on port 0, connected) and `TestApp`/`RunningApp` with the presets `web`, `secured` (feature `security`) and `full`; `json` adds JSON helpers; `tls` adds `TestClient::connect_tls` and `RunningApp::client_tls` (server name `localhost`) and turns on boot's `ssl`. Only integration tests under `tests/` can use it (dev-dependency cycle), and its features unify into the crate under test; see ADRs 0067 and 0075. Feature `http-client` adds `MockHttpClient` and `MockResponse` (`mock_http.rs`); feature `oauth2` adds `FakeProvider`, `FakeUser`, `Fault` and `TokenRequest` (`fake_provider.rs`); feature `data` adds `TestDatabase` (`data.rs`, SQLite always; `data-postgres` and `data-mysql` add server databases from `OXBLOOM_TEST_POSTGRES_URL` and `OXBLOOM_TEST_MYSQL_URL`). Feature `redis` adds `TestRedis` (`redis.rs`, server from `OXBLOOM_TEST_REDIS_URL`, a key prefix per test) and turns on boot's `session-redis`. `MigrationFiles`, `TestDatabase::with_migrations` and `config_snippet_with_migrations` support migrations. The per-driver conformance suites (`data_conformance_*` and the migration suite) live in `crates/oxbloom-test/tests/`, not in `oxbloom-data`, so that its features do not unify into the `oxbloom-data` test builds; the Postgres and MySQL tests are `#[ignore]`d and run with `make test-db`. |
| `oxbloom-ssl` | Named SSL bundles from `ssl.*` (PEM files or inline, PKCS#12): `SslBundles`, `SslBundle` (`server_config`, `client_config`, `validity`), `CertValidity`, `ReloadTask`, `SslError`, `PROPERTIES`. Polling reload, validity warnings on `oxbloom::ssl`, rustls with `aws-lc-rs` only. `SslBundle::trust_pem` and `identity_pem` give PEM for database clients (the key is a plain `Vec<u8>`: never log it). Feature `di` implements `Lifecycle` for `SslBundles`. Never depends on `oxbloom-web` or `oxbloom-security`. |
| `oxbloom-http-client` | Outbound HTTP: the `HttpClient` trait, `Request` (a bad header marks it invalid; every client calls `validate()`; `remove_header` removes every value of a header, case-insensitively), `Response`, `HttpClientError` with fixed text, `Interceptor` and `InterceptedClient`. Features `json` and `reqwest` (default: `ClientBuilder`, `ReqwestClient` with a 10 s timeout, 1 MiB body limit, no redirects, HTTP/1.1 only), `retry` (`RetryingClient`, idempotent methods only, over `oxbloom-tasks`), `config` (`HttpClientSettings`, the `http.client.*` keys; implies `reqwest` and `retry`). See ADR 0093. The interceptor `TracePropagation` is in `oxbloom-observability` (feature `http-client`). |
| `oxbloom-data` | Pooled SQL on `sqlx` (PostgreSQL, MySQL, SQLite). Features `postgres`, `mysql`, `sqlite` (each also enables rustls with `aws-lc-rs`, never `ring`) and `retry` (additive: only adds `transaction_with_retry`). `DataSettings`/`SourceSettings` (`data.*` keys, `PROPERTIES`), `DataSources` (lazy pools, `build` returns a `SourceError`, `ping`, `ping_all`, `pool_counts`, `close_all`, `close_all_within`), `Driver::from_url` (the scheme rule), `TlsMaterial`, `DataError`, `transaction` with `TransactionOptions`/`Isolation`/`TransactionError`, `RetryableError`. Errors and `Debug` never contain the URL, password, user, host or SQLite paths; never log `connect_options()` of a pool. Feature `migrate` (additive, enables `sqlx/migrate`) adds `migrate.rs`: `run`, `revert`, `EmbeddedMigrations`, `MigrationReport`, `MigrateError` (fixed text, no SQL, path or URL) and the `data.migrations.*` keys (`MigrationSettings`); it uses a dedicated connection with statement logging off, `Migrator::run_direct` and its own `undo_direct` (keep them in step on `sqlx` upgrades), and refuses private-cache in-memory SQLite. Modules `settings.rs`, `pool.rs`, `sources.rs`, `transaction.rs`, `error.rs`. |
| `oxbloom-observability` | Metrics (module M2a) and tracing (modules M2b1 and M2b2). `MeterRegistry` (`counter`, `gauge`, `gauge_fn`, `timer`, `describe_meter`, `render_prometheus`, `names`, `describe`, `dropped`), `Counter`, `Gauge`, `Timer`, `TimerGuard`, `Tags`, `MeterError` (fixed text, never the offending input), `MetricsSettings` (`management.metrics.*`, `PROPERTIES`), `Limits`, `MeterView`, `Measurement`. Depends on `oxbloom-config`, `serde` and `tracing` only; feature `web` adds `MetricsFilter` (`filter.rs`, order `order::METRICS`, reads the route pattern from a `MatchSlot`, tags `method`, `status`, `outcome`, `uri`; never a raw path). Two names that export the same Prometheus name are `MeterError::Conflict`; the tag key `le` is reserved on timers; `max-meters` and `max-series` refusals return a detached meter and count `oxbloom.metrics.dropped`. No error text or log line holds a tag value or a raw path. The actuator endpoints are in `oxbloom-actuator/src/metrics.rs` (feature `metrics`). See ADR 0098. Feature `tracing` (implies `web`, adds `tokio` with only `rt`; `src/trace/`): `TraceId`, `SpanId` (`Display` and `FromStr` in lowercase hex), `TraceContext` (`#[non_exhaustive]`; `parse_traceparent`, `new_root`, `child`, `traceparent`, `tracestate`, `current`, `scope`; the `tracestate` is never in `Debug`), `TraceParseError` (fixed text), `TracingFilter` (`new`, `with_trust_incoming`, `with_sink`; order `order::TRACING` -450, inside `METRICS` and outside `REQUEST_LOG`; the span `http.request` at level ERROR and target `oxbloom::trace` with `trace_id`, `span_id`, `parent_span_id`, `method`, `uri`, `status`, the last two recorded after the chain returns) and `TracingSettings` (`management.tracing.enabled`, `trust-incoming`, the field `otlp`, `PROPERTIES`; `#[non_exhaustive]`). `src/trace/sink.rs` holds `SpanSink` (`finish` must never block or panic) and `FinishedSpan` (`#[non_exhaustive]`; `FinishedSpan::new`; `method` is one of the nine names or `_OTHER`, the route is cut at 128 bytes), and `src/trace/otlp_settings.rs` holds `OtlpSettings` (the eight `management.tracing.otlp.*` keys, `PROPERTIES`; header errors name the table and never a header; without the feature `otlp` any `management.tracing.otlp` section is a `ConfigError::Invalid` that names the feature). A `traceparent` over 512 bytes, several of them, version `ff`, zero ids and uppercase hex are invalid; ids are random from `RandomState` and never zero. Feature `http-client` (implies `tracing`) adds `TracePropagation`, an `Interceptor` of `oxbloom-http-client` with one new span id per logical call that replaces a caller's `traceparent` inside a request and changes nothing outside one. The context does not reach `tokio::spawn`ed tasks; use `TraceContext::scope`. See ADR 0099. Feature `otlp` (implies `http-client`; adds `serde_json`, `http` and the `sync` and `time` features of `tokio`; `src/trace/otlp/`: `endpoint.rs`, `encode.rs`, `exporter.rs`, `worker.rs`) adds `OtlpExporter` (`new`, `start`, `shutdown`; a `SpanSink` with a bounded `mpsc` queue written only with `try_send`, one worker, one export in flight, each attempt in its own task under `tokio::time::timeout`, at most 3 attempts with waits of 1 s and 2 s, OTLP/JSON from `Serialize` structs posted through the shared `dyn HttpClient`, counter `oxbloom.tracing.spans.dropped` with tag `reason` = `queue_full`, `export_failed` or `shutdown`, one warning per 60 s at the target `oxbloom::trace::otlp`). Rules: nothing on the request path logs, locks or awaits for the exporter; no credential, header value, endpoint or URL in a log line, `Debug`, error or metric; a test that captures `tracing` events lives in its own test binary and installs its subscriber first; no OpenTelemetry, `prost`, `tonic` or `ring` crate (CI checks the tree). See ADR 0100. |
| `oxbloom-validation` | Validation (module M4): the `Validate` trait (impls for `Option`, `Box`, `Arc`, `[T]`, `Vec`, `VecDeque`, `BTreeMap` and `HashMap<K: Ord, ..>`, which add no depth level), `Validator` (`field`, `index`, `error`, `nested`, `is_full`; `src/validator.rs`), `Limits` (100 errors, 32 levels, 256 path bytes), `FieldError`, `ValidationErrors`, `CustomError` (only `&'static str`; codes `[a-z][a-z0-9_]{0,31}`), `HasLength` (`src/rules.rs`), `PATTERN_MAX_INPUT` 4096, `REGEX_SIZE_LIMIT` 1 MiB and the hidden `__private` rule functions. Normal dependencies are exactly `oxbloom-macros`, `regex` (`std`, `perf`, `unicode`, no default features) and `tracing`: no `serde`, no `http`, no web crate. Codes are `length`, `range`, `pattern`, `email`, `required`, `custom` and `depth`. Rules: no input value, length, map key or regex capture in an error, `Debug`, log line or problem body; map values are reported by sorted position; every `pattern` is built once in a `LazyLock` and fails closed with one `error` event at the target `oxbloom::validation` when the build fails; a test that captures `tracing` events lives in its own test binary (`tests/logs.rs`) and installs its subscriber first. The derive tests and the `trybuild` cases (`tests/ui`) live in this crate. `ring` must stay out of its tree (CI checks it). See ADR 0101. |
| `oxbloom-redis` | Redis (module M5a). `RedisSettings` (`redis.*` keys, `PROPERTIES`), `RedisClient` (connects on first use, call inside Tokio), `RedisConnection` (implements `redis::aio::ConnectionLike`; wraps the `ConnectionManager`, caps every command with `command-timeout` and replaces the manager after a refused connect; never hand out the raw manager), `TlsMaterial`, `RedisError` with fixed text, the re-export `redis`. Feature `ssl` adds `TlsMaterial::from_bundle`; feature `session` adds `RedisSessionStore` (no per-user index). No error, log or `Debug` output holds the URL, a session id or a Redis error text. Tests that need a server are named `redis_conformance_*` and `#[ignore]`d. |
| `oxbloom-cache` | Cache (module M5b). `CacheManager`, `Cache` (`get`, `put`, `evict`, `clear`, `get_or_load`), `CacheStore`, `MemoryStore` (`moka`), `NoopStore`, `CacheSettings` (`cache.*` keys, `PROPERTIES`), `CacheError` with fixed text, the attributes `cacheable` and `cache_evict` (in `oxbloom-macros/src/cache.rs`; `__private` is what they call). Feature `redis` adds `RedisStore`. Rules: no key or value in a log, error or `Debug` (manual `Debug`, `moka`'s prints entries); a failing cache never fails `get_or_load` or an attributed method; the cache stays inside the `#[method_security]` checks, and only `pre_authorize` combines with `cacheable`; cache names hold no `:`. Compile-fail cases in `tests/ui`. See ADR 0103. |
| `oxbloom-messaging` | Messaging. AMQP (module M6a), behind the feature `amqp`: `AmqpSettings` (`amqp.*` keys, `PROPERTIES`), `check_settings`, `check_connection`, `TlsMaterial` (`from_bundle` with feature `ssl`), `RabbitTemplate` (publisher confirms, `mandatory`), `ListenerContainer` (own supervision; `lapin`'s automatic recovery is never enabled), `Listener`, `Delivery`, `HandlerError`, `AmqpListeners`, `AmqpError` with fixed text, the attributes `amqp_listeners` and `amqp_listener` (in `oxbloom-macros/src/amqp.rs`). Rules: no URL, password, body or header value in a log, error or `Debug`; never pass a `lapin` error text on; nothing waits on the broker without a bound; names over 255 bytes are refused before `lapin`, which panics on them. Tests that need a broker are named `amqp_conformance_*` and `#[ignore]`d. `TestRabbit` is in `oxbloom-test` (feature `amqp`); `lapin` there stays behind the feature. Background jobs (module M6b, `src/jobs`): `Job` with `#[derive(Job)]`, `Jobs`, `JobContext`, `wait_queue_name`, `Listener::job`, `#[job_handlers]` and `#[job_handler]` (in `oxbloom-macros/src/job.rs` and `job_handlers.rs`), `ListenerContainer::with_meters` (feature `metrics`). Rules: a job is acknowledged only after its retry publish is confirmed; a retried message carries only the attempt header. See ADR 0104 and ADR 0105. Kafka (module M6c, `src/kafka`), behind the feature `kafka` (`rdkafka` with a vendored OpenSSL, the only way OpenSSL enters the tree): `KafkaSettings` (`kafka.*` keys, `PROPERTIES`), `check_settings`, `check_connection`, `TlsMaterial`, `KafkaTemplate`, `ListenerContainer` (one OS thread per consumer; only that thread touches the consumer), `Listener`, `Record`, `HandlerError`, `KafkaListeners`, `KafkaError` with fixed text, the attributes `kafka_listeners` and `kafka_listener` (in `oxbloom-macros/src/kafka.rs`). Rules: no password, key or record body in a log, error or `Debug`; never pass an `rdkafka` error text on; never log a `ClientConfig`; an offset is stored only for a record that is done; a consumer with a fatal error is leaked, not dropped. Tests that need a broker are named `kafka_conformance_*` and `#[ignore]`d. `TestKafka` is in `oxbloom-test` (feature `kafka`). See ADR 0106. |
| `oxbloom-ai` | Chat with large language models (slices AI 1 to AI 4a): `ChatModel` (`chat`, `stream`), `Schema`, `ToolSpec`, `ToolCall`, `ToolResult`, `Tool`, `Tools`, `ToolLoop` (`src/run.rs`), `#[tool]` and `#[tools]`, `ChatStream`, `ChatEvent`, `ChatRequest`, `ChatResponse`, `Message`, `ContentPart`, `AiError` with fixed text, `AiModels`, `NamedChatModel`, `ChatModelSource`; `EmbeddingModel` (`src/embedding.rs`), `AiEmbeddings`, `EmbeddingModelSource`; feature `config`: `AiSettings` (`ai.*` and `ai.embeddings.*` keys, `PROPERTIES`), `build_model` and `build_embedding_model`; feature `openai`: `OpenAiModel` and `OpenAiEmbeddings`; feature `anthropic`: `AnthropicModel` on the official SDK. Rules: no prompt, reply, embedded text, vector, key or configured value in a log, error, span or `Debug`; never keep, log or format an error of the SDK or of `serde_json`; every call of the SDK runs in `silenced`, every stream of it in `SilencedStream` (polls and drop) and the HTTP client inside them in `audible` (`src/anthropic/quiet.rs`); a stream is retried only while it opens; the SDK version is pinned with `=`, and an update needs the log tests; retry only `Connect`, 429 and 503, never a timeout; no model name in the code; no test calls a provider, the `live_*` tests are `#[ignore]`d. `MockChatModel` and `MockEmbeddingModel` are in `oxbloom-test` (feature `ai`). A tool that fails, and its error, reach neither the model nor a log. See ADR 0107, 0110, 0111 and 0112. |
| `oxbloom-cli` | `oxbloom new` / `oxbloom list` project generator |
| `examples/todos` | A CRUD REST API (`#[controller]` with the verb macros, in-memory store, `Json<T>` for its answers, `Request::json_valid` (feature `validation` of `oxbloom-web`) for its bodies with a 422 problem from the validation errors, `HttpError` for its 404 and 400 answers, `SecurityCustomizer`, `tracing` events at target `todos`), with tests in `tests/api.rs` and `tests/logging.rs`. `make run-todos`. |
| `examples/hello` | Runnable demo of the current features (`#[configuration]`/`#[bean]`, trait and `Vec` injection with `primary`/`order`, a lazy bean with `pre_destroy`, `application.toml` with a `dev` profile, runner, listener, exit code, a `SecurityCustomizer` and `dyn Controller` (the chain and `WebServer` are auto-configured), custom `FailureAnalyzer`, an `#[auto_configuration]` default with a user override behind `hello.custom-greeter`), with in-process tests in `tests/app.rs` and `tests/auto.rs`. Keep it in sync when features land. |

## Workflow for every task

1. Inspect the repo and summarize the current state, risks and open questions in a few lines.
2. Pick one small, coherent step. Touch only the files it needs.
3. Write the failing test first, then the implementation (red, green, refactor).
4. Implement the feature for real. No placeholders presented as features.
5. Add the example for every new or changed public function (see the example rule).
6. Record every architectural decision of the step as an ADR (see "Decisions are ADRs").
7. Run the verification commands below and fix every failure.
8. Update the docs (see the docs update checklist).
9. Run `graphify update .` if `graphify-out/` exists.
10. Finish with: changed files, design decisions (with ADR numbers), exact test results, next sensible step.

## The Superpowers workflow for slices

Architectural slices (a roadmap entry such as C7) follow the Superpowers skills:

1. **Brainstorming.** Classify the request, ask one question at a time, present the design in sections
   and wait for approval of each. Write the spec to `docs/superpowers/specs/YYYY-MM-DD-<topic>-design.md`.
2. **Writing plans.** Turn the spec into a task plan in `docs/superpowers/plans/YYYY-MM-DD-<topic>.md`
   with global constraints, review focus and verification per task.
3. **Subagent-driven execution.** Per task one implementer and one task reviewer. Each fix round gets a
   scoped re-review; at most five fix rounds per task. After the last task, one final whole-slice review
   and one fix wave, no second wave. The controller never fixes code itself; it dispatches, reviews the
   reports and records rulings. A flaky test found later goes back to the original implementer.
4. Deferred minors from the reviews go to `docs/ROADMAP-core.md` under the slice ("Deferred minors from
   the ... reviews"). Stack probes must not grow (ADR 0047). After each slice, record the gate numbers
   (passed test count, feature-matrix counts, probe numbers) in the roadmap entry.

## Decisions are ADRs

- Every architectural decision (a choice between approaches, a dependency choice, a limit, a rejected
  alternative) is recorded as a new ADR in `docs/adr/`, in the same change that implements it.
- Copy `docs/adr/0000-template.md`, take the next free number, and add a row to the index in
  `docs/adr/README.md`. Link the ADR to its spec and plan, and link the spec or plan back to the ADR.
- Never edit the decision of an accepted ADR. Write a new one that supersedes it, say so in its Context,
  and set the old status to `Superseded by ADR NNNN`.
- Specs stay the design documents of a slice. Each decision made in brainstorming, and each controller
  `Ruling:` worth keeping long term, becomes an ADR. Ruling entries in the SDD ledger are scratch; ADRs
  are the record.

## The example rule

Every public function, method, trait, macro and type gets a runnable example. No exceptions.

- Put it in the item's rustdoc as a doctest, so `cargo test --doc` keeps it correct.
- Add the same example, with a sentence on when to use it, to `docs/API.md`.
- Keep examples short, realistic and self-contained. Show the common case first, then the error case
  when the function can fail.
- Use `?` in examples, not `unwrap`, except in tests. Hide boilerplate with `# ` lines.
- Use `Config::from_str`, `env_from` and `App::handle` so examples need no network, files or real
  environment.
- A function without an example is unfinished work.

Doc comment standard:

```rust
/// Returns the path parameter named `name`, e.g. `id` for the route `/users/{id}`.
///
/// # Examples
///
/// ```
/// use oxbloom_web::{HttpMethod, Request};
///
/// let req = Request::new(HttpMethod::Get, "/users/42");
/// assert_eq!(req.param("id"), None); // set by the router, not by `Request::new`
/// ```
pub fn param(&self, name: &str) -> Option<&str> { /* ... */ }
```

For macros and handlers, show a full `#[controller]` impl and a test through `App::handle`.

## Verification

Run all of these before saying a task is done. The first block is what CI runs
(`.github/workflows/ci.yml`); keep the two in step when you add a feature or a crate.

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo test -p oxbloom-web --no-default-features
cargo build -p oxbloom-boot --no-default-features
cargo build -p oxbloom-boot --no-default-features --features logging
cargo build -p oxbloom-boot --no-default-features --features web
cargo build -p oxbloom-boot --no-default-features --features security
cargo build -p oxbloom-boot --no-default-features --features ssl
cargo test -p oxbloom-ssl --all-features
cargo test -p oxbloom-web --features tls
cargo test -p oxbloom-test --features web
cargo test -p oxbloom-test --features web,tls
cargo test -p oxbloom-redis --all-features
cargo build -p oxbloom-redis --no-default-features
cargo build -p oxbloom-redis --no-default-features --features ssl
cargo build -p oxbloom-redis --no-default-features --features session
cargo test -p oxbloom-boot --features session-redis,actuator
cargo build -p oxbloom-boot --no-default-features --features redis
cargo build -p oxbloom-boot --no-default-features --features session-redis
cargo build -p oxbloom-boot --no-default-features --features redis,actuator
cargo tree -i ring --workspace --all-features   # must print nothing
# OpenSSL comes only with `kafka` (ADR 0106): run the CI step "The tree holds no ring crate, ..."
cargo test -p oxbloom-messaging --all-features
cargo build -p oxbloom-messaging --no-default-features
cargo build -p oxbloom-messaging --no-default-features --features amqp
cargo build -p oxbloom-messaging --no-default-features --features ssl
cargo build -p oxbloom-messaging --no-default-features --features amqp,ssl
cargo build -p oxbloom-messaging --no-default-features --features metrics
cargo build -p oxbloom-messaging --no-default-features --features kafka
cargo build -p oxbloom-messaging --no-default-features --features kafka,ssl
cargo test -p oxbloom-boot --features amqp,actuator,ssl
cargo build -p oxbloom-boot --no-default-features --features amqp
cargo build -p oxbloom-boot --no-default-features --features amqp,actuator
cargo build -p oxbloom-boot --no-default-features --features amqp,ssl
cargo build -p oxbloom-boot --no-default-features --features amqp,actuator,ssl
cargo build -p oxbloom-boot --no-default-features --features amqp,metrics
cargo test -p oxbloom-test --features amqp
cargo test -p oxbloom-boot --features kafka,actuator,ssl
cargo test -p oxbloom-boot --no-default-features --features kafka
cargo build -p oxbloom-boot --no-default-features --features kafka
cargo build -p oxbloom-boot --no-default-features --features kafka,actuator
cargo build -p oxbloom-boot --no-default-features --features kafka,ssl
cargo build -p oxbloom-boot --no-default-features --features kafka,actuator,ssl
cargo build -p oxbloom-boot --no-default-features --features kafka,metrics
cargo build -p oxbloom-actuator --no-default-features --features kafka
cargo test -p oxbloom-actuator --features kafka
cargo test -p oxbloom-test --features kafka
cargo test -p oxbloom-ai --all-features
cargo build -p oxbloom-ai
cargo build -p oxbloom-ai --features config
cargo build -p oxbloom-ai --features openai
cargo build -p oxbloom-ai --features anthropic
cargo build -p oxbloom-boot --no-default-features --features ai
cargo build -p oxbloom-boot --no-default-features --features ai,ssl
cargo test -p oxbloom-test --features ai
# also run the CI steps "The anthropic crate comes only with its feature" and "tracing/log-always stays off"
cargo test -p oxbloom-cache --all-features
cargo build -p oxbloom-cache --no-default-features
cargo build -p oxbloom-cache --no-default-features --features redis
cargo test -p oxbloom-boot --features cache-redis
cargo build -p oxbloom-boot --no-default-features --features cache
cargo build -p oxbloom-boot --no-default-features --features cache-redis
cargo test -p oxbloom-validation
cargo test -p oxbloom-web --features validation
cargo test -p oxbloom-web --no-default-features --features validation
cargo tree -e features -p oxbloom-validation --prefix none | awk '{print $1}' | sort -u | grep -Ex ring   # must print nothing
cargo tree -e features -p oxbloom-web -F validation --prefix none | awk '{print $1}' | sort -u | grep -Ex ring   # must print nothing
make check-examples
cargo doc --workspace --all-features --no-deps
```

The Postgres and MySQL conformance tests of the data core, the Redis, AMQP and Kafka conformance tests are `#[ignore]`d.
`make test-db` starts the five servers from `compose.test.yaml` (needs a compose tool) and runs them; run it
when `oxbloom-data`, `oxbloom-redis`, `oxbloom-cache`'s Redis store, their boot wiring, `TestDatabase`, `TestRedis`, `oxbloom-messaging`, `TestRabbit` or `TestKafka` changed.

Also run locally: `cargo test --workspace` (default features), `cargo test -p oxbloom-web --features di`,
`cargo test -p oxbloom-config --features di`, the boot matrix (`cargo test -p oxbloom-boot` with
`--no-default-features`, `--features web`, `logging`, `security`, `ssl` and `--all-features`), and the stack
probes when DI or boot changed.

Public APIs also need an integration test in the crate's `tests/`. Macro errors need a `trybuild`
case in `tests/ui/`; regenerate snapshots with `TRYBUILD=overwrite cargo test -p <crate>` and review
the diff.

Cargo rules:

- Never set `CARGO_TARGET_DIR` or pass `--target-dir`. The shared tmpfs target in `~/.cargo/config.toml`
  is deliberate; the root SSD stalls under cargo writes.
- Do not run long cargo loops in the background while an implementer builds.
- Flaky tests are fixed at their cause, never retried or marked ignored to get a green run.

## Git and commits

- Commits are signed (`commit.gpgsign=true` is configured in this repository). Do not disable signing.
- Messages are plain imperative sentences ("Add the CORS filter"), with no Claude, AI or
  `Co-Authored-By` trailers.
- Work on a feature branch named after the slice (for example `c7-ssl`). Make small commits, one per task.
- Never push, merge to `main` or tag without the user asking. Never force-push. Branch protection on
  `main` (rulesets) requires signed commits and linear history.

## Docs site and CI

- The site is built from `docs/` and `branding/` by `scripts/gen-book-summary.sh` (generates
  `docs/SUMMARY.md` and copies brand assets to `docs/assets`, both git-ignored) and `mdbook build`
  (theme in `theme/`, output in `book-out/`). `.github/workflows/pages.yml` deploys it with the rustdoc
  under `api/`. Run both commands after changing docs; the build must succeed.
- CI is `.github/workflows/ci.yml`: format and clippy, tests, the feature matrix, examples, docs.
  Releases come from `v*` tags (`.github/workflows/release.yml`).
- Dependabot PRs are never merged blind. Apply the update locally with `cargo update -p <crate>`, run the
  full gate, then close the PR with a comment (or merge it when the user asks).

## Docs update checklist

Per slice, or per task that changes public behavior:

- `docs/API.md`: every new public item with its example.
- The guide chapter under `docs/guide/`. Chapters are numbered files; keep the numbers contiguous and fix
  cross-links when you add or move one.
- `README.md` only for status or links.
- `docs/ROADMAP-core.md`: the delivered list, deferred minors and gate numbers.
- The ADRs in `docs/adr/` and their index.
- `graphify update .`.

## Quality rules

- No breaking change without a stated reason. Keep dependencies few; pin versions in one place.
- Keep crates small and optional. Couple them through traits and feature flags. No provider or
  framework dependency in `oxbloom-core`.
- Test HTTP edge cases: `HEAD`, `OPTIONS`, 404, 405, and disabled `TRACE`/`CONNECT`.
- Secure by default: bodies capped, header timeout, `TRACE`/`CONNECT` off, secrets redacted, error
  messages name keys and paths, never values.
- No own cryptography. Secrets only from environment or secret storage, never in source, logs or
  errors.
- Routes sharing a path position must use the same parameter name (`{id}` everywhere).
- Generated projects (`oxbloom new`) must compile and pass their tests. Output must be
  reproducible for the same CLI version and flags.
- Document public APIs and return clear, actionable errors.
- Logging: a library crate must never call `LoggingSystem::init`; only boot or the application installs the global subscriber, once per process. Libraries emit `tracing` events and nothing else. Never put a configuration value, a secret or a request credential into a log event or an error: name the key instead. A test that installs a subscriber, or runs an application with the feature `logging`, either lives in its own test binary or calls `.logging(false)`, because the global subscriber is per process.
- Docs, comments, specs, plans and commit messages are plain full sentences.

## Security rules

- Never publish keys, tokens or personal data (including the maintainer's email address) in files,
  commits, issues or requests to external services.
- Test certificates and keys are generated at test time; never commit key material (ADR 0073).
- Before making anything public, check `git ls-files` for secrets and personal data.

## Planned work (not started, do not describe as available)

Slices 7a, 7b, 8 (method security) and 9 (parts A: HTTP client, B: OAuth2 login, C: OAuth2 client) are done;
health and observability, database, jobs/queue/scheduler, React integration, the later slices of `oxbloom-ai`
(retrieval over embeddings; chat, streaming, tools with their loop, structured output and embeddings are done, ADRs 0107, 0108, 0110, 0111 and 0112),
`oxbloom add`, MVC web style, DI scopes (transient, request). See `docs/ROADMAP-core.md`.

`oxbloom-ai` rules for these slices too: provider-neutral traits, adapters behind features or
crates, mock provider for tests (no API key needed), keys only from environment, timeouts and
bounded retries, tool calls never run on model output alone: the application decides and approves.

## Asking vs. deciding

Unclear requirement: ask one targeted question. Otherwise take the conservative, extensible
default, say which you chose, and record it as an ADR when it is architectural. Confirm before deleting
files or other hard-to-reverse changes.
