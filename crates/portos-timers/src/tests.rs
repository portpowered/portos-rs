use super::*;
use portos_types::{Clock, PausedClock};
use std::time::UNIX_EPOCH;

fn tick(state: &mut State, clock: &PausedClock) {
    Timers::on_tick(state, clock.now(), &mut None);
    assert_eq!(Timers::check(state), Ok(()));
}

#[test]
fn the_core_tick_runs_at_its_deadline_and_no_sooner_than_one_period_after_the_last() {
    let mut clock = PausedClock::new(UNIX_EPOCH);
    let mut state = State::default();
    assert_eq!(Timers::check(&state), Ok(()));
    let due = Duration::from_millis(30);
    // Before any tick, a deadline is served when it falls due.
    assert_eq!(state.view().next_tick(due), due);
    clock.advance(due);
    tick(&mut state, &clock);
    assert_eq!(
        state.view(),
        TimersView {
            ticks: 1,
            last: Some(due),
        }
    );
    // A deadline 10 ms later waits for the 10 Hz spacing.
    assert_eq!(
        state.view().next_tick(Duration::from_millis(40)),
        Duration::from_millis(130)
    );
    // A later deadline is served on time.
    let later = Duration::from_millis(500);
    assert_eq!(state.view().next_tick(later), later);
    clock.advance(CORE_TICK);
    tick(&mut state, &clock);
    assert_eq!(
        state.view(),
        TimersView {
            ticks: 2,
            last: Some(Duration::from_millis(130)),
        }
    );
    assert_eq!(Timers::next_deadline(&state), None);
}

#[test]
fn due_emits_one_deliver_wake() {
    let clock = PausedClock::new(UNIX_EPOCH);
    let mut state = State::default();
    let mut out = None;
    let id = WakeId("w_7".into());
    let due = TimersEvent::Due {
        id: &id,
        session: false,
    };
    Timers::on_event(&mut state, &due, clock.now(), &mut out);
    assert_eq!(out.take(), Some(TimersCommand::DeliverWake { id }));
    assert_eq!(out.take(), None);
}

#[test]
fn session_end_emits_cancel_session() {
    let clock = PausedClock::new(UNIX_EPOCH);
    let mut state = State::default();
    let mut out = None;
    Timers::on_event(&mut state, &TimersEvent::SessionEnded, clock.now(), &mut out);
    assert_eq!(out.take(), Some(TimersCommand::CancelSession));
    assert_eq!(out.take(), None);
}

#[test]
fn next_deadline_is_earliest_due() {
    let mut clock = PausedClock::new(UNIX_EPOCH);
    let mut state = State::default();
    state.set_deadline(Some(Duration::from_secs(60)));
    let earliest = Duration::from_secs(10);
    state.set_deadline(Some(earliest));
    assert_eq!(Timers::next_deadline(&state), Some(earliest));
    tick(&mut state, &clock);
    assert_eq!(Timers::next_deadline(&state), Some(earliest));
    clock.advance(earliest);
    tick(&mut state, &clock);
    assert_eq!(Timers::next_deadline(&state), None);
}
