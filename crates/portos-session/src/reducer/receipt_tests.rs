use super::*;
use crate::model::{SessionTimer, SessionTurnEvent};
use std::num::NonZeroU64;

fn step(state: &mut State, event: SessionEvent) -> SessionCommands {
    step_at(state, event, 0)
}

#[expect(clippy::needless_pass_by_value, reason = "the tests build each event in place")]
fn step_at(state: &mut State, event: SessionEvent, seconds: u64) -> SessionCommands {
    let mut commands = SessionCommands::default();
    let now = Now {
        monotonic: Duration::from_secs(seconds),
        wall: std::time::UNIX_EPOCH,
    };
    Session::on_event(state, &event, now, &mut commands);
    assert_eq!(Session::check(state), Ok(()));
    commands
}

#[test]
fn loop_holds_session_past_max() {
    let (mut state, session, idle) = settled_loop_fixture();
    let opened = state.epoch;
    let hold = Duration::from_secs(60);
    let hold_event = |until| SessionEvent::LoopHold { session, until };
    step(&mut state, hold_event(Some(hold)));
    assert_eq!(state.listening_wait(idle), (Some(opened + hold), SessionWait::Listen));
    let expire = |due| SessionEvent::Run {
        session,
        change: SessionChange::WaitExpired {
            wait: SessionWait::Listen,
            due: Some(due),
            voiced: false,
            listening: true,
        },
    };
    assert_eq!(
        step_at(&mut state, expire(idle), 30).outcome,
        Some(Ok(SessionOutcome::Applied))
    );
    assert_eq!(state.view().session, Some(session));
    step_at(&mut state, hold_event(None), 60);
    assert_eq!(
        step_at(&mut state, expire(idle), 60).outcome,
        Some(Ok(SessionOutcome::WaitExpired))
    );
    step_at(&mut state, SessionEvent::RunReleased { session }, 60);
    let next = SessionHandle {
        generation: session.generation.checked_add(1).unwrap(),
        ..session
    };
    step_at(&mut state, loop_run(next, opened + hold), 60);
    assert_eq!(
        step_at(&mut state, hold_event(Some(hold)), 60).outcome,
        Some(Err(SessionError::Control))
    );
    assert_eq!((state.view().session, state.loop_hold()), (Some(next), None));
}

#[test]
fn loop_holds_session_past_max_during_delegation() {
    let opened = tokio::time::Instant::now().into_std();
    let mut state = State::new(opened);
    let session = SessionHandle {
        index: 0,
        generation: NonZeroU64::MIN,
    };
    step(&mut state, loop_run(session, opened));
    step_at(
        &mut state,
        SessionEvent::Turn(SessionTurnEvent::DispatchStarted { session }),
        1,
    );
    let normal = opened + Duration::from_secs(12);
    assert_eq!(
        state.reply_wait(None, false, false),
        (Some(normal), SessionWait::Ceiling)
    );
    step_at(
        &mut state,
        SessionEvent::LoopHold {
            session,
            until: Some(Duration::from_secs(59)),
        },
        1,
    );
    let held = opened + Duration::from_secs(60);
    assert_eq!(state.reply_wait(None, false, false), (Some(held), SessionWait::Ceiling));
    assert_eq!(state.view().next_deadline, Some((held, SessionTimer::RunCeiling)));
    let expire = || SessionEvent::Run {
        session,
        change: SessionChange::WaitExpired {
            wait: SessionWait::Ceiling,
            due: Some(normal),
            voiced: false,
            listening: false,
        },
    };
    assert_eq!(
        step_at(&mut state, expire(), 12).outcome,
        Some(Ok(SessionOutcome::Applied))
    );
    assert_eq!(
        step_at(&mut state, expire(), 30).outcome,
        Some(Ok(SessionOutcome::Applied))
    );
    assert_eq!(state.view().session, Some(session));
    assert!(state.dispatch_waiting());

    step_at(&mut state, SessionEvent::LoopHold { session, until: None }, 30);
    assert_eq!(
        state.reply_wait(None, false, false),
        (Some(normal), SessionWait::Ceiling)
    );
    assert_eq!(
        step_at(&mut state, expire(), 30).outcome,
        Some(Ok(SessionOutcome::WaitExpired))
    );
}

fn loop_run(session: SessionHandle, opened: Instant) -> SessionEvent {
    SessionEvent::Wake {
        session,
        opened,
        listen: Some(Duration::from_secs(5)),
        max: Duration::from_secs(12),
        response_due: opened + Duration::from_secs(4),
        reuse_call: true,
    }
}

fn settled_loop_fixture() -> (State, SessionHandle, Instant) {
    let opened = tokio::time::Instant::now().into_std();
    let mut state = State::new(opened);
    let session = SessionHandle {
        index: 0,
        generation: NonZeroU64::MIN,
    };
    assert_eq!(
        step(&mut state, loop_run(session, opened)).outcome,
        Some(Ok(SessionOutcome::Applied))
    );
    step(
        &mut state,
        SessionEvent::ReplyPlayed {
            session,
            output_stopped: true,
        },
    );
    step(
        &mut state,
        SessionEvent::Run {
            session,
            change: SessionChange::Listen(Duration::from_secs(5)),
        },
    );
    let idle = state.view().idle_deadline.unwrap();
    (state, session, idle)
}

