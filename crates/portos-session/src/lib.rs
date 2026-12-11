//! Voice and assistant session vocabulary shared by Port OS harnesses, and
//! the pure reducers that run a session and its delegated turns.
//!
//! The reducers own no I/O, task or transport: each implements
//! [`portos_types::Reducer`], and the harness keeps the clock and carries out
//! their commands.
//!
//! - [`model`]: the in-process session model. A reducer consumes
//!   [`SessionEvent`]s (wakes, turn facts, tool calls and the bridge's
//!   [`SessionChange`]s) and answers with [`SessionCommands`].
//! - [`reducer`]: the session reducer, [`Session`]: the run's lifetime, turn
//!   and cut policy, deadlines and session-tool grants.
//! - [`delegation`]: a delegated turn and its one pending tool request, with
//!   the [`Delegation`] reducer.
//! - [`assistant`]: the [`AssistantState`], [`SessionOrigin`] and
//!   [`EndedReason`] a device reports, and session id validation.
//! - [`assistant_session`]: the assistant-session interface messages
//!   ([`StartSession`], [`EndSession`], their replies and [`SessionEnded`]).
pub mod assistant;
pub mod assistant_session;
pub mod delegation;
pub mod model;
pub mod reducer;

pub use assistant::{AssistantState, EndedReason, SessionOrigin, valid_session_id};
pub use assistant_session::{
    Delivery, EndSession, EndSessionReply, MAX_CONTEXT_BYTES, MAX_SESSION_ID, SessionEnded, StartSession,
    StartSessionReply, WhenActive,
};
pub use delegation::Delegation;
pub use model::{
    BargeTrigger, FollowUp, SPEECH_START_EXPIRY, SessionChange, SessionCommand, SessionCommands, SessionError,
    SessionEvent, SessionHandle, SessionKnobs, SessionMark, SessionOutcome, SessionPlayback, SessionTimer,
    SessionToolAction, SessionToolDecision, SessionToolEvent, SessionToolRefusal, SessionTurnContext, SessionTurnEvent,
    SessionView, SessionWait, ToolCallHandle,
};
pub use reducer::Session;
