//! The metrics endpoints of a boot built without the feature `security`: they are open, and
//! boot logs one `warn` event at the target `oxbloom::boot` when it registers them.
//!
//! Boot's own tests always build `security` (through its dev-dependency on this crate), so
//! this case runs here: `cargo test -p oxbloom-test --features web`. The test has its own test
//! binary because it installs a global subscriber; a test thread without one, running in
//! parallel, could cache the `warn` callsite as off and hide the event.

#![cfg(all(feature = "web", not(feature = "security")))]

use std::io::Write;
use std::sync::{Arc, Mutex};

use oxbloom_boot::{ActuatorAutoConfiguration, MetricsAutoConfiguration};
use oxbloom_test::TestApp;
use oxbloom_web::{Controller, HttpMethod, Route};
use tracing_subscriber::fmt::MakeWriter;

/// The application's own controller: the actuator joins a web application, it never makes one.
struct Ping;
impl Controller for Ping {
    fn routes(self: Arc<Self>) -> Vec<Route> {
        vec![Route::new(HttpMethod::Get, "/ping", |_| async { "pong" })]
    }
}

fn open_app() -> TestApp {
    TestApp::web()
        .auto_configuration::<MetricsAutoConfiguration>()
        .auto_configuration::<ActuatorAutoConfiguration>()
        .configure(|b| {
            b.instance(Ping)
                .provides(|c: Arc<Ping>| -> Arc<dyn Controller> { c })
        })
}

/// The `warn` lines of the metrics endpoints at the target `oxbloom::boot`.
fn warnings(logs: &LogBuffer) -> Vec<String> {
    logs.contents()
        .lines()
        .filter(|l| l.contains("WARN") && l.contains("oxbloom::boot") && l.contains("prometheus"))
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn warn_event_at_oxbloom_boot_is_logged_once() {
    let logs = LogBuffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();

    let app = open_app().start().await;
    // Nothing authenticates the endpoints.
    assert_eq!(app.client().get("/ping").send().await.status(), 200);
    let res = app.client().get("/actuator/prometheus").send().await;
    assert_eq!(res.status(), 200);
    assert!(res.text().contains("process_uptime"));
    assert_eq!(
        app.client().get("/actuator/metrics").send().await.status(),
        200
    );
    app.stop().await;

    let seen = warnings(&logs);
    assert_eq!(seen.len(), 1, "{seen:#?}");
    assert!(seen[0].contains("unauthenticated"), "{}", seen[0]);
    assert!(seen[0].contains("metrics"), "{}", seen[0]);
    // The text names the endpoints only, never a meter.
    assert!(!seen[0].contains("process.uptime"), "{}", seen[0]);
    assert!(!seen[0].contains("http.server"), "{}", seen[0]);

    // With both endpoints switched off there is nothing to warn about.
    let off = "[management.endpoint.metrics]\nenabled = false\n\
               [management.endpoint.prometheus]\nenabled = false\n";
    let quiet = open_app().config_str(off).start().await;
    assert_eq!(
        quiet
            .client()
            .get("/actuator/prometheus")
            .send()
            .await
            .status(),
        404
    );
    quiet.stop().await;
    assert_eq!(warnings(&logs).len(), 1, "{:#?}", warnings(&logs));
}

/// Keeps every formatted event in memory.
#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl Write for LogBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for LogBuffer {
    type Writer = LogBuffer;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl LogBuffer {
    fn contents(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}
