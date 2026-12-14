//! Client-side throttling: at most N requests in flight, and an optional token bucket.
use crate::{retry::Sleeper, secret::Clock};
use std::{
    sync::{Mutex, PoisonError},
    time::{Duration, SystemTime},
};
use tokio::sync::{Semaphore, SemaphorePermit};

/// Limits the client's own request rate. Off by default.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Throttle {
    /// At most this many requests in flight at once.
    pub max_concurrent: Option<usize>,
    /// At most this many requests per second on average (a token bucket).
    pub requests_per_second: Option<f64>,
    /// How many requests may go at once after a quiet spell (at least 1).
    pub burst: u32,
}

impl Throttle {
    /// At most `n` requests in flight.
    #[must_use]
    pub fn max_concurrent(n: usize) -> Self {
        Self {
            max_concurrent: Some(n),
            ..Self::default()
        }
    }

    /// Adds a token bucket of `rate` requests per second and bursts of `burst`.
    #[must_use]
    pub fn per_second(self, rate: f64, burst: u32) -> Self {
        Self {
            requests_per_second: Some(rate),
            burst,
            ..self
        }
    }
}

pub(crate) struct Limiter {
    semaphore: Option<Semaphore>,
    bucket: Option<Mutex<Bucket>>,
}

struct Bucket {
    rate: f64,
    capacity: f64,
    tokens: f64,
    last: Option<SystemTime>,
}

impl Limiter {
    pub(crate) fn new(throttle: Throttle) -> Self {
        Self {
            semaphore: throttle.max_concurrent.map(|n| Semaphore::new(n.max(1))),
            bucket: throttle.requests_per_second.filter(|rate| *rate > 0.0).map(|rate| {
                let capacity = f64::from(throttle.burst.max(1));
                Mutex::new(Bucket {
                    rate,
                    capacity,
                    tokens: capacity,
                    last: None,
                })
            }),
        }
    }

    /// Waits for a slot; hold the permit until the response arrives.
    pub(crate) async fn acquire(&self, clock: &dyn Clock, sleeper: &dyn Sleeper) -> Option<SemaphorePermit<'_>> {
        if let Some(bucket) = &self.bucket {
            while let Some(wait) = take(bucket, clock.now()) {
                sleeper.sleep(wait).await;
            }
        }
        match &self.semaphore {
            Some(semaphore) => semaphore.acquire().await.ok(),
            None => None,
        }
    }
}

/// Takes a token, or says how long until one is due.
fn take(bucket: &Mutex<Bucket>, now: SystemTime) -> Option<Duration> {
    let mut bucket = bucket.lock().unwrap_or_else(PoisonError::into_inner);
    let elapsed = bucket
        .last
        .and_then(|last| now.duration_since(last).ok())
        .unwrap_or_default();
    bucket.tokens = (bucket.tokens + elapsed.as_secs_f64() * bucket.rate).min(bucket.capacity);
    bucket.last = Some(now);
    if bucket.tokens >= 1.0 {
        bucket.tokens -= 1.0;
        None
    } else {
        Some(Duration::from_secs_f64((1.0 - bucket.tokens) / bucket.rate))
    }
}
