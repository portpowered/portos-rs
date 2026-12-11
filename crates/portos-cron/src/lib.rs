//! Timers, schedules, loops and watches, and their durable snapshot.
//!
//! [`Cron`] keeps the armed entries and settles the due ones; the owner
//! supplies the wall clock at each operation and a [`Store`] for the durable
//! entries. It runs no task and reads no clock: the harness polls
//! [`Cron::next_due`], posts each [`Due`] into its loop, and projects the
//! deadline into the `portos-timers` reducer. An owner whose delivery can fail
//! claims each due entry instead ([`Cron::try_claim_due`]) and settles the claim
//! once it knows the outcome, so a durable occurrence survives a failed delivery.
//!
//! Ported from Echo's `echo-svc-cron` (portos-echo e96d9776). The snapshot
//! format is unchanged, so a store Echo wrote loads here and the other way round.
mod claim;
mod cron_expr;
mod entry;
pub mod presence;
mod reminders;
mod store;
mod watch;

pub use claim::Claimed;
pub use cron_expr::CronExpr;
pub use entry::{Arm, ArmedBy, Due, Entry, EntryEdit, EntryView, Kind, Missed, Scope};
pub use portos_timers::WakeId;
pub use store::{Store, StoreError};
pub use watch::{FileChange, PortosTarget, WatchSpec};

use entry::Armed;
use jiff::Timestamp;
use std::{collections::BTreeMap, time::Duration};

#[derive(Clone, Copy)]
pub struct Limits {
    pub max_durable: u32,
    pub max_session: u32,
    pub min_period: Duration,
    pub missed_grace: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_durable: 32,
            max_session: 8,
            min_period: Duration::from_secs(5),
            missed_grace: Duration::from_secs(300),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CronError {
    TooMany,
    PeriodTooShort,
    InPast,
    BadExpr(String),
    BadZone,
    Unavailable,
    Stale,
    Store,
}

/// How a due entry settles: missed after a late restart, or due with its fire time.
enum Fire {
    Missed(Duration),
    Due(Timestamp),
}

#[derive(Clone, Default)]
struct Snapshot {
    next_id: u64,
    entries: BTreeMap<String, Armed>,
}

pub struct Cron<S> {
    store: S,
    limits: Limits,
    snapshot: Snapshot,
    loaded: bool,
    recovery_at: Option<Timestamp>,
}

impl<S: Store> Cron<S> {
    /// Restore durable entries and classify overdue occurrences at the supplied clock.
    /// Fires within grace remain armed until the due poll commits their delivery.
    #[must_use]
    pub fn load(store: S, limits: Limits, now: Timestamp) -> (Self, Vec<Missed>) {
        let snapshot = Self::read_snapshot(&store);
        let mut cron = Self {
            store,
            limits,
            loaded: snapshot.is_ok(),
            snapshot: snapshot.unwrap_or_default(),
            recovery_at: Some(now),
        };
        let (_, missed) = cron.settle(now, true).unwrap_or_default();
        (cron, missed)
    }

    fn read_snapshot(store: &S) -> Result<Snapshot, CronError> {
        let bytes = store.read().map_err(|_| CronError::Store)?;
        bytes
            .map(|bytes| store::decode(&bytes))
            .transpose()
            .map(Option::unwrap_or_default)
    }

    /// # Errors
    /// The published store was unreadable or invalid at load time.
    pub fn check_loaded(&self) -> Result<(), CronError> {
        if self.loaded { Ok(()) } else { Err(CronError::Store) }
    }

    /// # Errors
    /// The scope is full, the deadline or period is invalid, or the store rejected the write.
    pub fn arm(&mut self, entry: Entry, now: Timestamp) -> Result<WakeId, CronError> {
        self.arm_with(
            entry,
            now,
            Arm {
                at: now,
                by: ArmedBy::Runner,
                speak: true,
            },
        )
        .map(|(id, _)| id)
    }

