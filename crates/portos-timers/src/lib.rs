//! The core tick and the timers reducer.
//!
//! Latency-sensitive work runs on its own event. The core tick covers what has
//! no event of its own: the harness runs its core reducers' `on_tick` at the
//! earliest deadline any of them reports, and never more often than once per
//! [`CORE_TICK`]. The [`Timers`] reducer counts the ticks and keeps the last
//! one, which spaces the next, and turns a due wake into a
//! [`TimersCommand::DeliverWake`]. The service that owns the timer entries
//! (`portos-cron`, for example) projects its earliest deadline with
//! [`State::set_deadline`].
//!
//! Ported from Echo's `echo-core-api` `timers` module and its
//! `echo-sub-timers` reducer (portos-echo e96d9776).
use portos_types::{Broken, Now, Reducer};
use std::time::Duration;

/// The core tick's shortest period: 10 Hz.
pub const CORE_TICK: Duration = Duration::from_millis(100);

/// One armed wake: a timer, schedule, loop or watch entry.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct WakeId(pub String);

pub type WakeIdRef<'a> = &'a WakeId;

pub enum TimersEvent<'a> {
    Due { id: WakeIdRef<'a>, session: bool },
    SessionEnded,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TimersCommand {
    DeliverWake { id: WakeId },
    CancelSession,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TimersView {
    /// Core ticks run so far.
    pub ticks: u64,
    /// When the last core tick ran, in monotonic time.
    pub last: Option<Duration>,
}

impl TimersView {
    /// The earliest time the next core tick may run for a deadline `due`.
    #[must_use]
    pub fn next_tick(&self, due: Duration) -> Duration {
        self.last.map_or(due, |last| due.max(last.saturating_add(CORE_TICK)))
    }
}

/// The timers reducer. Its one command slot holds the last [`TimersCommand`].
pub struct Timers;

#[derive(Debug, Default)]
pub struct State {
    view: TimersView,
    deadline: Option<Duration>,
}

impl State {
    #[must_use]
    pub fn view(&self) -> TimersView {
        self.view
    }

    /// Project the earliest deadline from the service that owns the timer entries.
    pub fn set_deadline(&mut self, deadline: Option<Duration>) {
        self.deadline = deadline;
    }
}

impl Reducer for Timers {
    type State = State;
    type Event<'a> = TimersEvent<'a>;
    type Commands = Option<TimersCommand>;

    fn on_event(_state: &mut State, event: &TimersEvent<'_>, _now: Now, out: &mut Option<TimersCommand>) {
        *out = Some(match event {
            TimersEvent::Due { id, .. } => TimersCommand::DeliverWake { id: (*id).clone() },
            TimersEvent::SessionEnded => TimersCommand::CancelSession,
        });
    }

    fn on_tick(state: &mut State, now: Now, _out: &mut Option<TimersCommand>) {
        state.view.ticks = state.view.ticks.saturating_add(1);
        state.view.last = Some(now.monotonic);
        if state.deadline.is_some_and(|due| due <= now.monotonic) {
            state.deadline = None;
        }
    }

    fn next_deadline(state: &State) -> Option<Duration> {
        state.deadline
    }

    fn check(state: &State) -> Result<(), Broken> {
        if state.view.last.is_some() != (state.view.ticks > 0) {
            return Err(Broken {
                field: "timers.last",
                expected: "present exactly after the first tick",
                actual: "mismatch",
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
