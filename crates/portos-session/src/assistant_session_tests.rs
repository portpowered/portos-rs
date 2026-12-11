use super::*;
use serde_json::{from_value, json, to_value};

#[test]
fn start_session_context_round_trips() {
    let body = json!({"reason":"r","initialText":"t","context":{"kind":"alarm"}});
    let start: StartSession = from_value(body).unwrap();
    assert_eq!(start.reason, "r");
    assert_eq!(start.initial_text.as_deref(), Some("t"));
    assert!(start.listen);
    assert_eq!(start.context.unwrap()["kind"], "alarm");
    assert_eq!(start.when_active, WhenActive::Deliver);
}

#[test]
fn start_session_context_at_8_kib_decodes() {
    // JSON counts UTF-8 bytes and quotes/escaping, including the braces and key.
    let context = json!({"text":format!("{}a\"", "é".repeat(4089))});
    assert_eq!(context.to_string().len(), MAX_CONTEXT_BYTES);
    let start: StartSession = from_value(json!({"reason":"r","context":context})).unwrap();
    assert_eq!(Value::Object(start.context.unwrap()), context);
}

#[test]
fn start_session_context_over_8_kib_refused() {
    let context = json!({"text":"a".repeat(8182)});
    assert_eq!(context.to_string().len(), MAX_CONTEXT_BYTES + 1);
    assert_start_refused(json!({"reason":"r","context":context}), "context");
}

#[test]
fn start_session_context_must_be_object() {
    for context in [json!([1]), json!("text"), Value::Null] {
        assert_start_refused(json!({"reason":"r","context":context}), "context");
    }
}

#[test]
fn start_session_when_active_refuse_decodes() {
    let start: StartSession = from_value(json!({"reason":"r","whenActive":"REFUSE"})).unwrap();
    assert_eq!(start.when_active, WhenActive::Refuse);
    assert_start_refused(json!({"reason":"r","whenActive":"refuse"}), "refuse");
}

#[test]
fn start_session_text_and_reason_lengths_are_bounded() {
    let longest = "é".repeat(MAX_INITIAL_TEXT);
    let start: StartSession = from_value(json!({"reason":"r","initialText":longest,"listen":false})).unwrap();
    assert!(!start.listen);
    assert_start_refused(json!({"reason":"r","initialText":""}), "initialText");
    assert_start_refused(
        json!({"reason":"r","initialText":"a".repeat(MAX_INITIAL_TEXT + 1)}),
        "initialText",
    );
    assert!(from_value::<StartSession>(json!({"reason":"é".repeat(MAX_REASON)})).is_ok());
    assert_start_refused(json!({"reason":""}), "reason");
    assert_start_refused(json!({"reason":"a".repeat(MAX_REASON + 1)}), "reason");
    assert_start_refused(json!({}), "reason");
}

#[test]
fn start_session_unknown_key_refused() {
    assert_start_refused(json!({"reason":"r","foo":1}), "foo");
}

fn assert_start_refused(body: Value, expected: &str) {
    let result = from_value::<StartSession>(body);
    assert!(
        matches!(&result, Err(error) if error.to_string().contains(expected)),
        "expected start-session refusal containing {expected:?}, got {:?}",
        result.err()
    );
}

#[test]
fn end_session_ids_are_not_blank_and_at_most_128_characters() {
    let end = |id: &str| from_value::<EndSession>(json!({"sessionId":id})).unwrap();
    assert!(end("s1").valid());
    assert!(end(&"é".repeat(MAX_SESSION_ID)).valid());
    assert!(!end(&"a".repeat(MAX_SESSION_ID + 1)).valid());
    assert!(!end(" ").valid());
    assert!(from_value::<EndSession>(json!({})).is_err());
}

#[test]
fn start_reply_serializes_delivery() {
    for (reply, delivery, expected) in [
        (
            StartSessionReply::admitted("s1", AssistantState::Thinking),
            Delivery::Started,
            "STARTED",
        ),
        (
            StartSessionReply::delivered("s1", AssistantState::Thinking),
            Delivery::Delivered,
            "DELIVERED",
        ),
    ] {
        assert_eq!(reply.delivery, delivery);
        let payload = json!({"sessionId":"s1","state":"THINKING","delivery":expected});
        assert_eq!(to_value(&reply).unwrap(), payload);
        assert_eq!(from_value::<StartSessionReply>(payload).unwrap(), reply);
    }
}

#[test]
fn end_reply_is_idle_unless_muted() {
    assert_eq!(
        to_value(EndSessionReply::closed(false)).unwrap(),
        json!({"state":"IDLE"})
    );
    assert_eq!(
        to_value(EndSessionReply::closed(true)).unwrap(),
        json!({"state":"MUTED"})
    );
}

#[test]
fn session_ended_serializes_its_four_fields() {
    let ended = SessionEnded {
        session_id: "s1".into(),
        origin: SessionOrigin::Remote,
        reason: EndedReason::Completed,
        ended_at: "2026-12-11T12:00:00.000Z".into(),
    };
    let wire = json!({"sessionId":"s1","origin":"REMOTE","reason":"COMPLETED","endedAt":"2026-12-11T12:00:00.000Z"});
    assert_eq!(to_value(&ended).unwrap(), wire);
    assert_eq!(from_value::<SessionEnded>(wire).unwrap(), ended);
}
