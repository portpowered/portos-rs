//! Revision checks and scheduling edits for durable entries.
use super::{Armed, Cron, CronError, EntryView, Kind, Scope, Store, WakeId};
use jiff::Timestamp;

impl<S: Store> Cron<S> {
    /// Change the next occurrence or prompt, preserving a recurring entry's cadence.
    /// The caller supplies a deadline clamped to its current clock for an immediate fire.
    ///
    /// # Errors
    /// The entry is unavailable, its revision changed, or the deadline or write failed.
    pub fn reschedule(
        &mut self,
        id: &WakeId,
        expected_revision: u64,
        due: Option<Timestamp>,
        prompt: Option<String>,
    ) -> Result<EntryView, CronError> {
        self.check_loaded()?;
        let mut snapshot = self.snapshot.clone();
        let armed = snapshot.entries.get_mut(&id.0).ok_or(CronError::Unavailable)?;
        armed.check_reminder_revision(expected_revision)?;
        if let Some(due) = due {
            armed.reschedule(due)?;
        }
        if let Some(prompt) = prompt {
            armed.entry.prompt = prompt;
        }
        armed.bump_revision()?;
        let view = EntryView::from((&id.0, &*armed));
        self.commit(snapshot, true)?;
        Ok(view)
    }
}

impl Armed {
    pub(super) fn check_reminder_revision(&self, expected: u64) -> Result<(), CronError> {
        if self.entry.scope != Scope::Durable {
            return Err(CronError::Unavailable);
        }
        if self.revision != expected {
            return Err(CronError::Stale);
        }
        Ok(())
    }

    pub(super) fn bump_revision(&mut self) -> Result<(), CronError> {
        if self.entry.scope == Scope::Durable {
            self.revision = self.revision.checked_add(1).ok_or(CronError::Store)?;
        }
        Ok(())
    }

    pub(super) fn reschedule(&mut self, due: Timestamp) -> Result<(), CronError> {
        match &mut self.entry.kind {
            Kind::At(at) => *at = due,
            Kind::Cron { until, .. } | Kind::Every { until, .. } => {
                if until.is_some_and(|until| due > until) {
                    return Err(CronError::InPast);
                }
            }
            Kind::Watch(_) => return Err(CronError::Unavailable),
        }
        self.next = due;
        Ok(())
    }
}
