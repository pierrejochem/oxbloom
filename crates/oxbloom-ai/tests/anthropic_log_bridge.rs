//! Without a `tracing` subscriber, `tracing` with its feature `log` sends events to the `log`
//! crate. The logs of the SDK of Anthropic do not get there either.
//!
//! One test only: the logger and the switch between the two crates belong to the process.

mod logs;

use std::sync::Mutex;

struct Capture(Mutex<Vec<String>>);

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        let line = format!("{}: {}", record.target(), record.args());
        self.0.lock().unwrap().push(line);
    }

    fn flush(&self) {}
}

static LOGGER: Capture = Capture(Mutex::new(Vec::new()));

#[tokio::test]
async fn prompts_and_replies_never_reach_a_logger() {
    log::set_logger(&LOGGER).unwrap();
    log::set_max_level(log::LevelFilter::Trace);

    logs::every_outcome().await;
    logs::every_stream().await;

    let lines = LOGGER.0.lock().unwrap();
    // The bridge is on: the span of the first call went through it.
    assert!(
        lines.iter().any(|line| line.contains("ai.chat")),
        "{lines:?}"
    );
    logs::assert_no_leak(&lines, |line| line);
}