    /// # Errors
    /// The scope is full, the deadline or period is invalid, or the store rejected the write.
    pub fn arm_with(&mut self, entry: Entry, now: Timestamp, arm: Arm) -> Result<(WakeId, Timestamp), CronError> {
        self.check_loaded()?;
        let next = entry.kind.next_after(now, self.limits.min_period)?;
        self.arm_at(entry, next, arm)
    }

    fn arm_at(&mut self, entry: Entry, next: Timestamp, arm: Arm) -> Result<(WakeId, Timestamp), CronError> {
        let scope = entry.scope;
        let limit = match scope {
            Scope::Durable => self.limits.max_durable,
            Scope::Session => self.limits.max_session,
        };
        if self
            .snapshot
            .entries
            .values()
            .filter(|armed| armed.entry.scope == scope)
            .count()
            >= limit as usize
        {
            return Err(CronError::TooMany);
        }
        let mut snapshot = self.snapshot.clone();
        snapshot.next_id = snapshot.next_id.checked_add(1).ok_or(CronError::Store)?;
        let id = format!("w_{}", snapshot.next_id);
        snapshot.entries.insert(
            id.clone(),
            Armed {
                entry,
                arm,
                next,
                fires: 0,
                revision: 1,
                claim: None,
            },
        );
        self.commit(snapshot, scope == Scope::Durable)?;
        Ok((WakeId(id), next))
    }

    /// # Errors
    /// A failed write preserves both the previous entry and its deadline.
    pub fn update(&mut self, id: &WakeId, edit: EntryEdit) -> Result<bool, CronError> {
        self.check_loaded()?;
        let mut snapshot = self.snapshot.clone();
        let Some(armed) = snapshot.entries.get_mut(&id.0) else {
            return Ok(false);
        };
        if let Some(prompt) = edit.prompt {
            armed.entry.prompt = prompt;
        }
        if let Some(params) = edit.params {
            armed.entry.params = Some(params);
        }
        if let Some(label) = edit.label {
            armed.entry.label = Some(label);
        }
        armed.bump_revision()?;
        let durable = armed.entry.scope == Scope::Durable;
        self.commit(snapshot, durable)?;
        Ok(true)
    }

    /// Return whether the entry was removed. A failed write leaves it armed.
    pub fn cancel(&mut self, id: &WakeId) -> bool {
        self.try_cancel(id, None).unwrap_or(false)
    }

    /// # Errors
    /// The store could not be loaded, the checked target is not a durable entry at
    /// the given revision, or a failed write left the entry armed.
    pub fn try_cancel(&mut self, id: &WakeId, expected_revision: Option<u64>) -> Result<bool, CronError> {
        self.check_loaded()?;
        let mut snapshot = self.snapshot.clone();
        let Some(armed) = snapshot.entries.remove(&id.0) else {
            return Ok(false);
        };
        if let Some(expected) = expected_revision {
            armed.check_reminder_revision(expected)?;
        }
        self.commit(snapshot, armed.entry.scope == Scope::Durable)?;
        Ok(true)
    }

    #[must_use]
    pub fn list(&self) -> Vec<EntryView> {
        let mut entries: Vec<_> = self.snapshot.entries.iter().map(EntryView::from).collect();
        entries.sort_by_key(|entry| entry.next);
        entries
    }

    pub fn cancel_session(&mut self) -> u32 {
        let before = self.snapshot.entries.len();
        self.snapshot
            .entries
            .retain(|_, armed| armed.entry.scope == Scope::Durable);
        u32::try_from(before - self.snapshot.entries.len()).unwrap_or(u32::MAX)
    }

    /// Retire a session loop on an external condition and return its final
    /// tick using the current entry, including any edits since arming.
    pub fn finish_loop(&mut self, id: &WakeId, now: Timestamp) -> Option<Due> {
        let armed = self.snapshot.entries.get(&id.0)?;
        if armed.entry.scope != Scope::Session || !matches!(armed.entry.kind, Kind::Every { .. }) {
            return None;
        }
        let mut armed = self.snapshot.entries.remove(&id.0)?;
        armed.coalesce_loop(now);
        let mut due = Due::from_armed(id.clone(), &armed, now);
        due.last_tick = true;
        Some(due)
    }

