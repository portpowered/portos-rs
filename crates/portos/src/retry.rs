//! When to retry, and how long to wait.
//!
//! Idempotent requests (GET, PUT, DELETE, and operations with an `Idempotency-Key`)
//! retry on connection failures, timeouts, 429, 502, 503 and 504. Other requests retry
//! only when the server certainly did not act: a connection that never opened, 429, or
//! 503 with `Retry-After`. Waits back off exponentially from [`RetryPolicy::base_delay`]
//! and honour `Retry-After` (delta seconds) up to [`RetryPolicy::max_retry_after`].
use crate::transport::{HttpResponse, TransportError, TransportErrorKind};
use std::{future::Future, pin::Pin, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Retries after the first attempt; 0 turns retries off.
    pub max_retries: u32,
    pub base_delay: Duration,
    pub max_delay: Duration,
    /// A longer `Retry-After` ends the retries and returns the error.
    pub max_retry_after: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            base_delay: Duration::from_millis(250),
            max_delay: Duration::from_secs(8),
            max_retry_after: Duration::from_secs(60),
        }
    }
}

impl RetryPolicy {
    #[must_use]
    pub fn none() -> Self {
        Self {
            max_retries: 0,
            ..Self::default()
        }
    }

    /// The wait before retry number `retry` (0-based), or `None` to stop.
    pub(crate) fn delay(
        &self,
        retry: u32,
        idempotent: bool,
        outcome: &Result<HttpResponse, TransportError>,
    ) -> Option<Duration> {
        if retry >= self.max_retries {
            return None;
        }
        let backoff = self
            .base_delay
            .saturating_mul(2u32.saturating_pow(retry))
            .min(self.max_delay);
        match outcome {
            Err(error) => (idempotent || error.kind == TransportErrorKind::Connect).then_some(backoff),
            Ok(response) => {
                let after = retry_after(response);
                let retryable = match response.status {
                    429 => true,
                    503 => idempotent || after.is_some(),
                    502 | 504 => idempotent,
                    _ => false,
                };
                match after {
                    _ if !retryable => None,
                    Some(after) if after > self.max_retry_after => None,
                    Some(after) => Some(after),
                    None => Some(backoff),
                }
            }
        }
    }
}

/// `Retry-After` in delta seconds. An HTTP date is ignored (the backoff applies).
pub(crate) fn retry_after(response: &HttpResponse) -> Option<Duration> {
    response
        .header("retry-after")
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
}

pub type SleepFuture<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

/// Waits between retries. Tests pass a sleeper that records instead of waiting.
pub trait Sleeper: Send + Sync {
    fn sleep(&self, duration: Duration) -> SleepFuture<'_>;
}

/// Sleeps on the tokio timer.
#[derive(Clone, Copy, Debug, Default)]
pub struct TokioSleeper;

impl Sleeper for TokioSleeper {
    fn sleep(&self, duration: Duration) -> SleepFuture<'_> {
        Box::pin(tokio::time::sleep(duration))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::unnecessary_wraps, reason = "the shape `delay` takes")]
    fn status(status: u16, retry_after: Option<&str>) -> Result<HttpResponse, TransportError> {
        let headers = retry_after.map_or_else(Vec::new, |value| vec![("Retry-After".to_owned(), value.to_owned())]);
        Ok(HttpResponse {
            status,
            headers,
            body: Vec::new(),
        })
    }

    #[test]
    fn idempotent_requests_back_off_on_server_overload() {
        let policy = RetryPolicy::default();
        assert_eq!(
            policy.delay(0, true, &status(503, None)),
            Some(Duration::from_millis(250))
        );
        assert_eq!(policy.delay(2, true, &status(502, None)), Some(Duration::from_secs(1)));
        assert_eq!(policy.delay(3, true, &status(503, None)), None);
        assert_eq!(policy.delay(0, true, &status(500, None)), None);
        assert_eq!(policy.delay(0, true, &status(404, None)), None);
    }

    #[test]
    fn non_idempotent_requests_retry_only_when_the_server_did_not_act() {
        let policy = RetryPolicy::default();
        assert_eq!(policy.delay(0, false, &status(503, None)), None);
        assert_eq!(
            policy.delay(0, false, &status(503, Some("2"))),
            Some(Duration::from_secs(2))
        );
        assert_eq!(
            policy.delay(0, false, &status(429, None)),
            Some(Duration::from_millis(250))
        );
        let timeout = Err(TransportError {
            kind: TransportErrorKind::Timeout,
            message: String::new(),
        });
        assert_eq!(policy.delay(0, false, &timeout), None);
        assert_eq!(policy.delay(0, true, &timeout), Some(Duration::from_millis(250)));
    }

    #[test]
    fn retry_after_wins_until_it_exceeds_the_cap() {
        let policy = RetryPolicy::default();
        assert_eq!(
            policy.delay(0, true, &status(429, Some(" 7 "))),
            Some(Duration::from_secs(7))
        );
        assert_eq!(policy.delay(0, true, &status(429, Some("61"))), None);
        let dated = status(429, Some("Wed, 21 Oct 2015 07:28:00 GMT"));
        assert_eq!(policy.delay(1, true, &dated), Some(Duration::from_millis(500)));
    }
}
