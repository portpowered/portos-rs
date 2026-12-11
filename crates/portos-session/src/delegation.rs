//! A voice session's delegated turn and its one pending tool request: the
//! vocabulary and the delegation reducer.
//!
//! Ported from Echo's `echo-core-api` `delegation` module and its
//! `echo-sub-delegation` reducer (portos-echo e96d9776). The tool-effect
//! budget there stays in Echo.
//!
//! The harness keeps the dispatcher, the wire request id and the work future.
//! The reducer keeps the turn identity, the budget refusal, the interrupt
//! deadline and a per-generation request ordinal. A completion from a retired
//! generation or an earlier request changes nothing but the ignored count.
//!
//! `W` is what the pending tool request runs, such as a dispatched tool or a
//! local one. The reducer stores it and never branches on it, so each harness
//! names its own kinds of work.
use portos_types::{Broken, Now, Reducer};
use std::{marker::PhantomData, num::NonZeroU64, time::Duration};

/// How long a refused or ended delegated turn has to acknowledge its interrupt.
pub const INTERRUPT_GRACE: Duration = Duration::from_secs(2);

/// The longest turn id the reducer keeps; longer ids are never admitted upstream.
pub const MAX_TURN_ID: usize = 256;

/// One bound tool session, the dispatcher generation of one connected call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DelegationHandle(pub NonZeroU64);

