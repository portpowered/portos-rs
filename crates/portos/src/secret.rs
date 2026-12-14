//! [`Secret`], which keeps credentials out of logs, and the [`Clock`] the token cache reads.
use std::time::SystemTime;

/// A value that is only ever exposed by borrowing; it has no `Debug`, `Display` or `Serialize`.
#[derive(Clone, serde::Deserialize)]
#[serde(transparent)]
pub struct Secret<T>(T);

impl<T> Secret<T> {
    pub fn new(value: T) -> Self {
        Self(value)
    }

    pub fn expose(&self) -> &T {
        &self.0
    }
}

/// Wall time behind one seam, so tests own time.
pub trait Clock: Send + Sync {
    fn now(&self) -> SystemTime;
}

/// The host's wall time.
pub struct SystemClock;

impl Clock for SystemClock {
    #[allow(clippy::disallowed_methods, reason = "Host clock implementation")]
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// A clock that stays at one time.
pub struct PausedClock(pub SystemTime);

impl Clock for PausedClock {
    fn now(&self) -> SystemTime {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn secret_deserializes_transparently_and_exposes_by_borrow() {
        let secret: Secret<String> = serde_json::from_str("\"synthetic-value\"").unwrap();
        assert_eq!(secret.expose(), "synthetic-value");
    }

    #[test]
    fn paused_clock_stays_put() {
        let at = UNIX_EPOCH + Duration::from_secs(5);
        assert_eq!(PausedClock(at).now(), at);
    }
}
