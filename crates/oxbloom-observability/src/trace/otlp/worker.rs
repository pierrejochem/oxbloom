//! The background worker of the OTLP exporter: batching, export attempts, the classification
//! of answers, the backoff, the drain on shutdown and the rate-limited warning.
//!
//! The worker owns the receiving end of the queue. It collects spans until `batch-size` are
//! waiting or `flush-interval` has passed since the first span of the batch, encodes the batch
//! and sends it with at most [`MAX_ATTEMPTS`] attempts. Only one export is in flight at a time.
//! Each attempt runs in its own spawned task under `tokio::time::timeout`, so a panicking or
//! hanging client cannot stop the worker, and a spawned task never inherits the trace context
//! of a request.

use std::future::{Future, pending, poll_fn};
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::task::Poll;
use std::time::Duration;

use oxbloom_http_client::{Body, HttpClientError, Request, Response};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep, timeout, timeout_at};

use super::encode::encode_batch;
use super::exporter::Shared;
use crate::FinishedSpan;

/// The most attempts one batch gets.
pub(crate) const MAX_ATTEMPTS: usize = 3;
/// The waits before the second and the third attempt.
pub(crate) const BACKOFF: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(2)];
/// The shortest time between two warnings.
pub(crate) const WARN_INTERVAL: Duration = Duration::from_secs(60);

/// What to do with a batch after one attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The collector took the batch.
    Success,
    /// The batch is dropped without a further attempt.
    Drop,
    /// The batch gets another attempt, if any is left.
    Retry,
}

/// Classifies the result of one attempt: 2xx is success; 429, 5xx, a timeout, a failed
/// connection and a network error are retried; every other status (redirects included) and
/// every other error drops the batch.
pub(crate) fn classify(result: &Result<Response, HttpClientError>) -> Outcome {
    match result {
        Ok(response) => {
            let status = response.status();
            if status.is_success() {
                Outcome::Success
            } else if status.as_u16() == 429 || status.is_server_error() {
                Outcome::Retry
            } else {
                Outcome::Drop
            }
        }
        Err(HttpClientError::Timeout | HttpClientError::Network | HttpClientError::Connect) => {
            Outcome::Retry
        }
        Err(_) => Outcome::Drop,
    }
}

/// The cause class named in the warning. It never holds a URL or a header.
fn cause_of(result: &Result<Response, HttpClientError>) -> String {
    match result {
        Ok(response) => format!("status {}", response.status().as_u16()),
        Err(error) => error.to_string(),
    }
}

/// Counts dropped spans into the warning and logs it at most once per [`WARN_INTERVAL`].
#[derive(Default)]
struct Warner {
    last: Option<Instant>,
    dropped: u64,
}

impl Warner {
    fn note(&mut self, spans: u64, cause: &str) {
        self.dropped = self.dropped.saturating_add(spans);
        let now = Instant::now();
        if self.last.is_some_and(|last| now < last + WARN_INTERVAL) {
            return;
        }
        tracing::warn!(
            target: "oxbloom::trace::otlp",
            cause = %cause,
            dropped = self.dropped,
            "OTLP spans were dropped"
        );
        self.last = Some(now);
        self.dropped = 0;
    }
}

/// The first of two futures to be ready, polled in order, so `first` wins a tie.
enum Either<A, B> {
    First(A),
    Second(B),
}

async fn either<A: Future, B: Future>(first: A, second: B) -> Either<A::Output, B::Output> {
    let mut first = pin!(first);
    let mut second = pin!(second);
    poll_fn(|cx| {
        if let Poll::Ready(value) = first.as_mut().poll(cx) {
            return Poll::Ready(Either::First(value));
        }
        if let Poll::Ready(value) = second.as_mut().poll(cx) {
            return Poll::Ready(Either::Second(value));
        }
        Poll::Pending
    })
    .await
}

/// Waits for the stop signal and returns its deadline. Once the signal is taken, or when the
/// exporter is gone without a stop, it never returns.
async fn stopped(stop: &mut Option<oneshot::Receiver<Instant>>) -> Instant {
    let Some(receiver) = stop.as_mut() else {
        return pending().await;
    };
    let result = receiver.await;
    *stop = None;
    match result {
        Ok(deadline) => deadline,
        Err(_) => pending().await,
    }
}

