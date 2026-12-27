//! The retry loop of the adapters: only a failed connection, 429 and 503 are repeated.

// The adapters do not call into this module yet.
#![cfg_attr(not(test), allow(dead_code))]

use std::collections::hash_map::RandomState;
use std::future::Future;
use std::hash::BuildHasher;
use std::time::Duration;

use crate::AiError;

/// The shortest wait, and the first one of the backoff.
const MIN_WAIT: Duration = Duration::from_millis(500);
/// The longest wait of the backoff.
const MAX_BACKOFF: Duration = Duration::from_secs(8);
/// The longest wait at all; a server that asks for more gets no further attempt.
const MAX_WAIT: Duration = Duration::from_secs(60);

/// The outcome of one attempt.
pub(crate) enum Attempt<T> {
    /// The call is over.
    Done(Result<T, AiError>),
    /// The call may be repeated; `error` is the result if it is not.
    Retry {
        error: AiError,
        /// The wait the server asked for.
        after: Option<Duration>,
    },
}

/// Runs `attempt` until it is done, at most `max_retries` times again. Between two attempts it
/// waits what the server asked for, or 500 ms doubling up to 8 s, never less than 500 ms, plus
/// up to a quarter of jitter and never more than 60 s.
pub(crate) async fn with_retries<T, F, Fut>(max_retries: u32, mut attempt: F) -> Result<T, AiError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Attempt<T>>,
{
    let mut backoff = MIN_WAIT;
    let mut retries = 0;
    loop {
        let (error, after) = match attempt().await {
            Attempt::Done(result) => return result,
            Attempt::Retry { error, after } => (error, after),
        };
        if retries >= max_retries || after.is_some_and(|after| after > MAX_WAIT) {
            return Err(error);
        }
        let wait = after.unwrap_or(backoff).max(MIN_WAIT);
        tokio::time::sleep((wait + jitter(wait)).min(MAX_WAIT)).await;
        backoff = (backoff * 2).min(MAX_BACKOFF);
        retries += 1;
    }
}

/// Up to a quarter of `wait`, so that callers that failed together do not return together.
/// The randomness is that of the keys of a new [`RandomState`].
fn jitter(wait: Duration) -> Duration {
    let random = RandomState::new().hash_one(0_u8);
    let quarter = (wait / 4).as_millis() as u64;
    Duration::from_millis(random % (quarter + 1))
}

/// The error of an HTTP status that is not a success, and whether the call may be repeated.
pub(crate) fn status_error(status: u16, retry_after: Option<Duration>) -> (AiError, bool) {
    match status {
        401 | 403 => (AiError::Authentication, false),
        408 => (AiError::Timeout, false),
        429 => (AiError::RateLimited { retry_after }, true),
        503 => (AiError::Unavailable, true),
        500..=599 => (AiError::Unavailable, false),
        _ => (AiError::InvalidRequest, false),
    }
}