fn admitted() -> (State, SessionHandle, Duration) {
    let opened = tokio::time::Instant::now().into_std();
    let mut state = State::new(opened);
    let listen = Duration::from_secs(15);
    let session = SessionHandle {
        index: 0,
        generation: NonZeroU64::MIN,
    };
    let wake = step(
        &mut state,
        SessionEvent::Wake {
            session,
            opened,
            listen: Some(listen),
            max: Duration::from_secs(60),
            response_due: opened + listen,
            reuse_call: true,
        },
    );
    assert_eq!(wake.outcome, Some(Ok(SessionOutcome::Applied)));
    (state, session, listen)
}

#[test]
fn reply_model_counterexample() {
    let (mut state, session, listen) = admitted();
    let start = || SessionEvent::ReplyStarted { session };
    let end = || SessionEvent::ReplyEnded { session };
    let change = |state: &mut State, change| {
        let outcome = step(state, SessionEvent::Run { session, change }).outcome;
        assert_eq!(outcome, Some(Ok(SessionOutcome::Applied)));
    };

    // The wake earcon still owns the speaker. The reply begins and ends
    // before its Wyoming Play starts, so this cut cannot have a Played.
    let speech = SessionEvent::Turn(SessionTurnEvent::SpeechStarted { session });
    let due = SessionEvent::Turn(SessionTurnEvent::BargeDue {
        session,
        finished: true,
    });
    assert_eq!(step(&mut state, start()).outcome, Some(Ok(SessionOutcome::Applied)));
    assert_eq!(step(&mut state, end()).outcome, Some(Ok(SessionOutcome::FinishReply)));
    assert_eq!(step(&mut state, speech).outcome, Some(Ok(SessionOutcome::Held)));
    let mut cut = step(&mut state, due);
    assert!(matches!(cut.take_effect(), Some(SessionCommand::CutReply { .. })));
    change(&mut state, SessionChange::CutSettled { receipt_owed: false });
    change(&mut state, SessionChange::CutPlayed);
    let debt = state.pending_cut_receipts();

    // The earcon consumes its own Played before the replacement starts.
    change(&mut state, SessionChange::Listen(listen));
    change(
        &mut state,
        SessionChange::Resume {
            preserve_dispatch: false,
        },
    );
    assert_eq!(step(&mut state, start()).outcome, Some(Ok(SessionOutcome::Applied)));
    assert_eq!(step(&mut state, end()).outcome, Some(Ok(SessionOutcome::FinishReply)));
    let played = SessionEvent::ReplyPlayed {
        session,
        output_stopped: true,
    };
    let outcome = step(&mut state, played).outcome;
    assert_eq!(
        (debt, outcome, state.has_played()),
        (0, Some(Ok(SessionOutcome::Played(true))), true)
    );
}

#[test]
fn reply_cut_after_play_absorbs_one_receipt() {
    let (mut state, session, listen) = admitted();
    let start = || SessionEvent::ReplyStarted { session };
    let end = || SessionEvent::ReplyEnded { session };
    let change = |state: &mut State, change| {
        let outcome = step(state, SessionEvent::Run { session, change }).outcome;
        assert_eq!(outcome, Some(Ok(SessionOutcome::Applied)));
    };

    // Play opened, and joining the cut left its device receipt unread.
    assert_eq!(step(&mut state, start()).outcome, Some(Ok(SessionOutcome::Applied)));
    assert_eq!(step(&mut state, end()).outcome, Some(Ok(SessionOutcome::FinishReply)));
    change(&mut state, SessionChange::Cut);
    change(&mut state, SessionChange::CutSettled { receipt_owed: true });
    assert_eq!(state.pending_cut_receipts(), 1);
    change(&mut state, SessionChange::CutPlayed);
    assert_eq!(state.pending_cut_receipts(), 1);
    change(&mut state, SessionChange::Listen(listen));
    change(
        &mut state,
        SessionChange::Resume {
            preserve_dispatch: false,
        },
    );
    assert_eq!(step(&mut state, start()).outcome, Some(Ok(SessionOutcome::Applied)));
    assert_eq!(step(&mut state, end()).outcome, Some(Ok(SessionOutcome::FinishReply)));

    let played = || SessionEvent::ReplyPlayed {
        session,
        output_stopped: true,
    };
    let delayed = step(&mut state, played()).outcome;
    assert_eq!(
        (state.pending_cut_receipts(), delayed, state.has_played()),
        (0, Some(Ok(SessionOutcome::Played(false))), false)
    );
    let replacement = step(&mut state, played()).outcome;
    assert_eq!(
        (state.pending_cut_receipts(), replacement, state.has_played()),
        (0, Some(Ok(SessionOutcome::Played(true))), true)
    );
}