/// The worker state.
pub(crate) struct Worker {
    shared: Arc<Shared>,
    receiver: mpsc::Receiver<FinishedSpan>,
    stop: Option<oneshot::Receiver<Instant>>,
    deadline: Option<Instant>,
    warner: Warner,
}

impl Worker {
    /// A worker that runs until the stop signal on `stop`.
    pub(crate) fn new(
        shared: Arc<Shared>,
        receiver: mpsc::Receiver<FinishedSpan>,
        stop: Option<oneshot::Receiver<Instant>>,
    ) -> Self {
        Self {
            shared,
            receiver,
            stop,
            deadline: None,
            warner: Warner::default(),
        }
    }

    /// Sets the stop deadline of a worker that only drains.
    pub(crate) fn set_deadline(&mut self, deadline: Instant) {
        self.deadline = Some(deadline);
    }

    /// Collects and sends batches until the stop signal, then drains the queue.
    pub(crate) async fn run(mut self) {
        let batch_size = self.shared.batch_size;
        let mut batch: Vec<FinishedSpan> = Vec::with_capacity(batch_size);
        let mut batch_deadline = Instant::now();
        loop {
            self.report_queue_full();
            let receiver = &mut self.receiver;
            let waiting = !batch.is_empty();
            let receive = async move {
                if waiting {
                    timeout_at(batch_deadline, receiver.recv()).await
                } else {
                    Ok(receiver.recv().await)
                }
            };
            match either(stopped(&mut self.stop), receive).await {
                Either::First(deadline) => {
                    self.deadline = Some(deadline);
                    break;
                }
                Either::Second(Ok(Some(span))) => {
                    if batch.is_empty() {
                        batch_deadline = Instant::now() + self.shared.flush_interval;
                    }
                    batch.push(span);
                    if batch.len() >= batch_size {
                        self.send(std::mem::take(&mut batch)).await;
                    }
                }
                Either::Second(Ok(None)) => {
                    // The exporter is gone without a stop: drain what is left.
                    self.deadline = Some(Instant::now() + self.shared.timeout);
                    break;
                }
                Either::Second(Err(_elapsed)) => self.send(std::mem::take(&mut batch)).await,
            }
            if self.deadline.is_some() {
                break;
            }
        }
        self.drain(batch).await;
    }

    /// Sends `batch` and what is left in the queue, one attempt per batch, until the deadline;
    /// the rest counts as `shutdown`.
    pub(crate) async fn drain(mut self, mut batch: Vec<FinishedSpan>) {
        self.receiver.close();
        let deadline = *self.deadline.get_or_insert_with(Instant::now);
        loop {
            while batch.len() < self.shared.batch_size {
                match self.receiver.try_recv() {
                    Ok(span) => batch.push(span),
                    Err(_) => break,
                }
            }
            if batch.is_empty() {
                break;
            }
            if Instant::now() >= deadline {
                self.shared.count_shutdown(batch.len());
                batch.clear();
                continue;
            }
            self.send(std::mem::take(&mut batch)).await;
        }
        self.report_queue_full();
    }

    /// Warns about the spans that `finish` dropped on a full queue since the last look.
    fn report_queue_full(&mut self) {
        let full = self.shared.queue_full_pending.swap(0, Ordering::Relaxed);
        if full > 0 {
            self.warner.note(full, "queue full");
        }
    }

    fn fail(&mut self, spans: usize, cause: &str) {
        self.shared.count_export_failed(spans);
        self.warner.note(spans as u64, cause);
    }

