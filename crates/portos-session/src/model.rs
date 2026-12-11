//! In-process session observations and effects.
//!
//! Ported unchanged in shape from Echo's `echo-core-api` `session` module
//! (portos-echo 2b7f0efa, PR #625; the park and loop-hold events from
//! e96d9776). The [session reducer](crate::reducer) consumes
//! [`SessionEvent`]s and answers with [`SessionCommands`]; the bridge feeds
//! media-side facts back as [`SessionChange`]s inside [`SessionEvent::Run`].
//! Fields stay public and nothing is `#[non_exhaustive]`, so a harness that
//! re-exports these types keeps its exhaustive matches and struct literals.
use std::{
    num::NonZeroU64,
    time::{Duration, Instant},
};

/// A generation-checked slot for one session: a stale handle never matches a
/// reused slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionHandle {
    pub index: usize,
    pub generation: NonZeroU64,
}

/// A generation-checked slot for one session tool call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolCallHandle {
    pub index: usize,
    pub generation: NonZeroU64,
}

/// One observation a session reducer consumes.
pub enum SessionEvent {
    Wake {
        session: SessionHandle,
        opened: Instant,
        listen: Option<Duration>,
        max: Duration,
        response_due: Instant,
        reuse_call: bool,
    },
    CallOpened {
        session: SessionHandle,
    },
    CallCloseDue,
    CaptureEnded {
        session: SessionHandle,
    },
    ReplyStarted {
        session: SessionHandle,
    },
    ReplyEnded {
        session: SessionHandle,
    },
    ReplyPlayed {
        session: SessionHandle,
        output_stopped: bool,
    },
    ReplySettled {
        session: SessionHandle,
    },
    Deadline {
        session: SessionHandle,
        timer: SessionTimer,
    },
    ExplicitEnd {
        session: SessionHandle,
    },
    RunReleased {
        session: SessionHandle,
    },
    /// Keep the session's handle parked until `until` instead of ending it,
    /// while something it armed (a watch, for example) may still wake it.
    Parked {
        session: SessionHandle,
        until: Instant,
    },
    /// Withdraw the session's park.
    Unparked {
        session: SessionHandle,
    },
    /// Hold the run open past its ceiling for `until` from now, or release the
    /// hold with `None`, while a session loop still has ticks to deliver.
    LoopHold {
        session: SessionHandle,
        until: Option<Duration>,
    },
    Tool(SessionToolEvent),
    Turn(SessionTurnEvent),
    /// Additional playback observations available at the bridge's media fence.
    TurnObserved {
        turn: SessionTurnEvent,
        context: SessionTurnContext,
    },
    Run {
        session: SessionHandle,
        change: SessionChange,
    },
    Configure(SessionKnobs),
}

impl SessionEvent {
    /// The session this event concerns, if it names one.
    #[must_use]
    pub fn session(&self) -> Option<SessionHandle> {
        match *self {
            Self::Wake { session, .. }
            | Self::CallOpened { session }
            | Self::CaptureEnded { session }
            | Self::ReplyStarted { session }
            | Self::ReplyEnded { session }
            | Self::ReplyPlayed { session, .. }
            | Self::ReplySettled { session }
            | Self::Deadline { session, .. }
            | Self::ExplicitEnd { session }
            | Self::RunReleased { session }
            | Self::Parked { session, .. }
            | Self::Unparked { session }
            | Self::LoopHold { session, .. }
            | Self::Run { session, .. }
            | Self::Tool(SessionToolEvent::Started { session, .. } | SessionToolEvent::Ended { session, .. }) => {
                Some(session)
            }
            Self::Turn(ref turn) | Self::TurnObserved { ref turn, .. } => Some(turn.session()),
            Self::CallCloseDue | Self::Configure(_) => None,
        }
    }
}

/// The default wait for the user to start speaking: [`SessionKnobs::default`].
pub const SPEECH_START_EXPIRY: Duration = Duration::from_secs(20);

/// Tunables a harness supplies through [`SessionEvent::Configure`].
#[derive(Clone, Copy, Debug)]
pub struct SessionKnobs {
    pub expiry: Duration,
    pub local_cut: bool,
}

impl Default for SessionKnobs {
    fn default() -> Self {
        Self {
            expiry: SPEECH_START_EXPIRY,
            local_cut: true,
        }
    }
}

/// One speech, transcript, reply or dispatch fact within a session's turn.
pub enum SessionTurnEvent {
    SpeechStarted {
        session: SessionHandle,
    },
    SpeechStopped {
        session: SessionHandle,
    },
    Transcript {
        session: SessionHandle,
        text: String,
        whole: bool,
    },
    AssistantAudio {
        session: SessionHandle,
        audible: bool,
    },
    ReplyFrameHanded {
        session: SessionHandle,
        voiced: bool,
    },
    DispatchStarted {
        session: SessionHandle,
    },
    DispatchCompleted {
        session: SessionHandle,
        answered: bool,
    },
    DispatchWhileListening {
        session: SessionHandle,
    },
    EndDispatch {
        session: SessionHandle,
        farewell: bool,
    },
    BargeDue {
        session: SessionHandle,
        finished: bool,
    },
    ReplyMeasured {
        session: SessionHandle,
        cut: bool,
    },
    RunEnded {
        session: SessionHandle,
    },
}

impl SessionTurnEvent {
    /// The session this turn event belongs to.
    #[must_use]
    pub fn session(&self) -> SessionHandle {
        match *self {
            Self::SpeechStarted { session }
            | Self::SpeechStopped { session }
            | Self::Transcript { session, .. }
            | Self::AssistantAudio { session, .. }
            | Self::ReplyFrameHanded { session, .. }
            | Self::DispatchStarted { session }
            | Self::DispatchCompleted { session, .. }
            | Self::DispatchWhileListening { session }
            | Self::EndDispatch { session, .. }
            | Self::BargeDue { session, .. }
            | Self::ReplyMeasured { session, .. }
            | Self::RunEnded { session } => session,
        }
    }
}

