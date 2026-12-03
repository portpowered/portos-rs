use std::time::Duration;

/// Consecutive failures of one retried step. A failure is recorded the first
/// time, when its reason changes, and on every power-of-two repeat.
#[derive(Default)]
pub struct Attempts {
    pub count: u32,
    reason: Option<&'static str>,
}

impl Attempts {
    /// Count one failure; `Some(attempt)` when it should be recorded.
    pub fn failed(&mut self, reason: &'static str) -> Option<u32> {
        self.count = self.count.saturating_add(1);
        let changed = self.reason.replace(reason) != Some(reason);
        (changed || self.count.is_power_of_two()).then_some(self.count)
    }

    /// 1 s doubling to 60 s.
    #[must_use]
    pub fn backoff(&self) -> Duration {
        let exponent = self.count.saturating_sub(1).min(6);
        Duration::from_secs(1_u64 << exponent).min(Duration::from_secs(60))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_are_recorded_on_change_and_powers_of_two_and_back_off_to_a_minute() {
        let mut attempts = Attempts::default();
        let recorded: Vec<_> = (0..9).map(|_| attempts.failed("timeout")).collect();
        assert_eq!(
            recorded,
            [Some(1), Some(2), None, Some(4), None, None, None, Some(8), None]
        );
        assert_eq!(attempts.failed("tls"), Some(10));
        assert_eq!(attempts.backoff(), Duration::from_secs(60));
        let mut first = Attempts::default();
        first.failed("timeout");
        assert_eq!(first.backoff(), Duration::from_secs(1));
    }
}
