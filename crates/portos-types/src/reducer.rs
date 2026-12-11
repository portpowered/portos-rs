//! The contract of a pure reducer: events in, commands out, one deadline and
//! an invariant check.
//!
//! A reducer owns no I/O, task or transport. The harness that runs it keeps
//! the clock, feeds each event with the time it applies at, carries out the
//! commands and runs [`Reducer::on_tick`] once the reported deadline passes.
//! A harness that steps several reducers in one loop adapts each one to its
//! own event and command enums.
use crate::clock::Now;
use std::time::Duration;

/// One safe invariant failure, with no transport or customer payloads.
#[derive(Debug, PartialEq, Eq)]
pub struct Broken {
    pub field: &'static str,
    pub expected: &'static str,
    pub actual: &'static str,
}

pub trait Reducer {
    type State;
    /// The observations this reducer consumes.
    type Event<'a>;
    /// Where this reducer writes its commands.
    type Commands;

    fn on_event(state: &mut Self::State, event: &Self::Event<'_>, now: Now, out: &mut Self::Commands);
    fn on_tick(_state: &mut Self::State, _now: Now, _out: &mut Self::Commands) {}
    /// When this reducer next needs [`Reducer::on_tick`], in monotonic time.
    fn next_deadline(state: &Self::State) -> Option<Duration>;
    /// # Errors
    /// Reports the first broken invariant, if any.
    fn check(state: &Self::State) -> Result<(), Broken>;
}
