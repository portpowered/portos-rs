use super::{CronError, CronExpr, WakeId, WatchSpec};
use jiff::{Timestamp, tz::TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Session,
    Durable,
}

#[derive(Clone)]
pub enum Kind {
    At(Timestamp),
    Every {
        period: Duration,
        max_fires: Option<u32>,
        until: Option<Timestamp>,
    },
    Cron {
        expr: CronExpr,
        tz: TimeZone,
        max_fires: Option<u32>,
        until: Option<Timestamp>,
    },
    Watch(WatchSpec),
}

impl Kind {
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::At(_) => "timer",
            Self::Every { .. } => "loop",
            Self::Cron { .. } => "schedule",
            Self::Watch(_) => "watch",
        }
    }

    pub(super) fn next_after(&self, now: Timestamp, min_period: Duration) -> Result<Timestamp, CronError> {
        let (next, max_fires, until) = match self {
            Self::At(at) if *at > now => return Ok(*at),
            Self::At(_) => return Err(CronError::InPast),
            Self::Every { period, .. } if *period < min_period => return Err(CronError::PeriodTooShort),
            Self::Every {
                period,
                max_fires,
                until,
            } => (now.checked_add(*period).ok(), max_fires, until),
            Self::Cron { tz, .. } if !named_zone(tz) => return Err(CronError::BadZone),
            Self::Cron {
                expr,
                tz,
                max_fires,
                until,
            } => (
                expr.next_after(now.to_zoned(tz.clone())).map(|at| at.timestamp()),
                max_fires,
                until,
            ),
            Self::Watch(_) => return Err(CronError::Unavailable),
        };
        next.filter(|&next| *max_fires != Some(0) && until.is_none_or(|until| next <= until))
            .ok_or(CronError::InPast)
    }
}

pub(super) fn named_zone(tz: &TimeZone) -> bool {
    tz.iana_name().is_some_and(|name| name != "Etc/Unknown")
}

pub struct EntryView {
    pub id: WakeId,
    pub kind: &'static str,
    pub label: Option<String>,
    pub next: Timestamp,
    pub zone: Option<TimeZone>,
    pub armed_by: ArmedBy,
    pub scope: Scope,
    pub prompt: String,
    pub revision: u64,
}

impl From<(&String, &Armed)> for EntryView {
    fn from((id, armed): (&String, &Armed)) -> Self {
        Self {
            id: WakeId(id.clone()),
            kind: armed.entry.kind.name(),
            label: armed.entry.label.clone(),
            next: armed.next,
            zone: armed.zone(),
            armed_by: armed.arm.by,
            scope: armed.entry.scope,
            prompt: armed.entry.prompt.clone(),
            revision: armed.revision,
        }
    }
}

pub struct EntryEdit {
    pub prompt: Option<String>,
    pub params: Option<Map<String, Value>>,
    pub label: Option<String>,
}

#[derive(Clone)]
pub struct Entry {
    pub kind: Kind,
    pub scope: Scope,
    pub prompt: String,
    pub params: Option<Map<String, Value>>,
    pub label: Option<String>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArmedBy {
    Voice,
    Runner,
}

impl ArmedBy {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Voice => "voice",
            Self::Runner => "runner",
        }
    }
}

#[derive(Clone, Copy)]
pub struct Arm {
    pub at: Timestamp,
    pub by: ArmedBy,
    pub speak: bool,
}

#[derive(Clone)]
pub(super) struct Armed {
    pub(super) entry: Entry,
    pub(super) arm: Arm,
    pub(super) next: Timestamp,
    pub(super) fires: u32,
    pub(super) revision: u64,
    pub(super) claim: Option<Claim>,
}

/// Delivery state of a claimed occurrence: the attempt in progress, or the next
/// one after a retry, and when the current claim was taken.
#[derive(Clone, Copy)]
pub(super) struct Claim {
    pub(super) attempt: u32,
    pub(super) since: Option<Timestamp>,
}

impl Armed {
    /// A delayed session poll emits the latest scheduled tick once.
    pub(super) fn coalesce_loop(&mut self, now: Timestamp) {
        let Kind::Every {
            period,
            max_fires,
            until,
        } = self.entry.kind
        else {
            return;
        };
        if self.entry.scope != Scope::Session || period.is_zero() {
            return;
        }
        let through = until.map_or(now, |until| now.min(until));
        if through <= self.next {
            return;
        }
        let missed = through.duration_since(self.next).unsigned_abs().as_nanos() / period.as_nanos();
        let remaining = max_fires
            .unwrap_or(u32::MAX)
            .saturating_sub(self.fires.saturating_add(1));
        let skipped = u32::try_from(missed).unwrap_or(u32::MAX).min(remaining);
        if let Some(next) = period
            .checked_mul(skipped)
            .and_then(|delay| self.next.checked_add(delay).ok())
        {
            self.next = next;
            self.fires += skipped;
        }
    }

    /// When the current claim was taken; an entry in flight is never due.
    pub(super) fn in_flight(&self) -> Option<Timestamp> {
        self.claim.and_then(|claim| claim.since)
    }

    /// A session loop keeps its cadence; every other entry advances from the poll.
    pub(super) fn advance_base(&self, polled: Timestamp) -> Timestamp {
        if self.entry.scope == Scope::Session && matches!(self.entry.kind, Kind::Every { .. }) {
            self.next
        } else {
            polled
        }
    }

    fn zone(&self) -> Option<TimeZone> {
        match &self.entry.kind {
            Kind::Cron { tz, .. } => Some(tz.clone()),
            _ => None,
        }
    }

    pub(super) fn advance(&mut self, now: Timestamp, fired: bool) -> bool {
        let (Kind::Every { max_fires, .. } | Kind::Cron { max_fires, .. }) = &self.entry.kind else {
            return false;
        };
        self.fires = self.fires.saturating_add(u32::from(fired));
        if max_fires.is_some_and(|limit| self.fires >= limit) {
            return false;
        }
        let Ok(next) = self.entry.kind.next_after(now, Duration::ZERO) else {
            return false;
        };
        self.next = next;
        true
    }
}

/// Timing-only metadata for a durable occurrence skipped during restart.
pub struct Missed {
    pub id: WakeId,
    pub kind: &'static str,
    pub late_seconds: u64,
}

pub struct Due {
    pub id: WakeId,
    pub prompt: String,
    pub params: Option<Map<String, Value>>,
    pub scope: Scope,
    pub loop_id: Option<WakeId>,
    pub tick: Option<u32>,
    pub last_tick: bool,
    pub label: Option<String>,
    pub at: Timestamp,
    pub arm: Arm,
    pub fired_at: Timestamp,
    pub kind: &'static str,
    pub zone: Option<TimeZone>,
}

impl Due {
    pub(super) fn from_armed(id: WakeId, armed: &Armed, fired_at: Timestamp) -> Self {
        let (tick, last_tick) = match (&armed.entry.kind, armed.entry.scope) {
            (Kind::Every { max_fires, .. }, Scope::Session) => {
                let ordinal = armed.fires.saturating_add(1);
                (Some(ordinal), *max_fires == Some(ordinal))
            }
            _ => (None, false),
        };
        Self {
            loop_id: tick.map(|_| id.clone()),
            id,
            prompt: armed.entry.prompt.clone(),
            params: armed.entry.params.clone(),
            scope: armed.entry.scope,
            tick,
            last_tick,
            label: armed.entry.label.clone(),
            at: armed.next,
            arm: armed.arm,
            fired_at,
            kind: armed.entry.kind.name(),
            zone: armed.zone(),
        }
    }
}
