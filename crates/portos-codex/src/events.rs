//! The notifications a harness acts on between calls, typed.
use crate::protocol::KnownNotification;
use portos_jsonrpc::Message;
use serde_json::Value;
use std::fmt;

/// One app-server notification a harness acts on, with when the app server
/// emitted it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodexEvent {
    pub kind: EventKind,
    /// The envelope's `emittedAtMs`: Unix milliseconds when the app server
    /// emitted the notification. Older app servers leave it out.
    pub emitted_at_ms: Option<i64>,
}

/// What happened. Transcript text is left out of `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub enum EventKind {
    /// A finished line of a realtime call's transcript, by `role`
    /// (`user` or `assistant`).
    TranscriptDone {
        thread_id: String,
        role: String,
        text: String,
    },
    /// The realtime call ended, by `thread/realtime/stop` or the server.
    CallClosed { thread_id: String, reason: Option<String> },
    /// A sign-in started by `account/login/start` finished.
    LoginCompleted {
        login_id: Option<String>,
        success: bool,
        error: Option<String>,
    },
}

impl fmt::Debug for EventKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TranscriptDone { thread_id, role, text } => f
                .debug_struct("TranscriptDone")
                .field("thread_id", thread_id)
                .field("role", role)
                .field("text_bytes", &text.len())
                .finish(),
            Self::CallClosed { thread_id, reason } => f
                .debug_struct("CallClosed")
                .field("thread_id", thread_id)
                .field("reason", reason)
                .finish(),
            Self::LoginCompleted {
                login_id,
                success,
                error,
            } => f
                .debug_struct("LoginCompleted")
                .field("login_id", login_id)
                .field("success", success)
                .field("error", &error.as_ref().map(|_| "<redacted>"))
                .finish(),
        }
    }
}

impl CodexEvent {
    /// Project a notification into an event; `None` for every other message,
    /// including notifications whose parameters do not match the schema.
    #[must_use]
    pub fn from_message(message: &Message) -> Option<Self> {
        let Message::Notification { raw, .. } = message else {
            return None;
        };
        Self::from_envelope(raw)
    }

    /// Project a raw notification envelope (`{"method", "params", "emittedAtMs"}`).
    #[must_use]
    pub fn from_envelope(raw: &Value) -> Option<Self> {
        let kind = match serde_json::from_value::<KnownNotification>(raw.clone()).ok()? {
            KnownNotification::TranscriptDone(done) => EventKind::TranscriptDone {
                thread_id: done.thread_id,
                role: done.role,
                text: done.text,
            },
            KnownNotification::Closed(closed) => EventKind::CallClosed {
                thread_id: closed.thread_id,
                reason: closed.reason,
            },
            KnownNotification::LoginCompleted(login) => EventKind::LoginCompleted {
                login_id: login.login_id,
                success: login.success,
                error: login.error,
            },
            _ => return None,
        };
        Some(Self {
            kind,
            emitted_at_ms: emitted_at_ms(raw),
        })
    }
}

/// The envelope's `emittedAtMs`, when the app server sent one.
#[must_use]
pub fn emitted_at_ms(raw: &Value) -> Option<i64> {
    raw.get("emittedAtMs").and_then(Value::as_i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use portos_jsonrpc::decode_value;
    use serde_json::json;

    fn event(raw: Value) -> Option<CodexEvent> {
        CodexEvent::from_message(&decode_value::<portos_jsonrpc::Codex>(raw).unwrap())
    }

    #[test]
    fn transcript_close_and_login_notifications_become_events() {
        let done = json!({"method": "thread/realtime/transcript/done", "emittedAtMs": 1_234,
            "params": {"threadId": "t", "role": "user", "text": "hi"}});
        assert_eq!(
            event(done),
            Some(CodexEvent {
                kind: EventKind::TranscriptDone {
                    thread_id: "t".into(),
                    role: "user".into(),
                    text: "hi".into()
                },
                emitted_at_ms: Some(1_234),
            })
        );
        let closed = json!({"method": "thread/realtime/closed", "params": {"threadId": "t", "reason": null}});
        assert_eq!(
            event(closed).map(|event| (event.kind, event.emitted_at_ms)),
            Some((
                EventKind::CallClosed {
                    thread_id: "t".into(),
                    reason: None
                },
                None
            ))
        );
        let login = json!({"method": "account/login/completed", "emittedAtMs": 7,
            "params": {"loginId": "l", "success": false, "error": "denied"}});
        assert_eq!(
            event(login).map(|event| event.kind),
            Some(EventKind::LoginCompleted {
                login_id: Some("l".into()),
                success: false,
                error: Some("denied".into())
            })
        );
    }

    #[test]
    fn other_and_malformed_notifications_and_replies_are_not_events() {
        let started = json!({"method": "thread/realtime/started", "params": {"threadId": "t", "version": "v3"}});
        assert_eq!(event(started), None);
        assert_eq!(event(json!({"method": "item/started", "params": {}})), None);
        assert_eq!(event(json!({"method": "thread/realtime/closed", "params": {}})), None);
        assert_eq!(event(json!({"id": 1, "result": {}})), None);
        assert_eq!(
            event(json!({"id": 2, "method": "thread/realtime/closed", "params": {"threadId": "t"}})),
            None
        );
    }

    #[test]
    fn debug_leaves_out_transcript_text_and_login_errors() {
        let transcript = EventKind::TranscriptDone {
            thread_id: "t".into(),
            role: "user".into(),
            text: "private words".into(),
        };
        assert!(!format!("{transcript:?}").contains("private"));
        let login = EventKind::LoginCompleted {
            login_id: None,
            success: false,
            error: Some("private reason".into()),
        };
        assert!(!format!("{login:?}").contains("private"));
    }
}
