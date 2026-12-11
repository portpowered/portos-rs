use super::*;

fn round_trip<T>(value: T, wire: &str)
where
    T: Copy + Serialize + for<'de> Deserialize<'de> + PartialEq + std::fmt::Debug,
{
    let text = serde_json::to_string(&value).expect("serializes");
    assert_eq!(text, format!("\"{wire}\""));
    let back: T = serde_json::from_str(&text).expect("deserializes");
    assert_eq!(back, value);
}

#[test]
fn assistant_states_round_trip_as_uppercase() {
    round_trip(AssistantState::Idle, "IDLE");
    round_trip(AssistantState::Listening, "LISTENING");
    round_trip(AssistantState::Thinking, "THINKING");
    round_trip(AssistantState::Speaking, "SPEAKING");
    round_trip(AssistantState::Muted, "MUTED");
}

#[test]
fn session_origins_round_trip_and_match_their_wire_names() {
    for origin in [SessionOrigin::Wake, SessionOrigin::Remote] {
        round_trip(origin, origin.wire());
    }
    assert_eq!(SessionOrigin::Wake.wire(), "WAKE");
    assert_eq!(SessionOrigin::Remote.wire(), "REMOTE");
}

#[test]
fn ended_reasons_round_trip_as_uppercase() {
    round_trip(EndedReason::User, "USER");
    round_trip(EndedReason::Timeout, "TIMEOUT");
    round_trip(EndedReason::Muted, "MUTED");
    round_trip(EndedReason::Completed, "COMPLETED");
    round_trip(EndedReason::Remote, "REMOTE");
    round_trip(EndedReason::Error, "ERROR");
}

#[test]
fn unknown_and_lowercase_spellings_are_refused() {
    assert!(serde_json::from_str::<AssistantState>("\"idle\"").is_err());
    assert!(serde_json::from_str::<SessionOrigin>("\"LOCAL\"").is_err());
    assert!(serde_json::from_str::<EndedReason>("\"Timeout\"").is_err());
}

#[test]
fn only_listening_thinking_and_speaking_are_active() {
    assert!(!AssistantState::Idle.active());
    assert!(AssistantState::Listening.active());
    assert!(AssistantState::Thinking.active());
    assert!(AssistantState::Speaking.active());
    assert!(!AssistantState::Muted.active());
}

#[test]
fn session_ids_are_not_blank_and_within_the_limit() {
    assert!(valid_session_id("session-1", 128));
    assert!(!valid_session_id("", 128));
    assert!(!valid_session_id(" \t", 128));
    assert!(valid_session_id(&"x".repeat(128), 128));
    assert!(!valid_session_id(&"x".repeat(129), 128));
    // The limit counts characters, not bytes.
    assert!(valid_session_id("ééé", 3));
}