    /// Encodes and sends one batch with at most [`MAX_ATTEMPTS`] attempts; after the stop, an
    /// attempt in flight is awaited until the deadline and no further attempt starts, except
    /// one final attempt for a batch that was waiting in backoff.
    async fn send(&mut self, batch: Vec<FinishedSpan>) {
        let spans = batch.len();
        let body = match encode_batch(&self.shared.service_name, &batch) {
            Ok(body) => body,
            Err(_) => {
                self.fail(spans, "the batch could not be encoded");
                return;
            }
        };
        drop(batch);
        let mut attempt = 0;
        loop {
            attempt += 1;
            let mut task = tokio::spawn(attempt_once(self.shared.clone(), body.clone()));
            let joined = match self.deadline {
                Some(deadline) => timeout_at(deadline, &mut task).await,
                None => match either(&mut task, stopped(&mut self.stop)).await {
                    Either::First(joined) => Ok(joined),
                    Either::Second(deadline) => {
                        self.deadline = Some(deadline);
                        timeout_at(deadline, &mut task).await
                    }
                },
            };
            let Ok(joined) = joined else {
                task.abort();
                self.shared.count_shutdown(spans);
                return;
            };
            let (outcome, cause) = match joined {
                Ok(Ok(result)) => (classify(&result), cause_of(&result)),
                Ok(Err(_elapsed)) => (Outcome::Retry, HttpClientError::Timeout.to_string()),
                Err(error) if error.is_panic() => (Outcome::Drop, "panic".to_owned()),
                Err(_) => (Outcome::Drop, "the export task was cancelled".to_owned()),
            };
            match outcome {
                Outcome::Success => return,
                Outcome::Drop => return self.fail(spans, &cause),
                Outcome::Retry if attempt >= MAX_ATTEMPTS || self.deadline.is_some() => {
                    return self.fail(spans, &cause);
                }
                Outcome::Retry => {
                    let wait = sleep(BACKOFF[attempt - 1]);
                    if let Either::Second(deadline) = either(wait, stopped(&mut self.stop)).await {
                        // A stop cancels the backoff; the batch gets one final attempt.
                        self.deadline = Some(deadline);
                    }
                }
            }
        }
    }
}

/// One export attempt, cut at the timeout. It runs in its own task.
async fn attempt_once(
    shared: Arc<Shared>,
    body: Vec<u8>,
) -> Result<Result<Response, HttpClientError>, tokio::time::error::Elapsed> {
    let mut request = Request::post(shared.url.clone())
        .header("content-type", "application/json")
        .timeout(shared.timeout);
    for (name, value) in &shared.headers {
        request = request.header(name, value.expose());
    }
    let request = request.body(Body::Bytes(body));
    timeout(shared.timeout, shared.client.execute(request)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(code: u16) -> Result<Response, HttpClientError> {
        Ok(Response::new(
            http::StatusCode::from_u16(code).unwrap(),
            http::HeaderMap::new(),
            Vec::new(),
        ))
    }

    #[test]
    fn classification_table() {
        for code in [200, 204, 299] {
            assert_eq!(classify(&status(code)), Outcome::Success, "{code}");
        }
        for code in [300, 302, 400, 401, 404, 413] {
            assert_eq!(classify(&status(code)), Outcome::Drop, "{code}");
        }
        for code in [429, 500, 503, 599] {
            assert_eq!(classify(&status(code)), Outcome::Retry, "{code}");
        }
        for error in [
            HttpClientError::Timeout,
            HttpClientError::Network,
            HttpClientError::Connect,
        ] {
            assert_eq!(classify(&Err(error.clone())), Outcome::Retry, "{error:?}");
        }
        for error in [
            HttpClientError::TooLarge,
            HttpClientError::Build,
            HttpClientError::Decode,
            HttpClientError::InvalidRequest,
            HttpClientError::BadStatus(http::StatusCode::SERVICE_UNAVAILABLE),
        ] {
            assert_eq!(classify(&Err(error.clone())), Outcome::Drop, "{error:?}");
        }
    }

    #[test]
    fn backoff_is_one_then_two_seconds() {
        assert_eq!(MAX_ATTEMPTS, 3);
        assert_eq!(BACKOFF, [Duration::from_secs(1), Duration::from_secs(2)]);
        assert_eq!(BACKOFF.len(), MAX_ATTEMPTS - 1);
        assert_eq!(WARN_INTERVAL, Duration::from_secs(60));
    }

    #[test]
    fn the_cause_names_the_status_or_the_error_text() {
        assert_eq!(cause_of(&status(503)), "status 503");
        assert_eq!(
            cause_of(&Err(HttpClientError::Network)),
            HttpClientError::Network.to_string()
        );
    }
}
