//! A failed connection check writes all that `librdkafka` queued about it. It is alone in its
//! test binary: the lines come from a blocking thread, so the subscriber is the global one.
#![cfg(feature = "kafka")]

use std::sync::{Arc, Mutex};

use oxbloom_config::Config;
use oxbloom_messaging::kafka::{KafkaError, KafkaSettings, TlsMaterial, check_connection};

/// Collects the fields of the events of `librdkafka`.
#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<String>>>);

impl tracing::Subscriber for Events {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target() == "librdkafka"
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        event.record(
            &mut |_: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                self.0.lock().unwrap().push(format!("{value:?}"));
            },
        );
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn a_failed_check_logs_every_broker_it_could_not_reach() {
    // Bound and dropped: nothing listens on the ports.
    let listeners = [(); 2].map(|()| std::net::TcpListener::bind("127.0.0.1:0").unwrap());
    let brokers = listeners.map(|listener| listener.local_addr().unwrap().to_string());
    let events = Events::default();
    tracing::subscriber::set_global_default(events.clone()).unwrap();
    let config = Config::from_str(&format!(
        "[kafka]\nbootstrap-servers = \"{}\"\nconnect-timeout = \"2s\"",
        brokers.join(",")
    ))
    .unwrap();
    let settings = KafkaSettings::from_config(&config).unwrap();
    let result = check_connection(&settings, &TlsMaterial::default()).await;
    assert_eq!(result, Err(KafkaError::Connect));
    let lines = events.0.lock().unwrap().join("\n");
    for broker in &brokers {
        assert!(
            lines.contains(broker.as_str()),
            "{broker} is not in:\n{lines}"
        );
    }
}