/// Playback observations taken at the bridge's media fence.
#[derive(Clone, Copy, Default)]
pub struct SessionTurnContext {
    pub sounded: bool,
    pub voiced: bool,
    pub listening: bool,
}

/// What made the user's speech interrupt (barge in on) a reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BargeTrigger {
    UserTranscript,
    SpeechStarted,
}

impl BargeTrigger {
    /// The trigger's stable `snake_case` name for traces.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::UserTranscript => "user_transcript",
            Self::SpeechStarted => "speech_started",
        }
    }
}

/// A trace-worthy milestone a session reducer records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionMark {
    Latched {
        held: Duration,
        reason: &'static str,
        transcribed: bool,
    },
    Capped(&'static str),
    Lapsed(&'static str),
    BargeCut {
        turn: u32,
        trigger: BargeTrigger,
    },
    BargePassed {
        turn: u32,
        trigger: BargeTrigger,
        count: u32,
    },
    BargeRearmed {
        turn: u32,
        reason: &'static str,
    },
    BargeLeft {
        turn: u32,
        trigger: BargeTrigger,
    },
}

/// The wait whose deadline passed in [`SessionChange::WaitExpired`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionWait {
    Playback,
    Response,
    Ceiling,
    Listen,
}

/// Reply playback progress reported by the bridge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionPlayback {
    pub played_due: Option<Instant>,
    pub finished: bool,
    pub voiced: bool,
}

/// A change the bridge applies to a running session, carried by
/// [`SessionEvent::Run`].
///
/// `CutSettled { receipt_owed }` says whether the cut reply still owes the
/// user a receipt once its `Play` settles.
#[derive(Clone, Copy)]
pub enum SessionChange {
    AdmitResponse(Instant),
    ResponseDue(Instant),
    CaptureStarted,
    Resume {
        preserve_dispatch: bool,
    },
    Listen(Duration),
    ConfigureTools {
        listen: Option<Duration>,
        max: Duration,
    },
    RenewIdle,
    Cut,
    CutSettled {
        receipt_owed: bool,
    },
    CutPlayed,
    Playback(SessionPlayback),
    WaitExpired {
        wait: SessionWait,
        due: Option<Instant>,
        voiced: bool,
        listening: bool,
    },
    BeginClose {
        mouth_drained: bool,
    },
    FinishClose {
        mouth_drained: bool,
    },
}

/// The session deadlines a reducer schedules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionTimer {
    Listen,
    Response,
    RunCeiling,
    SpeechLatch,
    Barge,
    Playback,
}

/// Where a session stands in its follow-up turns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowUp {
    First,
    Replied,
    Unanswered,
}

/// A read-only projection of the session's phase and next deadline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "a read-only projection of independent session phase flags"
)]
pub struct SessionView {
    pub session: Option<SessionHandle>,
    pub closing: bool,
    pub speaking: bool,
    pub microphone_finished: bool,
    pub accepts_reply_audio: bool,
    pub idle_deadline: Option<Instant>,
    pub next_deadline: Option<(Instant, SessionTimer)>,
}

/// An effect a session reducer asks the harness to perform.
#[derive(PartialEq, Eq)]
pub enum SessionCommand {
    OpenCall {
        session: SessionHandle,
    },
    CloseCall,
    StartCapture {
        session: SessionHandle,
    },
    StopCapture {
        session: SessionHandle,
    },
    EndSession {
        session: SessionHandle,
    },
    CutReply {
        session: SessionHandle,
        trigger: Option<BargeTrigger>,
    },
    Tool(SessionToolDecision),
}

/// Why a session event could not be applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionError {
    Input,
    Control,
    Deadline,
    Playback,
}

/// What applying a session event did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionOutcome {
    Applied,
    Played(bool),
    DeadlineReached(bool),
    Held,
    Released,
    FinishReply,
    WaitExpired,
    Unanswered,
}

/// The session tool the model called: extend the session, end it, or bad arguments.
#[derive(Clone, Copy)]
pub enum SessionToolAction {
    Extend { seconds: u64 },
    End,
    Invalid,
}

/// A session tool call starting or ending.
#[derive(Clone, Copy)]
pub enum SessionToolEvent {
    Started {
        session: SessionHandle,
        tool: ToolCallHandle,
        action: SessionToolAction,
    },
    Ended {
        session: SessionHandle,
        tool: ToolCallHandle,
    },
}

/// The reducer's answer to a session tool call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionToolDecision {
    Extended {
        tool: ToolCallHandle,
        deadline_ms: u64,
        capped: bool,
    },
    Ending {
        tool: ToolCallHandle,
        duplicate: bool,
    },
    Refused {
        tool: ToolCallHandle,
        reason: SessionToolRefusal,
    },
}

/// Why a session tool call was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionToolRefusal {
    InvalidArguments,
    Inactive,
    Closing,
}

/// The reducer's output for one event: up to two effects in order, the text of
/// a cut reply, and the outcome.
#[derive(Default)]
pub struct SessionCommands {
    pub effects: [Option<SessionCommand>; 2],
    pub cut_text: String,
    pub outcome: Option<Result<SessionOutcome, SessionError>>,
}

impl SessionCommands {
    /// Take the next effect in order, shifting the second into the first slot.
    pub fn take_effect(&mut self) -> Option<SessionCommand> {
        let next = self.effects[1].take();
        std::mem::replace(&mut self.effects[0], next)
    }
}

#[cfg(test)]
#[path = "model_tests.rs"]
mod tests;
