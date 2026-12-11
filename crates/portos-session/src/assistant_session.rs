//! The assistant-session 1.0 interface messages: `start-session`,
//! `end-session`, their responses and the `session-ended` event.
//!
//! Ported from Echo's `echo-contracts` `endpoint` session module (portos-echo
//! 79be5676), wire unchanged. Echo derives only the direction it uses; the
//! replies here also derive `Deserialize` so a harness or a test peer can read
//! them back. The report and reply envelopes that carry them stay with each
//! device's plugin contract.
use crate::assistant::{AssistantState, EndedReason, SessionOrigin, valid_session_id};
use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use serde_json::{Map, Value};

/// Session ids are at most 128 characters on the wire.
pub const MAX_SESSION_ID: usize = 128;
/// A `start-session` `context` is at most this many bytes of compact JSON.
pub const MAX_CONTEXT_BYTES: usize = 8_192;
/// A `start-session` `initialText` is 1 to this many characters.
pub const MAX_INITIAL_TEXT: usize = 2_000;
/// A `start-session` `reason` is 1 to this many characters.
pub const MAX_REASON: usize = 200;

/// `start-session`: begin a conversation, with or without a first turn.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StartSession {
    #[serde(default, deserialize_with = "initial_text")]
    pub initial_text: Option<String>,
    #[serde(default = "listen_by_default")]
    pub listen: bool,
    #[serde(deserialize_with = "reason")]
    pub reason: String,
    #[serde(default, deserialize_with = "context")]
    pub context: Option<Map<String, Value>>,
    #[serde(default)]
    pub when_active: WhenActive,
}

/// What `start-session` does while a session is already active: deliver its
/// text to that session, or refuse as busy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum WhenActive {
    #[default]
    Deliver,
    Refuse,
}

fn context<'de, D: Deserializer<'de>>(data: D) -> Result<Option<Map<String, Value>>, D::Error> {
    let object = Map::deserialize(data).map_err(|error| D::Error::custom(format_args!("invalid context: {error}")))?;
    let compact = serde_json::to_vec(&object).map_err(D::Error::custom)?;
    if compact.len() > MAX_CONTEXT_BYTES {
        return Err(D::Error::custom("context must be at most 8192 bytes of compact JSON"));
    }
    Ok(Some(object))
}

fn initial_text<'de, D: Deserializer<'de>>(data: D) -> Result<Option<String>, D::Error> {
    let text = String::deserialize(data)?;
    let length = text.chars().count();
    if length == 0 || length > MAX_INITIAL_TEXT {
        return Err(D::Error::custom("initialText must be 1 to 2000 characters"));
    }
    Ok(Some(text))
}

fn reason<'de, D: Deserializer<'de>>(data: D) -> Result<String, D::Error> {
    let text = String::deserialize(data)?;
    let length = text.chars().count();
    if length == 0 || length > MAX_REASON {
        return Err(D::Error::custom("reason must be 1 to 200 characters"));
    }
    Ok(text)
}

fn listen_by_default() -> bool {
    true
}

/// `end-session`: end the named session at once.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EndSession {
    pub session_id: String,
}

impl EndSession {
    /// Whether the id can name a session: not blank, at most [`MAX_SESSION_ID`] characters.
    #[must_use]
    pub fn valid(&self) -> bool {
        valid_session_id(&self.session_id, MAX_SESSION_ID)
    }
}

/// The `start-session-response` body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartSessionReply {
    pub session_id: String,
    pub state: AssistantState,
    pub delivery: Delivery,
}

/// Whether `start-session` started a session or delivered its text to the
/// active one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Delivery {
    Started,
    Delivered,
}

impl StartSessionReply {
    /// A new session was started.
    #[must_use]
    pub fn admitted(session_id: &str, state: AssistantState) -> Self {
        Self::with_delivery(session_id, state, Delivery::Started)
    }

    /// The text went to the session already active.
    #[must_use]
    pub fn delivered(session_id: &str, state: AssistantState) -> Self {
        Self::with_delivery(session_id, state, Delivery::Delivered)
    }

    fn with_delivery(session_id: &str, state: AssistantState, delivery: Delivery) -> Self {
        Self {
            session_id: session_id.into(),
            state,
            delivery,
        }
    }
}

/// The state after end-session: IDLE unless the microphone latch is set.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndSessionReply {
    pub state: AssistantState,
}

impl EndSessionReply {
    #[must_use]
    pub fn closed(muted: bool) -> Self {
        Self {
            state: if muted {
                AssistantState::Muted
            } else {
                AssistantState::Idle
            },
        }
    }
}

/// The `session-ended` event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionEnded {
    pub session_id: String,
    pub origin: SessionOrigin,
    pub reason: EndedReason,
    /// RFC 3339, within 300 s of Port OS time.
    pub ended_at: String,
}

#[cfg(test)]
#[path = "assistant_session_tests.rs"]
mod tests;
