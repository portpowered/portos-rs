use super::*;

/// The work kinds a harness might name; the reducer only stores them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToolWork {
    Dispatch,
    Local,
}

type State = super::State<ToolWork>;
type Delegation = super::Delegation<ToolWork>;
type DelegationEvent<'a> = super::DelegationEvent<'a, ToolWork>;

fn step(state: &mut State, event: DelegationEvent<'_>, at: u64) -> Option<DelegationCommand> {
    let mut out = DelegationCommands::default();
    let now = Now {
        monotonic: Duration::from_millis(at),
        wall: std::time::UNIX_EPOCH,
    };
    Delegation::on_event(state, &event, now, &mut out);
    assert_eq!(Delegation::check(state), Ok(()));
    out.command
}

fn bind(state: &mut State) -> DelegationHandle {
    assert_eq!(step(state, DelegationEvent::Bind, 0), None);
    state.view().handle.unwrap()
}

#[test]
fn one_turn_one_request_one_answer() {
    let mut state = State::default();
    let call = bind(&mut state);
    assert_eq!(
        step(&mut state, DelegationEvent::TurnStarted { call, turn: "turn-1" }, 1),
        None
    );
    assert_eq!(state.turn(), Some("turn-1"));
    let request = DelegationEvent::ToolRequested {
        call,
        work: ToolWork::Dispatch,
    };
    assert_eq!(
        step(&mut state, request, 2),
        Some(DelegationCommand::Dispatch { call, request: 1 })
    );
    // Single flight: a second request while one is pending is not admitted.
    assert_eq!(step(&mut state, request, 3), None);
    assert_eq!(state.view().ignored, 1);
    assert_eq!(
        step(&mut state, DelegationEvent::Settled { call, request: 1 }, 4),
        Some(DelegationCommand::Answer { call, request: 1 })
    );
    // A duplicate completion is not answered twice.
    assert_eq!(step(&mut state, DelegationEvent::Settled { call, request: 1 }, 5), None);
    assert_eq!(state.view().answered, 1);
    assert_eq!(
        step(&mut state, DelegationEvent::TurnFinished { call, turn: "turn-1" }, 6),
        None
    );
    assert_eq!(state.turn(), None);
    assert_eq!(state.view().turns, 1);
}

#[test]
fn budget_refusal_interrupts_once_with_the_grace_deadline() {
    let mut state = State::default();
    let call = bind(&mut state);
    assert_eq!(step(&mut state, DelegationEvent::BudgetRefused { call }, 1), None);
    step(&mut state, DelegationEvent::TurnStarted { call, turn: "turn-1" }, 2);
    assert_eq!(
        step(&mut state, DelegationEvent::BudgetRefused { call }, 10),
        Some(DelegationCommand::Interrupt {
            call,
            due: Duration::from_millis(2_010)
        })
    );
    assert_eq!(step(&mut state, DelegationEvent::BudgetRefused { call }, 11), None);
    assert_eq!(state.view().interrupt_due, Some(Duration::from_millis(2_010)));
    step(&mut state, DelegationEvent::TurnFinished { call, turn: "turn-1" }, 12);
    assert_eq!(state.view().interrupt_due, None);
    assert!(!state.view().refused);
}

#[test]
fn completion_of_the_active_turn_cancels_the_pending_request_once() {
    let mut state = State::default();
    let call = bind(&mut state);
    step(&mut state, DelegationEvent::TurnStarted { call, turn: "turn-1" }, 1);
    let work = ToolWork::Local;
    step(&mut state, DelegationEvent::ToolRequested { call, work }, 2);
    let foreign = DelegationEvent::TurnCompleting { call, turn: "turn-2" };
    assert_eq!(step(&mut state, foreign, 3), None);
    let completing = DelegationEvent::TurnCompleting { call, turn: "turn-1" };
    assert_eq!(
        step(&mut state, completing, 4),
        Some(DelegationCommand::Cancel { call, request: 1 })
    );
    assert_eq!(step(&mut state, completing, 5), None);
    assert_eq!(step(&mut state, DelegationEvent::CancelRequested { call }, 6), None);
    assert!(state.view().pending.unwrap().cancelled);
    assert_eq!(
        step(&mut state, DelegationEvent::Settled { call, request: 1 }, 7),
        Some(DelegationCommand::Answer { call, request: 1 })
    );
}

#[test]
fn a_retired_generation_changes_nothing() {
    let mut state = State::default();
    let old = bind(&mut state);
    step(
        &mut state,
        DelegationEvent::TurnStarted {
            call: old,
            turn: "turn-1",
        },
        1,
    );
    let work = ToolWork::Dispatch;
    step(&mut state, DelegationEvent::ToolRequested { call: old, work }, 2);
    let new = bind(&mut state);
    assert_ne!(old, new);
    assert_eq!(state.view().pending, None);
    assert_eq!(state.turn(), None);
    let before = state.view();
    for event in [
        DelegationEvent::Settled { call: old, request: 1 },
        DelegationEvent::TurnStarted {
            call: old,
            turn: "turn-9",
        },
        DelegationEvent::ToolRequested { call: old, work },
        DelegationEvent::CancelRequested { call: old },
        DelegationEvent::Release { call: old },
    ] {
        assert_eq!(step(&mut state, event, 3), None);
    }
    assert_eq!(state.view().handle, Some(new));
    assert_eq!(state.view().ignored, before.ignored + 5);
    step(&mut state, DelegationEvent::Release { call: new }, 4);
    assert_eq!(state.view().handle, None);
}

