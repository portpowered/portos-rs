//! The assistant state, session origin and end reason a voice device reports
//! to Port OS.
//!
//! Ported from Echo's `echo-contracts` `endpoint` module (portos-echo
//! 2b7f0efa), where they serialize as `UPPERCASE` strings. Echo derives only
//! `Serialize`; these also derive `Deserialize` so a harness or a test peer can
//! read them back. The report and reply envelopes that carry them stay with
//! each device's plugin contract.
use serde::{Deserialize, Serialize};

/// What the assistant is doing, as a device reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum AssistantState {
    Idle,
    Listening,
    Thinking,
    Speaking,
    Muted,
}

impl AssistantState {
    /// Listening, thinking and speaking describe an active session.
    #[must_use]
    pub fn active(self) -> bool {
        matches!(self, Self::Listening | Self::Thinking | Self::Speaking)
    }
}

/// Who started a session: the local wake word or a remote request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum SessionOrigin {
    Wake,
    Remote,
}

impl SessionOrigin {
    /// The origin as it is spelled on the wire.
    #[must_use]
    pub fn wire(self) -> &'static str {
        match self {
            Self::Wake => "WAKE",
            Self::Remote => "REMOTE",
        }
    }
}

/// Why a session ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum EndedReason {
    User,
    Timeout,
    Muted,
    Completed,
    Remote,
    Error,
}

/// Whether `id` can name a session: not blank, and at most `max_chars`
/// characters. The assistant-session interface allows
/// [`MAX_SESSION_ID`](crate::MAX_SESSION_ID); a plugin may set a lower limit.
#[must_use]
pub fn valid_session_id(id: &str, max_chars: usize) -> bool {
    !id.trim().is_empty() && id.chars().count() <= max_chars
}

#[cfg(test)]
#[path = "assistant_tests.rs"]
mod tests;
