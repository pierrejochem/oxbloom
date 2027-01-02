# Module roadmap (from spring-boot/module)

Date: 2026-10-24

Source: the 130 directories under `spring-projects/spring-boot/tree/main/module` (listed with `gh api repos/spring-projects/spring-boot/contents/module`). The listing shows names only. What each module does comes from knowledge of Spring Boot, and the Rust libraries named below are candidates that each slice's design step must confirm.

Every item that is built becomes its own slice with its own spec, plan and review, as in Slices 1 to 5 and C2. Nothing here is implemented yet. It builds on the core roadmap in `docs/ROADMAP-core.md`: most of these crates need DI v2 (C1), the application lifecycle (C3) and auto-configuration (C4) first.

## How the 130 modules reduce

Spring Boot splits one feature into many modules: the feature itself, its `-test` module, its servlet or reactive variants, and one module per JSON or template library. Rust needs far fewer crates:

- **-test modules** (about 25) fold into `oxbloom-test` (slice C10) as helpers, not separate crates.
- **Servlet containers and reactive runtimes** (`tomcat`, `jetty`, `netty`, `reactor-netty`, `reactor`, `servlet`, `webflux`, `webmvc`, `web-server`) do not apply: Oxbloom runs on Hyper and Tokio, and `oxbloom-web` already covers routing and serving.
- **ORM and JPA stack** (`jpa`, `hibernate`, `persistence`, `data-jpa`, `data-commons`) has no direct Rust equivalent. The data slice below uses a SQL toolkit instead.
- **Packaging and legacy modules** (`autoconfigure-classic`, `autoconfigure-classic-modules`, `test-classic-modules`, `cloudfoundry`, `devtools`, `h2console`) do not apply or belong to tooling later.

## Mapping