#[test]
fn session_answer_marks_only_a_pending_request() {
    let mut state = State::default();
    let call = bind(&mut state);
    assert_eq!(step(&mut state, DelegationEvent::SessionRequested { call }, 1), None);
    assert_eq!(state.view().ignored, 1);
    let work = ToolWork::Dispatch;
    step(&mut state, DelegationEvent::ToolRequested { call, work }, 2);
    step(&mut state, DelegationEvent::SessionRequested { call }, 3);
    assert!(state.view().pending.unwrap().session_answer);
}

#[test]
fn turn_ids_are_bounded() {
    let mut state = State::default();
    let call = bind(&mut state);
    let long = "t".repeat(MAX_TURN_ID + 1);
    step(&mut state, DelegationEvent::TurnStarted { call, turn: &long }, 1);
    step(&mut state, DelegationEvent::TurnStarted { call, turn: "" }, 1);
    assert_eq!(state.turn(), None);
    assert_eq!(state.view().ignored, 2);
}

mod delegation_grace {
    use super::*;
    use portos_types::{Clock, PausedClock};

    struct Rig {
        state: State,
        clock: PausedClock,
        call: DelegationHandle,
    }

    impl Rig {
        fn new() -> Self {
            let mut state = State::default();
            let call = bind(&mut state);
            let clock = PausedClock::new(std::time::UNIX_EPOCH);
            let mut rig = Self { state, clock, call };
            assert_eq!(rig.event(DelegationEvent::TurnStarted { call, turn: "A" }), None);
            assert_eq!(rig.request(), Some(DelegationCommand::Dispatch { call, request: 1 }));
            rig
        }

        fn event(&mut self, event: DelegationEvent<'_>) -> Option<DelegationCommand> {
            let mut out = DelegationCommands::default();
            Delegation::on_event(&mut self.state, &event, self.clock.now(), &mut out);
            assert_eq!(Delegation::check(&self.state), Ok(()));
            out.command
        }

        fn request(&mut self) -> Option<DelegationCommand> {
            self.event(DelegationEvent::ToolRequested {
                call: self.call,
                work: ToolWork::Dispatch,
            })
        }

        fn tick(&mut self) -> Option<DelegationCommand> {
            let mut out = DelegationCommands::default();
            Delegation::on_tick(&mut self.state, self.clock.now(), &mut out);
            assert_eq!(Delegation::check(&self.state), Ok(()));
            out.command
        }
    }

    #[test]
    fn cancelled_request_without_settle_frees_the_slot_after_grace() {
        let mut rig = Rig::new();
        let call = rig.call;
        let cancel = DelegationEvent::CancelRequested { call };
        assert_eq!(Delegation::next_deadline(&rig.state), None);
        let at = Duration::from_millis(50);
        rig.clock.advance(at);
        assert_eq!(rig.event(cancel), Some(DelegationCommand::Cancel { call, request: 1 }));
        let pending = rig.state.view().pending.unwrap();
        assert_eq!((pending.turn.as_str(), pending.cancelled_at), ("A", Some(at)));
        let due = Some(at + Duration::from_secs(2));
        assert_eq!(Delegation::next_deadline(&rig.state), due);
        rig.clock.advance(Duration::from_millis(1_999));
        assert_eq!(rig.event(cancel), None);
        assert_eq!(Delegation::next_deadline(&rig.state), due);
        assert_eq!(rig.tick(), None);
        assert_eq!(rig.state.view().answered, 0);
        rig.clock.advance(Duration::from_millis(1));
        assert_eq!(rig.tick(), Some(DelegationCommand::Answer { call, request: 1 }));
        assert_eq!(rig.state.view().pending, None);
        assert_eq!(rig.state.view().answered, 1);
        assert_eq!(Delegation::next_deadline(&rig.state), None);
        assert_eq!(rig.tick(), None);
        assert_eq!(rig.request(), Some(DelegationCommand::Dispatch { call, request: 2 }));
    }

    #[test]
    fn late_settle_after_the_turn_finished_is_not_answered_in_the_next_turn() {
        for cancelled in [true, false] {
            let mut rig = Rig::new();
            let call = rig.call;
            let cancel = Some(DelegationCommand::Cancel { call, request: 1 });
            if cancelled {
                assert_eq!(rig.event(DelegationEvent::CancelRequested { call }), cancel);
            }
            assert_eq!(
                rig.event(DelegationEvent::TurnFinished { call, turn: "A" }),
                if cancelled { None } else { cancel }
            );
            assert_eq!(rig.event(DelegationEvent::TurnStarted { call, turn: "B" }), None);
            assert_eq!(rig.event(DelegationEvent::Settled { call, request: 1 }), None);
            assert_eq!(rig.state.view().pending, None);
            assert_eq!(rig.state.view().answered, 0);
            assert_eq!(rig.state.turn(), Some("B"));
        }
    }

    #[test]
    fn settle_after_the_grace_expired_is_ignored() {
        let mut rig = Rig::new();
        let call = rig.call;
        assert_eq!(
            rig.event(DelegationEvent::CancelRequested { call }),
            Some(DelegationCommand::Cancel { call, request: 1 })
        );
        rig.clock.advance(Duration::from_secs(2));
        assert_eq!(rig.tick(), Some(DelegationCommand::Answer { call, request: 1 }));
        assert_eq!(rig.request(), Some(DelegationCommand::Dispatch { call, request: 2 }));
        let pending = rig.state.view().pending;
        assert_eq!(pending.as_ref().map(|request| request.request), Some(2));
        assert_eq!(rig.event(DelegationEvent::Settled { call, request: 1 }), None);
        assert_eq!(rig.state.view().answered, 1);
        assert_eq!(rig.state.view().pending, pending);
    }
}
