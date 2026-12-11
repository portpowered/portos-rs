//! Voice and assistant session vocabulary shared by Port OS harnesses.
//!
//! Types only, with their pure helpers: no reducer, timers, cron or
//! delegation policy lives here.
//!
//! - [`model`]: the in-process session model. A reducer consumes
//!   [`SessionEvent`]s (wakes, turn facts, tool calls and the bridge's
//!   [`SessionChange`]s) and answers with [`SessionCommands`].
//! - [`assistant`]: the [`AssistantState`], [`SessionOrigin`] and
//!   [`EndedReason`] a device reports, and session id validation.
//! - [`assistant_session`]: the assistant-session interface messages
//!   ([`StartSession`], [`EndSession`], their replies and [`SessionEnded`]).
pub mod assistant;
pub mod assistant_session;
pub mod model;

pub use assistant::{AssistantState, EndedReason, SessionOrigin, valid_session_id};
pub use assistant_session::{
    Delivery, EndSession, EndSessionReply, MAX_CONTEXT_BYTES, MAX_SESSION_ID, SessionEnded, StartSession,
    StartSessionReply, WhenActive,
};
pub use model::{
    BargeTrigger, FollowUp, SPEECH_START_EXPIRY, SessionChange, SessionCommand, SessionCommands, SessionError,
    SessionEvent, SessionHandle, SessionKnobs, SessionMark, SessionOutcome, SessionPlayback, SessionTimer,
    SessionToolAction, SessionToolDecision, SessionToolEvent, SessionToolRefusal, SessionTurnContext, SessionTurnEvent,
    SessionView, SessionWait, ToolCallHandle,
};
