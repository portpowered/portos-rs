//! Pure lifecycle of the controller's admitted voice run: the session reducer.
//!
//! Ported from Echo's `echo-sub-session` (portos-echo e96d9776). [`Session`]
//! consumes [`SessionEvent`]s and answers with [`SessionCommands`]; the
//! harness keeps the capture, the call, playback and every task handle.
use crate::model::{
    FollowUp, SessionChange, SessionCommand, SessionCommands, SessionError, SessionEvent, SessionHandle, SessionKnobs,
    SessionMark, SessionOutcome, SessionPlayback, SessionTurnContext, SessionView, SessionWait,
};
use portos_types::{Broken, Now, Reducer};
use std::time::{Duration, Instant};

mod barge;
mod dispatch;
mod run;
mod turn;
mod wait;

#[cfg(test)]
mod receipt_tests;
pub use barge::{BARGE_QUIET, BARGE_WINDOW};
use run::Run;
pub use wait::{HANDBACK_GRACE, QUIET_HANDBACK_GRACE};

#[derive(Debug)]
pub struct State {
    epoch: Instant,
    run: Option<Run>,
    idle_deadline: Option<Instant>,
    parked: Option<(SessionHandle, Instant)>,
    park_epoch: u64,
    knobs: SessionKnobs,
}

/// The session reducer. Its commands are the effects in [`SessionCommands`]:
/// start and stop capture, end the session, cut the reply, open and close the
/// call, and the session tool decision.
pub struct Session;

impl Reducer for Session {
    type State = State;
    type Event<'a> = SessionEvent;
    type Commands = SessionCommands;

    fn on_event(state: &mut State, event: &SessionEvent, now: Now, out: &mut SessionCommands) {
        out.outcome = Some(match *event {
            SessionEvent::Configure(knobs) if state.run.is_none() => {
                state.knobs = knobs;
                Ok(SessionOutcome::Applied)
            }
            SessionEvent::CallCloseDue if state.run.is_none() => {
                out.effects[0] = Some(SessionCommand::CloseCall);
                Ok(SessionOutcome::Applied)
            }
            SessionEvent::Wake {
                session,
                opened,
                listen,
                max,
                response_due,
                reuse_call,
            } if state.run.is_none() => state.wake(
                session,
                (opened, listen, max, response_due),
                reuse_call,
                now.monotonic,
                out,
            ),
            SessionEvent::RunReleased { session } if state.is_active(session) => {
                state.run = None;
                state.idle_deadline = None;
                out.effects[0] = Some(SessionCommand::StopCapture { session });
                Ok(SessionOutcome::Applied)
            }
            SessionEvent::Parked { session, until } if state.can_park(session) => {
                if state.parked.is_none() {
                    state.park_epoch = state.park_epoch.saturating_add(1);
                }
                state.parked = Some((session, until));
                Ok(SessionOutcome::Applied)
            }
            SessionEvent::Unparked { session } if state.parked.is_some_and(|(owner, _)| owner == session) => {
                state.parked = None;
                Ok(SessionOutcome::Applied)
            }
            _ => state.step_run(event, now.monotonic, out),
        });
    }

    fn next_deadline(state: &State) -> Option<Duration> {
        let (deadline, _) = state.view().next_deadline?;
        Some(deadline.saturating_duration_since(state.epoch))
    }

    fn check(state: &State) -> Result<(), Broken> {
        if state.idle_deadline.is_some() {
            let expected = match &state.run {
                None => "absent without active run",
                Some(run) if run.closing() => "absent while closing",
                Some(_) => return Ok(()),
            };
            return Err(Broken {
                field: "session.idle_deadline",
                expected,
                actual: "present",
            });
        }
        Ok(())
    }
}

impl State {
    #[must_use]
    pub fn new(epoch: Instant) -> Self {
        Self {
            epoch,
            run: None,
            idle_deadline: None,
            parked: None,
            park_epoch: 0,
            knobs: SessionKnobs::default(),
        }
    }

    fn step_run(
        &mut self,
        event: &SessionEvent,
        offset: Duration,
        out: &mut SessionCommands,
    ) -> Result<SessionOutcome, SessionError> {
        let session = event.session().ok_or(SessionError::Control)?;
        let run = self
            .run
            .as_mut()
            .filter(|run| run.handle == session)
            .ok_or(SessionError::Control)?;
        let now = run.epoch.checked_add(offset).ok_or(SessionError::Deadline)?;
        let idle = &mut self.idle_deadline;
        match event {
            SessionEvent::Run { change, .. } => run.apply(*change, idle, self.knobs, now, out),
            SessionEvent::Tool(change) => run.tool_event(*change, idle, now, out),
            SessionEvent::Turn(turn) => {
                let context = SessionTurnContext {
                    sounded: run.playback.voiced,
                    voiced: run.playback.voiced,
                    listening: idle.is_some(),
                };
                run.observe_turn(turn, context, idle, self.knobs, now, out)
            }
            SessionEvent::TurnObserved { turn, context } => {
                run.observe_turn(turn, *context, idle, self.knobs, now, out)
            }
            _ => run.lifecycle(event, *idle, self.knobs, now),
        }
    }