/// The value of a `Retry-After` header in seconds. An HTTP date is not read. A number too large
/// for a `u64` gives [`Duration::MAX`].
pub(crate) fn parse_retry_after(value: &str) -> Option<Duration> {
    let value = value.trim();
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(value.parse().map_or(Duration::MAX, Duration::from_secs))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::time::Duration;

    use tokio::time::Instant;

    use super::{Attempt, parse_retry_after, status_error, with_retries};
    use crate::AiError;

    const fn secs(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    /// Runs attempts that fail with a retryable error `failures` times and then succeed.
    /// Returns the result, the number of attempts and the time that passed.
    async fn run(
        max_retries: u32,
        failures: u32,
        after: Option<Duration>,
    ) -> (Result<u32, AiError>, u32, Duration) {
        let calls = Cell::new(0);
        let start = Instant::now();
        let result = with_retries(max_retries, || {
            calls.set(calls.get() + 1);
            let call = calls.get();
            async move {
                if call > failures {
                    Attempt::Done(Ok(call))
                } else {
                    let error = AiError::RateLimited { retry_after: after };
                    Attempt::Retry { error, after }
                }
            }
        })
        .await;
        (result, calls.get(), start.elapsed())
    }

    #[tokio::test(start_paused = true)]
    async fn stops_after_max_retries() {
        let (result, calls, _) = run(2, u32::MAX, None).await;
        assert_eq!(result, Err(AiError::RateLimited { retry_after: None }));
        assert_eq!(calls, 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_finished_attempt_is_not_repeated() {
        let (result, calls, elapsed) = run(2, 0, None).await;
        assert_eq!((result, calls, elapsed), (Ok(1), 1, Duration::ZERO));
    }

    #[tokio::test(start_paused = true)]
    async fn backoff_doubles_up_to_eight_seconds() {
        // 0.5 + 1 + 2 + 4 + 8 + 8 = 23.5 s, plus at most a quarter of jitter.
        let (result, calls, elapsed) = run(6, 6, None).await;
        assert_eq!((result, calls), (Ok(7), 7));
        assert!(elapsed >= Duration::from_millis(23_500), "{elapsed:?}");
        assert!(elapsed <= Duration::from_millis(29_400), "{elapsed:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn honours_retry_after() {
        let (result, _, elapsed) = run(2, 1, Some(secs(3))).await;
        assert_eq!(result, Ok(2));
        assert!(elapsed >= secs(3), "{elapsed:?}");
        assert!(elapsed <= Duration::from_millis(3_760), "{elapsed:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn gives_up_when_retry_after_is_too_long() {
        let (result, calls, elapsed) = run(2, u32::MAX, Some(secs(3600))).await;
        let retry_after = Some(secs(3600));
        assert_eq!(result, Err(AiError::RateLimited { retry_after }));
        assert_eq!((calls, elapsed), (1, Duration::ZERO));
    }

    #[tokio::test(start_paused = true)]
    async fn never_sleeps_longer_than_a_minute() {
        let (result, _, elapsed) = run(1, 1, Some(secs(60))).await;
        assert_eq!(result, Ok(2));
        assert!(elapsed >= secs(60), "{elapsed:?}");
        assert!(elapsed <= Duration::from_millis(60_010), "{elapsed:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn retry_after_zero_still_waits() {
        let (result, _, elapsed) = run(2, 1, Some(Duration::ZERO)).await;
        assert_eq!(result, Ok(2));
        assert!(elapsed >= Duration::from_millis(500), "{elapsed:?}");
    }

    #[test]
    fn retry_after_reads_seconds() {
        assert_eq!(parse_retry_after("7"), Some(secs(7)));
        assert_eq!(parse_retry_after(" 0 "), Some(Duration::ZERO));
    }

    #[test]
    fn retry_after_overflow_is_above_the_cap() {
        let huge = "9".repeat(40);
        assert_eq!(parse_retry_after(&huge), Some(Duration::MAX));
    }

    #[test]
    fn retry_after_ignores_dates_and_negatives() {
        for value in [
            "Wed, 21 Oct 2026 07:28:00 GMT",
            "-1",
            "+1",
            "1e9",
            "1.5",
            "",
        ] {
            assert_eq!(parse_retry_after(value), None, "{value}");
        }
    }

    #[test]
    fn status_mapping() {
        let after = Some(secs(5));
        let cases = [
            (400, AiError::InvalidRequest, false),
            (401, AiError::Authentication, false),
            (403, AiError::Authentication, false),
            (404, AiError::InvalidRequest, false),
            (408, AiError::Timeout, false),
            (429, AiError::RateLimited { retry_after: after }, true),
            (500, AiError::Unavailable, false),
            (502, AiError::Unavailable, false),
            (503, AiError::Unavailable, true),
            (529, AiError::Unavailable, false),
            (302, AiError::InvalidRequest, false),
        ];
        for (status, error, retry) in cases {
            assert_eq!(status_error(status, after), (error, retry), "{status}");
        }
    }
}
