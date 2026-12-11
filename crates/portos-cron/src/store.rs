//! Private v1 snapshot of the durable entries, and the [`Store`] that publishes it.
//! Older rows default to revision 1 and seed the sequence from their IDs. A row
//! carries a claim only while one is in flight or retried, so a snapshot without
//! claims is byte-identical to one written before claims existed.
//!
//! The harness owns where the bytes live: a [`Store`] reads the last published
//! snapshot and publishes a new one whole, so a failed write keeps the last good one.
use super::{
    Arm, Armed, ArmedBy, CronError, CronExpr, Entry, Kind, Scope, Snapshot,
    entry::{Claim, named_zone},
};
use jiff::{Timestamp, tz::TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::time::Duration;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Disk {
    version: u32,
    #[serde(default)]
    next_id: Option<u64>,
    entries: Vec<Record>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    id: String,
    scope: Scope,
    kind: StoredKind,
    prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    params: Option<Map<String, Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    speak: bool,
    armed_at: Timestamp,
    armed_by: ArmedBy,
    next_due: Timestamp,
    fires: u32,
    #[serde(default = "initial_revision")]
    revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claim: Option<StoredClaim>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredClaim {
    attempt: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    since: Option<Timestamp>,
}

impl StoredClaim {
    /// A claim still in flight at load is due again once, as its next attempt.
    fn recover(self) -> Result<Claim, CronError> {
        if self.attempt == 0 {
            return Err(CronError::Store);
        }
        let attempt = if self.since.is_some() {
            self.attempt.saturating_add(1)
        } else {
            self.attempt
        };
        Ok(Claim { attempt, since: None })
    }
}

const fn initial_revision() -> u64 {
    1
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum StoredKind {
    At {
        at: Timestamp,
    },
    Every {
        period_seconds: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        max_fires: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        until: Option<Timestamp>,
    },
    Cron {
        expr: CronExpr,
        #[serde(with = "jiff::fmt::serde::tz::required")]
        tz: TimeZone,
        #[serde(skip_serializing_if = "Option::is_none")]
        max_fires: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        until: Option<Timestamp>,
    },
}

impl StoredKind {
    fn from_kind(kind: &Kind) -> Result<Self, CronError> {
        match kind {
            Kind::At(at) => Ok(Self::At { at: *at }),
            Kind::Every {
                period,
                max_fires,
                until,
            } if period.subsec_nanos() == 0 => Ok(Self::Every {
                period_seconds: period.as_secs(),
                max_fires: *max_fires,
                until: *until,
            }),
            Kind::Cron {
                expr,
                tz,
                max_fires,
                until,
            } => Ok(Self::Cron {
                expr: expr.clone(),
                tz: tz.clone(),
                max_fires: *max_fires,
                until: *until,
            }),
            _ => Err(CronError::Store),
        }
    }

    fn into_kind(self, next: Timestamp, fires: u32) -> Result<Kind, CronError> {
        let active = |limit: Option<u32>, until: Option<Timestamp>| {
            limit.is_none_or(|limit| fires < limit) && until.is_none_or(|until| next <= until)
        };
        match self {
            Self::At { at } if at == next && fires == 0 => Ok(Kind::At(at)),
            Self::Every {
                period_seconds,
                max_fires,
                until,
            } if period_seconds > 0 && active(max_fires, until) => Ok(Kind::Every {
                period: Duration::from_secs(period_seconds),
                max_fires,
                until,
            }),
            Self::Cron {
                expr,
                tz,
                max_fires,
                until,
            } if named_zone(&tz) && active(max_fires, until) => Ok(Kind::Cron {
                expr,
                tz,
                max_fires,
                until,
            }),
            _ => Err(CronError::Store),
        }
    }
}

pub(super) fn decode(bytes: &[u8]) -> Result<Snapshot, CronError> {
    let disk: Disk = serde_json::from_slice(bytes).map_err(|_| CronError::Store)?;
    if disk.version != 1 {
        return Err(CronError::Store);
    }
    let mut snapshot = Snapshot {
        next_id: disk.next_id.unwrap_or_default(),
        ..Snapshot::default()
    };
    for row in disk.entries {
        let sequence = row
            .id
            .strip_prefix("w_")
            .and_then(|id| id.parse::<u64>().ok())
            .ok_or(CronError::Store)?;
        if sequence == 0
            || row.id != format!("w_{sequence}")
            || row.scope != Scope::Durable
            || row.revision == 0
            || (row.revision == 1 && row.next_due <= row.armed_at)
            || disk.next_id.is_some_and(|next_id| sequence > next_id)
        {
            return Err(CronError::Store);
        }
        let armed = Armed {
            entry: Entry {
                kind: row.kind.into_kind(row.next_due, row.fires)?,
                scope: row.scope,
                prompt: row.prompt,
                params: row.params,
                label: row.label,
            },
            arm: Arm {
                at: row.armed_at,
                by: row.armed_by,
                speak: row.speak,
            },
            next: row.next_due,
            fires: row.fires,
            revision: row.revision,
            claim: row.claim.map(StoredClaim::recover).transpose()?,
        };
        snapshot.next_id = snapshot.next_id.max(sequence);
        if snapshot.entries.insert(row.id, armed).is_some() {
            return Err(CronError::Store);
        }
    }
    Ok(snapshot)
}

pub(super) fn encode(snapshot: &Snapshot) -> Result<Vec<u8>, CronError> {
    let entries = snapshot
        .entries
        .iter()
        .filter(|(_, armed)| armed.entry.scope == Scope::Durable)
        .map(|(id, armed)| {
            Ok(Record {
                id: id.clone(),
                scope: armed.entry.scope,
                kind: StoredKind::from_kind(&armed.entry.kind)?,
                prompt: armed.entry.prompt.clone(),
                params: armed.entry.params.clone(),
                label: armed.entry.label.clone(),
                speak: armed.arm.speak,
                armed_at: armed.arm.at,
                armed_by: armed.arm.by,
                next_due: armed.next,
                fires: armed.fires,
                revision: armed.revision,
                claim: armed.claim.map(|claim| StoredClaim {
                    attempt: claim.attempt,
                    since: claim.since,
                }),
            })
        })
        .collect::<Result<_, CronError>>()?;
    serde_json::to_vec(&Disk {
        version: 1,
        next_id: Some(snapshot.next_id),
        entries,
    })
    .map_err(|_| CronError::Store)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoreError;

pub trait Store {
    /// # Errors
    /// The published bytes cannot be read.
    fn read(&self) -> Result<Option<Vec<u8>>, StoreError>;

    /// # Errors
    /// The bytes could not be published. The previous complete snapshot is retained.
    fn write(&self, bytes: &[u8]) -> Result<(), StoreError>;
}
