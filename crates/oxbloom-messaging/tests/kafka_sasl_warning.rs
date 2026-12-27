//! The warning for SASL without TLS. It is alone in its test binary: `tracing` caches the
//! interest of a call site for the whole process, so another test would race it.
#![cfg(feature = "kafka")]

use std::sync::{Arc, Mutex};

use oxbloom_config::Config;
use oxbloom_messaging::kafka::KafkaSettings;

/// Reads `lines` below a `kafka` table.
fn settings(lines: &str) -> KafkaSettings {
    let toml = format!("[kafka]\nbootstrap-servers = \"localhost:9092\"\n{lines}");
    KafkaSettings::from_config(&Config::from_str(&toml).unwrap()).unwrap()
}

/// Collects the fields of the events of one thread.
#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<String>>>);

impl tracing::Subscriber for Events {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let metadata = event.metadata();
        let mut line = format!("{} {}", metadata.level(), metadata.target());
        event.record(
            &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                line += &format!(" {field}={value:?}");
            },
        );
        self.0.lock().unwrap().push(line);
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[test]
fn sasl_without_tls_logs_one_warning() {
    let sasl = "[kafka.sasl]\nmechanism = \"plain\"\nusername = \"app\"\npassword = \"hunter2\"";
    let events = Events::default();
    tracing::subscriber::with_default(events.clone(), || settings(sasl));
    let lines = events.0.lock().unwrap().clone();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with("WARN oxbloom::kafka ") && !lines[0].contains("hunter2"));

    let events = Events::default();
    tracing::subscriber::with_default(events.clone(), || settings(&format!("tls = true\n{sasl}")));
    assert!(events.0.lock().unwrap().is_empty());
}