#[derive(Clone, Copy)]
pub enum DelegationEvent<'a, W> {
    /// A tool session binds; the previous generation retires.
    Bind,
    Release {
        call: DelegationHandle,
    },
    /// The dispatcher admitted this turn.
    TurnStarted {
        call: DelegationHandle,
        turn: &'a str,
    },
    /// The daily budget refused the admitted turn.
    BudgetRefused {
        call: DelegationHandle,
    },
    /// The dispatcher accepted completion of this turn.
    TurnFinished {
        call: DelegationHandle,
        turn: &'a str,
    },
    /// A completion for this turn arrived while a request is pending.
    TurnCompleting {
        call: DelegationHandle,
        turn: &'a str,
    },
    ToolRequested {
        call: DelegationHandle,
        work: W,
    },
    /// The pending request waits for the run owner's session answer.
    SessionRequested {
        call: DelegationHandle,
    },
    CancelRequested {
        call: DelegationHandle,
    },
    /// The pending request's work finished or was cancelled.
    Settled {
        call: DelegationHandle,
        request: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DelegationCommand {
    /// Interrupt the active turn once; acknowledge by `due` (monotonic time).
    Interrupt {
        call: DelegationHandle,
        due: Duration,
    },
    Dispatch {
        call: DelegationHandle,
        request: u64,
    },
    Cancel {
        call: DelegationHandle,
        request: u64,
    },
    Answer {
        call: DelegationHandle,
        request: u64,
    },
}

#[derive(Default)]
pub struct DelegationCommands {
    pub command: Option<DelegationCommand>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingTool<W> {
    pub request: u64,
    pub work: W,
    pub session_answer: bool,
    pub cancelled: bool,
    pub turn: String,
    pub cancelled_at: Option<Duration>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DelegationView<W> {
    pub handle: Option<DelegationHandle>,
    pub turn_active: bool,
    pub turns: u64,
    pub refused: bool,
    pub interrupt_due: Option<Duration>,
    pub pending: Option<PendingTool<W>>,
    pub answered: u64,
    pub ignored: u64,
}

impl<W> Default for DelegationView<W> {
    fn default() -> Self {
        Self {
            handle: None,
            turn_active: false,
            turns: 0,
            refused: false,
            interrupt_due: None,
            pending: None,
            answered: 0,
            ignored: 0,
        }
    }
}

/// The delegation reducer for work kinds `W`.
pub struct Delegation<W>(PhantomData<fn() -> W>);

#[derive(Debug)]
pub struct State<W> {
    generation: u64,
    view: DelegationView<W>,
    turn: String,
    next_request: u64,
}

impl<W> Default for State<W> {
    fn default() -> Self {
        Self {
            generation: 0,
            view: DelegationView::default(),
            turn: String::new(),
            next_request: 0,
        }
    }
}

impl<W: Copy> State<W> {
    #[must_use]
    pub fn view(&self) -> DelegationView<W> {
        self.view.clone()
    }

    /// Read the generation without copying the pending request's turn ID.
    #[must_use]
    pub fn handle(&self) -> Option<DelegationHandle> {
        self.view.handle
    }

    /// The admitted turn of the bound session, if any.
    #[must_use]
    pub fn turn(&self) -> Option<&str> {
        self.view.turn_active.then_some(self.turn.as_str())
    }

    fn bind(&mut self) {
        let Some(generation) = self.generation.checked_add(1).and_then(NonZeroU64::new) else {
            return;
        };
        self.generation = generation.get();
        self.reset(Some(DelegationHandle(generation)));
    }

    fn reset(&mut self, handle: Option<DelegationHandle>) {
        self.view = DelegationView {
            handle,
            turns: self.view.turns,
            answered: self.view.answered,
            ignored: self.view.ignored,
            ..DelegationView::default()
        };
        self.turn.clear();
        self.next_request = 0;
    }

    fn apply(&mut self, event: DelegationEvent<'_, W>, now: Duration, out: &mut Option<DelegationCommand>) {
        let call = match event {
            DelegationEvent::Bind => return self.bind(),
            DelegationEvent::Release { call }
            | DelegationEvent::TurnStarted { call, .. }
            | DelegationEvent::BudgetRefused { call }
            | DelegationEvent::TurnFinished { call, .. }
            | DelegationEvent::TurnCompleting { call, .. }
            | DelegationEvent::ToolRequested { call, .. }
            | DelegationEvent::SessionRequested { call }
            | DelegationEvent::CancelRequested { call }
            | DelegationEvent::Settled { call, .. } => call,
        };
        if self.view.handle != Some(call) || !self.current(event, now, out) {
            self.view.ignored = self.view.ignored.saturating_add(1);
        }
    }

    /// Apply an event of the bound generation. A stale settle can retire its slot without answering.
    fn current(&mut self, event: DelegationEvent<'_, W>, now: Duration, out: &mut Option<DelegationCommand>) -> bool {
        match event {
            DelegationEvent::Bind => false,
            DelegationEvent::Release { .. } => {
                self.reset(None);
                true
            }
            DelegationEvent::TurnStarted { turn, .. } => self.start(turn),
            DelegationEvent::BudgetRefused { call } => self.refuse(call, now, out),
            DelegationEvent::TurnFinished { call, turn } => self.finish(call, turn, now, out),
            DelegationEvent::TurnCompleting { call, turn } => self.turn() == Some(turn) && self.cancel(call, now, out),
            DelegationEvent::ToolRequested { call, work } => self.request(call, work, out),
            DelegationEvent::SessionRequested { .. } => self.view.pending.as_mut().is_some_and(|pending| {
                pending.session_answer = true;
                true
            }),
            DelegationEvent::CancelRequested { call } => self.cancel(call, now, out),
            DelegationEvent::Settled { call, request } => self.settle(call, request, out),
        }
    }

    fn start(&mut self, turn: &str) -> bool {
        if self.view.turn_active || turn.is_empty() || turn.len() > MAX_TURN_ID {
            return false;
        }
        turn.clone_into(&mut self.turn);
        self.view.turn_active = true;
        self.view.turns = self.view.turns.saturating_add(1);
        true
    }

    fn refuse(&mut self, call: DelegationHandle, now: Duration, out: &mut Option<DelegationCommand>) -> bool {
        if !self.view.turn_active || self.view.refused {
            return false;
        }
        let due = now.saturating_add(INTERRUPT_GRACE);
        self.view.refused = true;
        self.view.interrupt_due = Some(due);
        *out = Some(DelegationCommand::Interrupt { call, due });
        true
    }

    fn finish(
        &mut self,
        call: DelegationHandle,
        turn: &str,
        now: Duration,
        out: &mut Option<DelegationCommand>,
    ) -> bool {
        if self.turn() != Some(turn) {
            return false;
        }
        if self.view.pending.as_ref().is_some_and(|pending| pending.turn == turn) {
            self.cancel(call, now, out);
        }
        self.turn.clear();
        self.view.turn_active = false;
        self.view.refused = false;
        self.view.interrupt_due = None;
        true
    }

    fn request(&mut self, call: DelegationHandle, work: W, out: &mut Option<DelegationCommand>) -> bool {
        if self.view.pending.is_some() {
            return false;
        }
        let Some(request) = self.next_request.checked_add(1) else {
            return false;
        };
        self.next_request = request;
        self.view.pending = Some(PendingTool {
            request,
            work,
            session_answer: false,
            cancelled: false,
            turn: self.turn.clone(),
            cancelled_at: None,
        });
        *out = Some(DelegationCommand::Dispatch { call, request });
        true
    }

    fn cancel(&mut self, call: DelegationHandle, now: Duration, out: &mut Option<DelegationCommand>) -> bool {
        let Some(pending) = self.view.pending.as_mut().filter(|pending| !pending.cancelled) else {
            return false;
        };
        pending.cancelled = true;
        pending.cancelled_at = Some(now);
        *out = Some(DelegationCommand::Cancel {
            call,
            request: pending.request,
        });
        true
    }

    fn settle(&mut self, call: DelegationHandle, request: u64, out: &mut Option<DelegationCommand>) -> bool {
        let Some(pending) = self.view.pending.as_ref().filter(|pending| pending.request == request) else {
            return false;
        };
        let current = pending.turn == self.turn;
        self.view.pending = None;
        if !current {
            return false;
        }
        self.view.answered = self.view.answered.saturating_add(1);
        *out = Some(DelegationCommand::Answer { call, request });
        true
    }
}

fn broken(field: &'static str, expected: &'static str, actual: &'static str) -> Result<(), Broken> {
    Err(Broken {
        field,
        expected,
        actual,
    })
}

impl<W: Copy> Reducer for Delegation<W> {
    type State = State<W>;
    type Event<'a> = DelegationEvent<'a, W>;
    type Commands = DelegationCommands;

    fn on_event(state: &mut State<W>, event: &DelegationEvent<'_, W>, now: Now, out: &mut DelegationCommands) {
        state.apply(*event, now.monotonic, &mut out.command);
    }

    fn on_tick(state: &mut State<W>, now: Now, out: &mut DelegationCommands) {
        if Self::next_deadline(state).is_some_and(|due| now.monotonic >= due)
            && let (Some(call), Some(pending)) = (state.view.handle, &state.view.pending)
        {
            state.settle(call, pending.request, &mut out.command);
        }
    }

    /// The interrupt deadline is enforced separately at the service's RPC fence.
    fn next_deadline(state: &State<W>) -> Option<Duration> {
        state
            .view
            .pending
            .as_ref()
            .and_then(|pending| pending.cancelled_at)
            .map(|at| at.saturating_add(INTERRUPT_GRACE))
    }

    fn check(state: &State<W>) -> Result<(), Broken> {
        let view = &state.view;
        if view.turn_active == state.turn.is_empty() {
            return broken("delegation.turn", "identity only while active", "mismatch");
        }
        if view.handle.is_none() && (view.turn_active || view.pending.is_some()) {
            return broken("delegation.handle", "unbound session idle", "turn or request held");
        }
        if view.refused != view.interrupt_due.is_some() || (view.refused && !view.turn_active) {
            return broken("delegation.refused", "one interrupt for the active turn", "mismatch");
        }
        if view
            .pending
            .as_ref()
            .is_some_and(|pending| pending.request > state.next_request)
        {
            return broken("delegation.pending", "issued request", "future ordinal");
        }
        if view
            .pending
            .as_ref()
            .is_some_and(|pending| pending.cancelled != pending.cancelled_at.is_some())
        {
            return broken(
                "delegation.cancelled",
                "time recorded for a cancelled request",
                "mismatch",
            );
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "delegation_tests.rs"]
mod tests;