| Spring Boot modules | Oxbloom plan | Status |
|---|---|---|
| `actuator`, `actuator-autoconfigure`, `health` | `oxbloom-actuator` (slice C8): health, liveness and readiness, info | done in core slice C8 |
| `micrometer-metrics`, `micrometer-observation`, `micrometer-tracing*`, `opentelemetry`, `zipkin` | `oxbloom-observability`: metrics, `tracing` spans, OpenTelemetry export | M2a done on 2026-12-23 (a `MeterRegistry` with counters, gauges and timers, a per-route request timer, the endpoints `/metrics`, `/metrics/{name}` and `/prometheus`, the feature `metrics` of `oxbloom-boot`; see ADR 0098); M2b1 done on 2026-12-23 (the W3C trace context, the span `http.request`, trace ids in the log lines, `TraceContext::current()`, the interceptor `TracePropagation`, the feature `tracing` of `oxbloom-boot`; see ADR 0099); M2b2 done on 2026-12-23 (the span `http.request` of every sampled request sent to an OpenTelemetry collector as OTLP/HTTP with JSON by an own exporter over `HttpClient`, the feature `otlp` of `oxbloom-observability` and `oxbloom-boot`, the `management.tracing.otlp.*` keys; see ADR 0100) |
| `http-client`, `restclient`, `webclient`, `http-converter`, `http-codec` | `oxbloom-http-client`: outbound HTTP with timeouts, retries and SSL bundles (candidate: `reqwest`) | done: M1, delivered in security Slice 9 part A on 2026-11-23 (the `HttpClient` trait, `ReqwestClient`, `RetryingClient`, `InterceptedClient`, the `http.client.*` keys, `HttpClientAutoConfiguration`, `MockHttpClient`; HTTP/2, a proxy setter and per-host clients are parked) |
| `jackson`, `jackson2`, `gson`, `jsonb`, `kotlinx-serialization-json` | covered by `serde_json` and the JSON work in slice C6; no separate crates | folded |
| `validation` | done: `oxbloom-validation` (module M4): a `Validate` trait with a derive, request-body validation through `Request::json_valid` (feature `validation` of `oxbloom-web`) and a 422 problem that lists the failing fields; the hook for configuration binding (C2b) is parked | M4 done on 2026-12-23, ADR 0101 |
| `jdbc`, `r2dbc`, `data-jdbc`, `data-r2dbc`, `sql`, `transaction`, `jooq` | `oxbloom-data`: pooled SQL access, transactions and migrations on `sqlx` | M3a done on 2026-11-25 (PostgreSQL, MySQL and SQLite pools from the `data.*` keys, `DataSources`, `transaction` with savepoints and per-driver options, `transaction_with_retry`, `DataAutoConfiguration`, `DataService`, `DataHealthIndicator`, `TestDatabase`, `make test-db`; see ADR 0096 and the guide chapter 29; parked: a qualifier mechanism, pools that follow bundle reloads, ambient transactions, a repository layer); M3b done on 2026-11-25 (schema migrations on `sqlx::migrate` with `sqlx-cli` compatible files and history table, run from a directory or an embedded `EmbeddedMigrations` bean at `DataService` start, `migrate::run` and `migrate::revert`, the `data.migrations.*` keys, the `migrations` health detail, `MigrationFiles` and `TestDatabase::with_migrations`, the migration conformance suite; see ADR 0097; parked: repeatable and Flyway-style scripts, a baseline, automatic down migration, a command line tool (use `sqlx-cli`), concurrent migration of several sources, a dry run, profiles, a lock timeout other than `timeout`, cancelling a timed-out statement) |
| `jpa`, `hibernate`, `persistence`, `data-jpa`, `data-commons` | no ORM; maybe a thin repository layer on `oxbloom-data` later | skipped for now |
| `flyway`, `liquibase` | schema migrations inside `oxbloom-data` | M3b done on 2026-11-25 (on `sqlx::migrate`, no Flyway-style repeatable scripts or baseline; see the `oxbloom-data` row and ADR 0097) |
| `data-redis`, `session-data-redis` | done: `oxbloom-redis` on the `redis` crate (module M5a): a configured, reconnecting connection, TLS from SSL bundles, a session store, a health indicator and `TestRedis`; cluster, Sentinel and publish/subscribe are open | M5a done on 2026-12-24, ADR 0102 |
| `cache` | done: `oxbloom-cache` (module M5b): a cache object, `#[cacheable]` and `#[cache_evict]`, stores in memory and in Redis; single flight, metrics and a two-level cache are open | M5b done on 2026-12-25, ADR 0103 |
| `mongodb`, `data-mongodb`, `cassandra`, `data-cassandra`, `couchbase`, `data-couchbase`, `elasticsearch`, `data-elasticsearch`, `neo4j`, `data-neo4j`, `ldap`, `data-ldap`, `hazelcast` | one crate per store on demand, after `oxbloom-data` and `oxbloom-redis` have settled the pattern | later, on demand |
| `amqp`, `amqp-rabbitmq`, `rabbitmq`, `kafka`, `jms`, `activemq`, `artemis`, `pulsar`, `integration` | AMQP done: `oxbloom-messaging` on `lapin` (module M6a): publisher with confirms, listeners with recovery and dead-letter queues, health indicator, `TestRabbit`; background jobs with delayed retries (module M6b); Kafka on `rdkafka` with consumer groups, dead-letter topics, health indicator and `TestKafka` (module M6c) | M6a done on 2026-12-25, ADR 0104; M6b done on 2026-12-26, ADR 0105; M6c done on 2026-12-27, ADR 0106 |
| `security`, `security-oauth2-resource-server` | done: `oxbloom-security` (Slice 5, and Slice 6a: password encoding, user details, HTTP Basic, Slice 6b: sessions with an in-memory store and a stateless encrypted cookie, Slice 6c: form login, logout, a saved request and a default login page, Slice 6d: CSRF tokens, Slice 7a: security headers and session management, Slice 7b: remember-me, and Slice 8: method security with `#[method_security]`, `#[pre_authorize]`, `#[post_authorize]`, `#[pre_filter]` and `#[post_filter]`, done on 2026-11-23, see ADR 0092 and the Slice 8 spec `2026-11-23-method-security-design.md` and plan `2026-11-23-method-security.md` (local files under `docs/superpowers`, named without a link); parked: asynchronous `custom` checks, an expression language, decision caching) | 5, 6a, 6b, 6c, 6d, 7a, 7b and 8 done |
| `security-oauth2-client`, `security-oauth2-authorization-server`, `security-saml2`, `security-test` | security Slice 9: OAuth2 and OpenID Connect login done in part B on 2026-11-24 (feature `oauth2` of `oxbloom-security` and `oxbloom-boot`, `security.oauth2.*` keys, `FakeProvider` in `oxbloom-test`; see ADR 0094 and the Slice 9 spec `2026-11-23-oauth2-design.md` and plan `2026-11-23-oauth2.md`, local files under `docs/superpowers`, named without a link; parked: RP-initiated logout, provider presets, a configurable callback path); the OAuth2 client done in part C on 2026-11-24 (`OAuth2Client` with client credentials and the refresh of the user's tokens, `ClientCredentialsInterceptor`, `BearerRetryClient`, `UserTokenInterceptor`, `OAuth2ClientAutoConfiguration` in `oxbloom-boot`; see ADR 0095 and the guide chapter 28; parked: the device code grant, token exchange, revocation, a persistent token store, dynamic client registration); authorization server and SAML2 later | Slice 9 done (parts A, B and C) |
| `session`, `session-jdbc`, `session-data-redis` | done: `oxbloom-security` (security Slice 6b: the session filter, an in-memory store, a stateless cookie backend); CSRF came with Slice 6d; security Slice 7a added the per-user limit, `SessionRegistry` and revalidation for the in-memory store; remember-me (Slice 7b, a stateless signed cookie that works with both backends) is done; the Redis store (module M5a, without a per-user limit) is done and SQL stores are open | 7a, 7b and the Redis store done, SQL store planned |
| `mustache`, `freemarker`, `thymeleaf`, `groovy-templates` | `oxbloom-templates`: server-side rendering (candidates: `minijinja`, `askama`) | M7 |
| `websocket`, `rsocket` | `oxbloom-websocket` (candidate: `tokio-tungstenite`); RSocket skipped | M8 |
| `graphql` | `oxbloom-graphql` (candidate: `async-graphql`) | M8 |
| `grpc-client`, `grpc-server` | `oxbloom-grpc` (candidate: `tonic`) | M8 |
| `quartz`, `batch`, `batch-jdbc`, `batch-data-mongodb` | scheduling is `oxbloom-tasks` (cron, fixed rate, fixed delay), done in core slice C9a; `batch` becomes `oxbloom-batch` on top of `oxbloom-data` | C9a done, then M9 |
| `mail`, `sendgrid` | `oxbloom-mail` (candidate: `lettre`) | M9 |
| `hateoas`, `data-rest` | `oxbloom-hateoas` only if a hypermedia API is wanted; no auto-exposed repositories | skipped for now |
| `jersey`, `webservices` (SOAP), `restdocs` | do not apply | skipped |
| `*-test` (about 25 modules) | `oxbloom-test` helpers per feature crate | folded into C10 |

## Proposed order

Core slices C1 (DI v2), C3 (application lifecycle), C4 (auto-configuration) and C5 (logging) come first, because every crate below registers itself through them. Then, in this order:

1. **M1 `oxbloom-http-client`** (done on 2026-11-23, in security Slice 9 part A). The JWKS fetcher of `oxbloom-security` runs on it, and `http.client.ssl-bundle` makes the SSL bundles (C7) useful for outbound calls.
2. **M2 `oxbloom-observability` with the actuator (C8).** Split in two: M2a, metrics (done on 2026-12-23, ADR 0098), M2b1, `tracing` spans with `traceparent` propagation and trace ids in the logs (done on 2026-12-23, ADR 0099), and M2b2, OpenTelemetry export (OTLP, done on 2026-12-23, ADR 0100). Health is done in C8.
3. **M3 `oxbloom-data`.** Pooled SQL, transactions, migrations. M3a (pools, transactions, health and tests on `sqlx`, no query API) is done on 2026-11-25; M3b (migrations on `sqlx::migrate`, run at startup or from code) is done on 2026-11-25.
4. **M4 `oxbloom-validation`** (done on 2026-12-23, ADR 0101). The hook for config binding (C2b) is parked.
5. **M5 `oxbloom-redis` and `oxbloom-cache`.** M5a (`oxbloom-redis`) is done on 2026-12-24 (ADR 0102); M5b (`oxbloom-cache`) is done on 2026-12-25 (ADR 0103). Gate numbers are in `ROADMAP-core.md`.
6. **M6 `oxbloom-messaging`.** M6a (AMQP on `lapin`) is done on 2026-12-25 (ADR 0104), M6b (background jobs) on 2026-12-26 (ADR 0105) and M6c (Kafka on `rdkafka`) on 2026-12-27 (ADR 0106).
7. **M7 `oxbloom-templates`.**
8. **M8 `oxbloom-websocket`, `oxbloom-graphql`, `oxbloom-grpc`** as three independent slices.
9. **M9 `oxbloom-batch`, `oxbloom-mail`.**
10. Store-specific crates only on demand.

Outside the modules of Spring Boot, `oxbloom-ai` gives Oxbloom what Spring AI gives Spring Boot. Slice AI 1 (chat with several named providers) is done on 2026-12-27 (ADR 0107). Streaming from the model (AI 2a) is done on 2026-12-30 (ADR 0108). Server-sent events in `oxbloom-web` (AI 2b) are done on 2026-12-30 (ADR 0109). Tool calls and structured output (AI 3a) are done on 2026-12-31 (ADR 0110). The loop that runs tools, with `#[tool]` and approval (AI 3b), is done on 2027-01-01 (ADR 0111). Embeddings (AI 4a) are done on 2027-01-02 (ADR 0112). Retrieval (AI 4b) is open.

Security Slices 6a, 6b, 6c and 6d are done; Slices 7 to 9 interleave: sessions need Redis or SQL stores (after M3 or M5), OAuth2 login needed `oxbloom-http-client` (M1, done); Slice 9 is done with OAuth2 login (part B) and the OAuth2 client (part C).

## What each crate follows

- Optional by default: no crate pulls its client library unless the cargo feature is on, as `oxbloom-security` does with `jwks`.
- Configuration through `oxbloom-config`: a typed `*.` prefix, secrets as `Secret<T>`, limits with documented defaults.
- Secure by default and value-free errors, with the hygiene test pattern from `oxbloom-config`.
- One doc example per public function, per `AGENT.md`.

## Open questions for the design steps

- M3: decided in M3a: `sqlx`, with no query API in `oxbloom-data` (the application uses `sqlx` directly, including its compile-time checked macros if it wants them). Decided in M3b: migrations are `sqlx` files (a directory or embedded with `sqlx::migrate!`) run by `oxbloom_data::migrate` at `DataService` start (ADR 0097).
- M4: decided in M4: an own `Validate` trait and derive with `regex` for patterns, errors that never hold the input value, bounded work (`Limits`), and a 422 problem body built from `ValidationErrors` in `oxbloom-web` behind the feature `validation`; `validator` and `garde` were rejected (ADR 0101).
- M2: decided in M2a: metrics are an own small registry exposed as a Prometheus text endpoint and as JSON on the actuator. Decided in M2b1: `tracing` is the single logging and tracing facade, and the trace context is an own small implementation on it (ADR 0099). Decided in M2b2: the OTLP export is an own small exporter over `HttpClient` with `serde_json`, and no OpenTelemetry crate, `prost` or `tonic` is added (ADR 0100).
- M1/M6/M8: the client libraries bring TLS back-ends; settle one TLS provider workspace-wide (`aws-lc-rs` is already pulled in by `reqwest`).
- Whether Oxbloom re-exports feature crates behind one umbrella crate with features, as Spring's starters do.
