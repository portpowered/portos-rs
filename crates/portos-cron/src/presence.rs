use serde::{Deserialize, Serialize};
use std::time::Duration;

const ABSENCE: Duration = Duration::from_secs(10);
const ENGAGEMENT: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PresenceState {
    Present,
    Arrived,
    Left,
    Looking,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    Motion,
    Face,
    Looking,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Facts {
    pub state: PresenceState,
    pub method: Method,
    pub absent_seconds: u64,
    pub people: Option<u32>,
}

/// Three-sample majority on an injected monotonic timeline.
#[derive(Default)]
pub struct Presence {
    seen: [Option<Duration>; 3],
    engaged: [bool; 3],
    latest: Option<Duration>,
    sighted_at: Option<Duration>,
    engaged_since: Option<Duration>,
    arrival: Option<(Duration, Duration)>,
    present: bool,
}

impl Presence {
    pub fn sample(&mut self, at: Duration, seen: bool, engaged: Option<bool>) {
        if self.latest.is_some_and(|latest| at < latest) {
            return;
        }
        self.latest = Some(at);
        let anchor = *self.sighted_at.get_or_insert(at);
        self.seen.rotate_left(1);
        self.seen[2] = seen.then_some(at);
        let mut sightings = self.seen.iter().flatten().copied();
        let first = sightings.next();
        let present = sightings.next().is_some();
        if present && seen {
            if !self.present {
                self.arrival = first.map(|first| (anchor, first));
            }
            self.sighted_at = Some(at);
        }
        if !present {
            self.arrival = None;
        }
        self.present = present;
        self.engaged.rotate_left(1);
        self.engaged[2] = engaged == Some(true);
        if self.engaged.iter().filter(|&&value| value).count() >= 2 {
            self.engaged_since.get_or_insert(at);
        } else {
            self.engaged_since = None;
        }
    }

    #[must_use]
    pub fn check(&self, want: PresenceState, armed_at: Duration, min_absent: Duration) -> Option<Facts> {
        let now = self.latest?;
        let minimum = ABSENCE.max(min_absent);
        let (method, absent) = match want {
            PresenceState::Present if self.present => (Method::Motion, Duration::ZERO),
            PresenceState::Arrived => {
                let (anchor, first) = self.arrival?;
                let gap = first.saturating_sub(anchor.max(armed_at));
                (gap >= minimum).then_some((Method::Motion, gap))?
            }
            PresenceState::Left if !self.present => {
                let gap = now.saturating_sub(self.sighted_at?.max(armed_at));
                (gap >= minimum).then_some((Method::Motion, gap))?
            }
            PresenceState::Looking if now.saturating_sub(self.engaged_since?) >= ENGAGEMENT => {
                (Method::Looking, Duration::ZERO)
            }
            _ => return None,
        };
        Some(Facts {
            state: want,
            method,
            absent_seconds: absent.as_secs(),
            people: None,
        })
    }
}

#[cfg(test)]
mod tests;
