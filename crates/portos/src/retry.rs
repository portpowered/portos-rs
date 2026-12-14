//! When to retry, and how long to wait.
//!
//! Idempotent requests (GET, PUT, DELETE, and operations with an `Idempotency-Key`)
//! retry on connection failures, timeouts and the [`RetryPolicy::retryable_statuses`]
//! (429, 502, 503, 504). Other requests retry only when the server certainly did not act: a
//! connection that never opened, 429, or 503 with `Retry-After`. Waits back off
//! exponentially from [`RetryPolicy::base_delay`] (times [`RetryPolicy::multiplier`], at most
//! [`RetryPolicy::max_delay`], with jitter) and honour `Retry-After` (delta seconds) up to
//! [`RetryPolicy::max_retry_after`].
use crate::transport::{HttpResponse, TransportError, TransportErrorKind};
use rand_core::{OsRng, RngCore};
use std::{future::Future, pin::Pin, time::Duration};

/// The statuses retried by default.
pub const DEFAULT_RETRYABLE_STATUSES: &[u16] = &[429, 502, 503, 504];

/// Defaults: 3 attempts in all (`max_retries: 2`), 0.5 s first backoff doubling to at most
/// 8 s, jitter on, 429/502/503/504, `Retry-After` honoured up to 60 s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Retries after the first attempt; 0 turns retries off. Attempts in all = `max_retries + 1`.
    pub max_retries: u32,
    /// The first backoff.
    pub base_delay: Duration,
    /// The longest backoff.
    pub max_delay: Duration,
    /// A longer `Retry-After` ends the retries and returns the error.
    pub max_retry_after: Duration,
    /// Each backoff is the previous one times this.
    pub multiplier: u32,
    /// Waits a random time between half the backoff and the backoff ("equal jitter").
    pub jitter: bool,
    /// The response statuses worth retrying.
    pub retryable_statuses: &'static [u16],
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 2,
            base_delay: Duration::from_millis(500),
            max_delay: Duration::from_secs(8),
            max_retry_after: Duration::from_secs(60),
            multiplier: 2,
            jitter: true,
            retryable_statuses: DEFAULT_RETRYABLE_STATUSES,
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

    /// The default policy with `attempts` attempts in all (at least 1).
    #[must_use]
    pub fn with_max_attempts(attempts: u32) -> Self {
        Self {
            max_retries: attempts.saturating_sub(1),
            ..Self::default()
        }
    }

    /// Attempts in all, the first included.
    #[must_use]
    pub fn max_attempts(&self) -> u32 {
        self.max_retries.saturating_add(1)
    }

    fn backoff(&self, retry: u32) -> Duration {
        let full = self
            .base_delay
            .saturating_mul(self.multiplier.max(1).saturating_pow(retry))
            .min(self.max_delay);
        if !self.jitter {
            return full;
        }
        let fraction = f64::from(OsRng.next_u32()) / f64::from(u32::MAX);
        full / 2 + (full / 2).mul_f64(fraction)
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
        match outcome {
            Err(error) => (idempotent || error.kind == TransportErrorKind::Connect).then(|| self.backoff(retry)),
            Ok(response) => {
                let after = retry_after(response);
                let retryable = self.retryable_statuses.contains(&response.status)
                    && (idempotent || response.status == 429 || (response.status == 503 && after.is_some()));
                match after {
                    _ if !retryable => None,
                    Some(after) if after > self.max_retry_after => None,
                    Some(after) => Some(after),
                    None => Some(self.backoff(retry)),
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

    fn steady() -> RetryPolicy {
        RetryPolicy {
            jitter: false,
            max_retries: 3,
            ..RetryPolicy::default()
        }
    }

    #[test]
    fn defaults_follow_the_shared_sdk_spec() {
        let policy = RetryPolicy::default();
        assert_eq!(policy.max_attempts(), 3);
        assert_eq!(policy.base_delay, Duration::from_millis(500));
        assert_eq!(policy.max_delay, Duration::from_secs(8));
        assert_eq!(policy.multiplier, 2);
        assert!(policy.jitter);
        assert_eq!(policy.retryable_statuses, &[429, 502, 503, 504]);
        assert_eq!(RetryPolicy::with_max_attempts(5).max_retries, 4);
    }

    #[test]
    fn jitter_stays_between_half_and_the_full_backoff() {
        let policy = RetryPolicy::default();
        for _ in 0..20 {
            let wait = policy.delay(1, true, &status(503, None)).unwrap();
            assert!(
                wait >= Duration::from_millis(500) && wait <= Duration::from_secs(1),
                "{wait:?}"
            );
        }
    }

    #[test]
    fn idempotent_requests_back_off_on_server_overload() {
        let policy = steady();
        assert_eq!(
            policy.delay(0, true, &status(503, None)),
            Some(Duration::from_millis(500))
        );
        assert_eq!(policy.delay(2, true, &status(502, None)), Some(Duration::from_secs(2)));
        assert_eq!(policy.delay(3, true, &status(503, None)), None);
        let only_429 = RetryPolicy {
            retryable_statuses: &[429],
            ..steady()
        };
        assert_eq!(only_429.delay(0, true, &status(503, None)), None);
        assert_eq!(policy.delay(0, true, &status(500, None)), None);
        assert_eq!(policy.delay(0, true, &status(404, None)), None);
    }

    #[test]
    fn non_idempotent_requests_retry_only_when_the_server_did_not_act() {
        let policy = steady();
        assert_eq!(policy.delay(0, false, &status(503, None)), None);
        assert_eq!(
            policy.delay(0, false, &status(503, Some("2"))),
            Some(Duration::from_secs(2))
        );
        assert_eq!(
            policy.delay(0, false, &status(429, None)),
            Some(Duration::from_millis(500))
        );
        let timeout = Err(TransportError {
            kind: TransportErrorKind::Timeout,
            message: String::new(),
        });
        assert_eq!(policy.delay(0, false, &timeout), None);
        assert_eq!(policy.delay(0, true, &timeout), Some(Duration::from_millis(500)));
    }

    #[test]
    fn retry_after_wins_until_it_exceeds_the_cap() {
        let policy = steady();
        assert_eq!(
            policy.delay(0, true, &status(429, Some(" 7 "))),
            Some(Duration::from_secs(7))
        );
        assert_eq!(policy.delay(0, true, &status(429, Some("61"))), None);
        let dated = status(429, Some("Wed, 21 Oct 2015 07:28:00 GMT"));
        assert_eq!(policy.delay(1, true, &dated), Some(Duration::from_secs(1)));
    }
}
