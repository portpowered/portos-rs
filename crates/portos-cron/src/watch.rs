use super::{Arm, Cron, CronError, Due, Entry, Kind, Scope, Store, WakeId};
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::Value;
use std::{path::PathBuf, time::Duration};

use super::presence::PresenceState;

#[derive(Clone)]
pub enum WatchSpec {
    File { path: PathBuf, on: FileChange },
    CloudTask { task_id: String },
    Portos { route: String, target: PortosTarget },
    Presence { state: PresenceState, min_absent: Duration },
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileChange {
    Created,
    Modified,
    Removed,
}

#[derive(Clone)]
pub enum PortosTarget {
    Attribute { name: String, equals: Option<Value> },
    Event { name: String },
}

impl<S: Store> Cron<S> {
    /// Arm a session watch whose scheduled deadline is its one-shot timeout.
    ///
    /// # Errors
    /// The store was unreadable, the watch is unsupported, the deadline is in the
    /// past or the session quota is full.
    pub fn arm_watch(&mut self, entry: Entry, deadline: Timestamp, arm: Arm) -> Result<WakeId, CronError> {
        self.check_loaded()?;
        if entry.scope != Scope::Session
            || !matches!(
                entry.kind,
                Kind::Watch(WatchSpec::File { .. } | WatchSpec::CloudTask { .. } | WatchSpec::Presence { .. })
            )
        {
            return Err(CronError::Unavailable);
        }
        if deadline <= arm.at {
            return Err(CronError::InPast);
        }
        self.arm_at(entry, deadline, arm).map(|(id, _)| id)
    }

    /// Consume a matched watch using its latest metadata and original deadline.
    pub fn finish_watch(&mut self, id: &WakeId, now: Timestamp) -> Option<Due> {
        let armed = self.snapshot.entries.get(&id.0)?;
        if !matches!(armed.entry.kind, Kind::Watch(_)) {
            return None;
        }
        let armed = self.snapshot.entries.remove(&id.0)?;
        Some(Due::from_armed(id.clone(), &armed, now))
    }
}
