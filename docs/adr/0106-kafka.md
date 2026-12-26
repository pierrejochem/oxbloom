# ADR 0106: Kafka messaging is `oxbloom-messaging` on `rdkafka`, the one place where OpenSSL may enter the tree

- **Status:** Accepted
- **Date:** 2026-12-26
- **Source:** the Kafka design spec `2026-12-26-kafka-design.md` (a local file, not linked), its plan `2026-12-26-kafka.md` and the implementation of that plan

## Context

Slice M6c adds publishing to and consuming from Apache Kafka, shaped like the AMQP side ([ADR 0104](0104-amqp.md)). A record must not be lost by default, so the client's handling of consumer groups, offsets and reconnects matters more than its language. ADR 0104 ruled that neither `ring` nor OpenSSL may enter the tree. The mature Kafka client, `librdkafka`, does TLS with OpenSSL only.

## Decision

**The client.** The feature `kafka` of `oxbloom-messaging` depends on `rdkafka` 0.40 without default features, with `tokio`, `ssl-vendored`, `libz`, `zstd` and `tracing`. Without `zstd`, a topic that another producer compressed with it could not be read. `librdkafka` and OpenSSL are built from source and linked statically. The feature is independent of `amqp`, and `ssl` turns on no client: it adds the bundle support of the clients that are on.

**The exception to ADR 0104.** OpenSSL may be in a tree only through the feature `kafka`. `ring` stays banned everywhere. CI checks that `ring` is absent with all features, and that `openssl` and `openssl-sys` are absent with every feature of the workspace except those named `kafka`. ADR 0104 stays in force in every other point.

**Trust roots without a bundle.** The vendored OpenSSL looks for its certificates below `/usr/local/ssl`, and `librdkafka` as `rdkafka-sys` builds it does not search elsewhere by itself. On the development machine (Ubuntu) a TLS connection without further settings therefore trusted no system root and refused a public certificate. A client with `tls` and without a trust store from a bundle sets `ssl.ca.location` to `probe`, with which `librdkafka` takes the first of the usual system locations that exists (here `/etc/ssl/certs/ca-certificates.crt`). It does not set it when `SSL_CERT_FILE` or `SSL_CERT_DIR` is set, which OpenSSL then follows, as the platform verifier of the AMQP side does. A trust store of a bundle is passed as `ssl.ca.pem` without `ssl.ca.location`, so it replaces the system roots. Feeding the roots of `rustls-native-certs` as PEM was not needed.

Cargo sets `SSL_CERT_FILE` and `SSL_CERT_DIR` for the programs it runs, so `cargo test` and `cargo run` hide this behaviour. A test of the trust roots has to remove both variables.

## Consequences

Good:

- A mature client with consumer groups, the idempotent producer and its own reconnects.
- A build without `kafka` compiles no Kafka code and gets no new dependency.

Bad:

- **Updates of vendored OpenSSL are the application's task.** A security fix of OpenSSL or `librdkafka` reaches an application only when it updates `openssl-src` or `rdkafka-sys` and builds again. An update of the operating system changes nothing.
- A build with `kafka` needs a C compiler, `make` and Perl.
- Measured on the development machine with a debug build of `oxbloom-messaging`, the other dependencies already built: `--features kafka` took 3 min 9 s and added about 320 MB to the target directory.
- Certificates must have a subject that differs from their issuer: OpenSSL takes one with equal names for self-signed. `rcgen` gives both the same default name.
- There is no Kerberos (GSSAPI) and no OAuth.

## Alternatives considered

- **`krafka`**, pure Rust with rustls on `aws-lc-rs`: keeps the rule of ADR 0104, but was first released in February 2026. It was recommended; the user picked `rdkafka` for its maturity.
- **`rdkafka` without TLS**: keeps the rule, but has no encrypted connections.
- **A system OpenSSL**: the development machine has no OpenSSL development package, and the build would depend on the machine.