    #[must_use]
    pub fn ending(&self) -> bool {
        self.run.as_ref().is_some_and(Run::ending)
    }

    #[must_use]
    pub fn granted(&self) -> Option<Instant> {
        self.run.as_ref().and_then(Run::granted)
    }

    fn wake(
        &mut self,
        session: SessionHandle,
        (opened, listen, max, response_due): (Instant, Option<Duration>, Duration, Instant),
        reuse_call: bool,
        offset: Duration,
        out: &mut SessionCommands,
    ) -> Result<SessionOutcome, SessionError> {
        let now = self.epoch.checked_add(offset).ok_or(SessionError::Deadline)?;
        let ceiling = opened.checked_add(max).ok_or(SessionError::Deadline)?;
        let mut run = Run::new(session, self.epoch, ceiling, now, response_due, reuse_call);
        run.configure_tools(listen, max, now);
        self.run = Some(run);
        out.effects = [
            Some(SessionCommand::StartCapture { session }),
            (!reuse_call).then_some(SessionCommand::OpenCall { session }),
        ];
        Ok(SessionOutcome::Applied)
    }

    fn is_active(&self, session: SessionHandle) -> bool {
        self.run.as_ref().is_some_and(|run| run.handle == session)
    }

    #[must_use]
    pub fn view(&self) -> SessionView {
        SessionView {
            session: self.run.as_ref().map(|run| run.handle),
            closing: self.run.as_ref().is_some_and(Run::closing),
            speaking: self.run.as_ref().is_some_and(Run::speaking),
            microphone_finished: self.run.as_ref().is_some_and(Run::microphone_finished),
            accepts_reply_audio: self.idle_deadline.is_none() && self.run.as_ref().is_some_and(Run::accepts_audio),
            idle_deadline: self.idle_deadline,
            next_deadline: self
                .run
                .as_ref()
                .filter(|run| !run.call_opening)
                .and_then(|run| run.next_deadline(self.idle_deadline, self.knobs)),
        }
    }

    #[must_use]
    pub fn cutting(&self) -> bool {
        self.run.as_ref().is_some_and(Run::cutting)
    }

    #[must_use]
    pub fn retired(&self) -> bool {
        self.run.as_ref().is_some_and(Run::retired)
    }

    #[must_use]
    pub fn stale(&self) -> bool {
        self.run.as_ref().is_some_and(|run| run.turn.stale || run.retired())
    }

    #[must_use]
    pub fn dispatch_in_flight(&self) -> bool {
        self.run.as_ref().is_some_and(|run| run.turn.dispatch.in_flight())
    }

    #[must_use]
    pub fn dispatch_waiting(&self) -> bool {
        self.run.as_ref().is_some_and(|run| run.turn.dispatch.waiting())
    }

    #[must_use]
    pub fn dispatch_held(&self) -> bool {
        self.run.as_ref().is_some_and(|run| run.turn.dispatch.held())
    }

    pub fn take_marks(&mut self) -> Vec<SessionMark> {
        self.run.as_mut().map_or_else(Vec::new, |run| run.turn.take_marks())
    }

    #[must_use]
    pub fn barge_pending(&self) -> bool {
        self.run.as_ref().is_some_and(|run| run.turn.barge_pending())
    }

    #[must_use]
    pub fn barge_due(&self, now: Instant, finished: bool) -> Option<Instant> {
        let run = self.run.as_ref()?;
        run.turn.barge_due(run.epoch, now, finished)
    }

    #[must_use]
    pub fn reply_wait(&self, played: Option<Instant>, finished: bool, voiced: bool) -> (Option<Instant>, SessionWait) {
        self.run.as_ref().map_or((None, SessionWait::Playback), |run| {
            run.reply_wait(played, finished, voiced, self.knobs)
        })
    }

    #[must_use]
    pub fn playback_matches(&self, playback: SessionPlayback) -> bool {
        self.run.as_ref().is_some_and(|run| run.playback == playback)
    }

    #[must_use]
    pub fn listening_wait(&self, idle: Instant) -> (Option<Instant>, SessionWait) {
        self.run
            .as_ref()
            .map_or((None, SessionWait::Listen), |run| run.listening_wait(idle, self.knobs))
    }

    #[must_use]
    pub fn has_played(&self) -> bool {
        self.run.as_ref().is_some_and(Run::has_played)
    }

    #[must_use]
    pub fn pending_cut_receipts(&self) -> usize {
        self.run.as_ref().map_or(0, Run::pending_cut_receipts)
    }

    #[must_use]
    pub fn complete(&self, stopped: bool, mouth_drained: bool) -> bool {
        self.run
            .as_ref()
            .is_some_and(|run| run.complete(stopped, mouth_drained))
    }

