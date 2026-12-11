//! Claimed delivery: a due occurrence stays durable while its owner tries to
//! deliver it, then settles as delivered, retried or abandoned.
//!
//! A claim is committed before the occurrence is released, and an in-flight
//! entry is never due. A snapshot reloaded with a claim still in flight makes
//! that occurrence due again once, as its next attempt, under the restart
//! lateness rules of [`Cron::load`].
use super::{Armed, Cron, CronError, Due, Fire, Missed, Scope, Store, WakeId, entry::Claim};
use jiff::Timestamp;

/// A due occurrence held in flight under its entry's id until it is settled.
pub struct Claimed {
    pub due: Due,
    /// 1 for the first delivery attempt, then one more for each retry.
    pub attempt: u32,
}

impl<S: Store> Cron<S> {
    /// Claim the earliest due entry and commit it as in flight; the entry keeps
    /// its id and stays durable until it is settled. Misses classified after a
    /// restart are settled and reported as [`Cron::try_take_due`] does.
    /// # Errors
    /// The store could not be loaded or a failed write left every entry as it was.
    pub fn try_claim_due(&mut self, now: Timestamp) -> Result<(Option<Claimed>, Vec<Missed>), CronError> {
        self.check_loaded()?;
        if self.next_due().is_none_or(|next| next > now) {
            return Ok((None, Vec::new()));
        }
        let mut snapshot = self.snapshot.clone();
        let (_, missed, mut durable) = self.sweep(&mut snapshot, now, true)?;
        let pick = snapshot
            .entries
            .iter()
            .filter_map(|(id, armed)| match self.fire(armed, now) {
                Some(Fire::Due(fired_at)) => Some((armed.next, id.clone(), fired_at)),
                _ => None,
            })
            .min();
        let mut claimed = None;
        if let Some((_, id, fired_at)) = pick
            && let Some(armed) = snapshot.entries.get_mut(&id)
        {
            armed.coalesce_loop(now);
            let attempt = armed.claim.map_or(1, |claim| claim.attempt);
            armed.claim = Some(Claim {
                attempt,
                since: Some(now),
            });
            durable |= armed.entry.scope == Scope::Durable;
            claimed = Some(Claimed {
                due: Due::from_armed(WakeId(id), armed, fired_at),
                attempt,
            });
        }
        self.commit(snapshot, durable)?;
        let recovering =
            |armed: &Armed| armed.in_flight().is_none() && self.recovery_at.is_some_and(|at| armed.next <= at);
        if !self.snapshot.entries.values().any(recovering) {
            self.recovery_at = None;
        }
        Ok((claimed, missed))
    }

    /// Settle a claim as delivered: a one-shot is removed and a repeating entry
    /// advances from its claim, as [`Cron::try_take_due`] would have.
    /// # Errors
    /// The store could not be loaded or a failed write left the claim in flight.
    pub fn settle_delivered(&mut self, id: &WakeId) -> Result<bool, CronError> {
        self.settle_claim(id, |armed, since| {
            armed.claim = None;
            Ok(armed.advance(armed.advance_base(since), true))
        })
    }

    /// Release a claim and re-arm the same id at `at` as its next attempt.
    /// # Errors
    /// The store could not be loaded, `at` is past a repeating entry's end, or a
    /// failed write left the claim in flight.
    pub fn retry_claim(&mut self, id: &WakeId, at: Timestamp) -> Result<bool, CronError> {
        self.settle_claim(id, |armed, _| {
            let attempt = armed.claim.map_or(1, |claim| claim.attempt).saturating_add(1);
            armed.reschedule(at)?;
            armed.claim = Some(Claim { attempt, since: None });
            Ok(true)
        })
    }

    /// Settle a claim by removing its entry.
    /// # Errors
    /// The store could not be loaded or a failed write left the claim in flight.
    pub fn abandon_claim(&mut self, id: &WakeId) -> Result<bool, CronError> {
        self.settle_claim(id, |_, _| Ok(false))
    }

    /// Apply `settle` to an in-flight entry, which keeps it when it returns true.
    /// Return whether `id` was in flight.
    fn settle_claim(
        &mut self,
        id: &WakeId,
        settle: impl FnOnce(&mut Armed, Timestamp) -> Result<bool, CronError>,
    ) -> Result<bool, CronError> {
        self.check_loaded()?;
        let mut snapshot = self.snapshot.clone();
        let Some(armed) = snapshot.entries.get_mut(&id.0) else {
            return Ok(false);
        };
        let Some(since) = armed.in_flight() else {
            return Ok(false);
        };
        let durable = armed.entry.scope == Scope::Durable;
        let before = armed.next;
        if !settle(armed, since)? {
            snapshot.entries.remove(&id.0);
        } else if armed.next != before {
            armed.bump_revision()?;
        }
        self.commit(snapshot, durable)?;
        Ok(true)
    }
}