    #[must_use]
    pub fn next_due(&self) -> Option<Timestamp> {
        self.snapshot
            .entries
            .values()
            .filter(|armed| armed.in_flight().is_none())
            .map(|armed| armed.next)
            .min()
    }

    /// Settle due entries before releasing their prompts to the caller.
    /// A failed write preserves the previous deadlines for retry.
    pub fn take_due(&mut self, now: Timestamp) -> Vec<Due> {
        self.try_take_due(now).unwrap_or_default().0
    }

    /// Poll due entries and report any misses classified after a retry of
    /// restart recovery.
    /// # Errors
    /// The store could not be loaded or a failed write preserved the previous deadlines.
    pub fn try_take_due(&mut self, now: Timestamp) -> Result<(Vec<Due>, Vec<Missed>), CronError> {
        self.check_loaded()?;
        let result = self.settle(now, false)?;
        self.recovery_at = None;
        Ok(result)
    }

    fn settle(&mut self, now: Timestamp, misses_only: bool) -> Result<(Vec<Due>, Vec<Missed>), CronError> {
        if self.next_due().is_none_or(|next| next > now) {
            return Ok((Vec::new(), Vec::new()));
        }
        let mut snapshot = self.snapshot.clone();
        let (due, missed, changed_durable) = self.sweep(&mut snapshot, now, misses_only)?;
        self.commit(snapshot, changed_durable)?;
        Ok((due, missed))
    }

    /// Fire or miss every due entry of `snapshot`, or only the misses, and
    /// report whether a durable entry changed.
    fn sweep(
        &self,
        snapshot: &mut Snapshot,
        now: Timestamp,
        misses_only: bool,
    ) -> Result<(Vec<Due>, Vec<Missed>, bool), CronError> {
        let mut due = Vec::new();
        let mut missed = Vec::new();
        let mut changed_durable = false;
        snapshot.entries.retain(|id, armed| {
            let Some(fire) = self.fire(armed, now) else {
                return true;
            };
            if misses_only && matches!(fire, Fire::Due(_)) {
                return true;
            }
            changed_durable |= armed.entry.scope == Scope::Durable;
            let id = WakeId(id.clone());
            let fired = match fire {
                Fire::Missed(late) => {
                    missed.push(Missed {
                        id,
                        kind: armed.entry.kind.name(),
                        late_seconds: late.as_secs(),
                    });
                    false
                }
                Fire::Due(fired_at) => {
                    armed.coalesce_loop(now);
                    due.push(Due::from_armed(id, armed, fired_at));
                    true
                }
            };
            armed.advance(armed.advance_base(now), fired)
        });
        due.sort_by_key(|due| due.at);
        if changed_durable {
            for (id, armed) in &mut snapshot.entries {
                if self
                    .snapshot
                    .entries
                    .get(id)
                    .is_some_and(|before| before.next != armed.next)
                {
                    armed.bump_revision()?;
                }
            }
        }
        Ok((due, missed, changed_durable))
    }

    /// Classify a due entry under the restart lateness rules; `None` while it
    /// is not yet due or is claimed.
    fn fire(&self, armed: &Armed, now: Timestamp) -> Option<Fire> {
        if now < armed.next || armed.in_flight().is_some() {
            return None;
        }
        let durable = armed.entry.scope == Scope::Durable;
        let restarted_at = self.recovery_at.filter(|at| durable && *at >= armed.next);
        match restarted_at.map(|at| at.duration_since(armed.next).unsigned_abs()) {
            Some(late) if late >= self.limits.missed_grace => Some(Fire::Missed(late)),
            _ => Some(Fire::Due(restarted_at.unwrap_or(now))),
        }
    }

    fn commit(&mut self, snapshot: Snapshot, durable: bool) -> Result<(), CronError> {
        if durable {
            let bytes = store::encode(&snapshot)?;
            self.store.write(&bytes).map_err(|_| CronError::Store)?;
        }
        self.snapshot = snapshot;
        Ok(())
    }
}