    #[must_use]
    pub fn ready_to_close(&self, stopped: bool, mouth_drained: bool) -> bool {
        self.run
            .as_ref()
            .is_some_and(|run| run.ready_to_close(stopped, mouth_drained))
    }

    /// # Errors
    /// The run has no admitted response window, or the resulting deadline overflows.
    pub fn replacement_deadline(&self, now: Instant) -> Result<Instant, SessionError> {
        self.run
            .as_ref()
            .ok_or(SessionError::Control)?
            .replacement_deadline(now)
    }

    #[must_use]
    pub fn run_ceiling(&self) -> Option<Instant> {
        self.run.as_ref().and_then(Run::effective_ceiling)
    }

    #[must_use]
    pub fn loop_hold(&self) -> Option<Instant> {
        self.run.as_ref().and_then(|run| run.loop_hold)
    }

    #[must_use]
    pub fn follow_up(&self) -> FollowUp {
        self.run.as_ref().map_or(FollowUp::First, |run| run.follow_up)
    }
}

impl Run {
    fn lifecycle(
        &mut self,
        event: &SessionEvent,
        idle: Option<Instant>,
        knobs: SessionKnobs,
        now: Instant,
    ) -> Result<SessionOutcome, SessionError> {
        match *event {
            SessionEvent::CallOpened { .. } if self.call_opening => self.call_opening = false,
            SessionEvent::CaptureEnded { .. } => self.microphone_ended(),
            SessionEvent::ReplyPlayed { output_stopped, .. } => {
                return self.played(output_stopped).map(SessionOutcome::Played);
            }
            _ if self.closing() || self.call_opening => return Err(SessionError::Control),
            SessionEvent::ReplyStarted { .. } => {
                self.reply_started();
                self.turn.dispatch.spoke();
            }
            SessionEvent::ReplyEnded { .. } if self.turn.dispatch.answered() => return Ok(SessionOutcome::FinishReply),
            SessionEvent::ReplyEnded { .. } => (),
            SessionEvent::ReplySettled { .. } => self.follow_up = FollowUp::Replied,
            SessionEvent::ExplicitEnd { .. } => self.request_end(),
            SessionEvent::LoopHold { until, .. } if !self.ending() => {
                self.loop_hold = until.and_then(|remaining| now.checked_add(remaining));
            }
            SessionEvent::Deadline { timer, .. } => {
                let reached = self
                    .next_deadline(idle, knobs)
                    .is_some_and(|(due, next)| next == timer && now >= due);
                return Ok(SessionOutcome::DeadlineReached(reached));
            }
            _ => return Err(SessionError::Control),
        }
        Ok(SessionOutcome::Applied)
    }

    fn apply(
        &mut self,
        change: SessionChange,
        idle: &mut Option<Instant>,
        knobs: SessionKnobs,
        now: Instant,
        out: &mut SessionCommands,
    ) -> Result<SessionOutcome, SessionError> {
        match change {
            SessionChange::FinishClose { mouth_drained } => self.finish_close(mouth_drained)?,
            _ if self.closing() => return Err(closing_error(change)),
            SessionChange::AdmitResponse(due) => {
                self.admit_response(due, now)?;
                self.response_due = due;
            }
            SessionChange::ResponseDue(due) => self.response_due = due,
            SessionChange::CaptureStarted => self.microphone_started(),
            SessionChange::Resume { preserve_dispatch } => {
                self.resume()?;
                *idle = None;
                self.turn.resume(preserve_dispatch);
                self.playback = SessionPlayback::default();
                self.playback_observed = now;
            }
            SessionChange::Listen(timeout) => *idle = Some(self.listen_after_reply(timeout, now)?),
            SessionChange::ConfigureTools { listen, max } => self.configure_tools(listen, max, now),
            SessionChange::RenewIdle => self.renew_idle(idle, now),
            SessionChange::Cut => self.cut(),
            SessionChange::CutSettled { receipt_owed } => self.cut_settled(receipt_owed),
            SessionChange::CutPlayed => self.cut_played(),
            SessionChange::Playback(playback) => {
                self.playback = playback;
                self.playback_observed = now;
            }
            SessionChange::WaitExpired {
                wait,
                due,
                voiced,
                listening,
            } => {
                return Ok(self.wait_expired((wait, due, listening), voiced, *idle, knobs, now));
            }
            SessionChange::BeginClose { mouth_drained } => {
                self.begin_close(mouth_drained)?;
                *idle = None;
                out.effects[0] = Some(SessionCommand::EndSession { session: self.handle });
            }
        }
        Ok(SessionOutcome::Applied)
    }
}

fn closing_error(change: SessionChange) -> SessionError {
    match change {
        SessionChange::Listen(_) => SessionError::Input,
        SessionChange::BeginClose { .. } => SessionError::Playback,
        _ => SessionError::Control,
    }
}
