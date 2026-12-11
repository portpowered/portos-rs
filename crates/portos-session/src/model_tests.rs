use std::{
    num::NonZeroU64,
    time::{Duration, Instant},
};

use super::*;

fn handle(index: usize) -> SessionHandle {
    SessionHandle {
        index,
        generation: NonZeroU64::MIN,
    }
}

fn tool() -> ToolCallHandle {
    ToolCallHandle {
        index: 3,
        generation: NonZeroU64::MIN,
    }
}

/// Only a value to carry: no test reads or compares time.
#[expect(
    clippy::disallowed_methods,
    reason = "an opaque Instant payload; nothing waits on or measures it"
)]
fn instant() -> Instant {
    Instant::now()
}

fn turn_events(session: SessionHandle) -> Vec<SessionTurnEvent> {
    vec![
        SessionTurnEvent::SpeechStarted { session },
        SessionTurnEvent::SpeechStopped { session },
        SessionTurnEvent::Transcript {
            session,
            text: "hello".into(),
            whole: true,
        },
        SessionTurnEvent::AssistantAudio { session, audible: true },
        SessionTurnEvent::ReplyFrameHanded { session, voiced: false },
        SessionTurnEvent::DispatchStarted { session },
        SessionTurnEvent::DispatchCompleted {
            session,
            answered: true,
        },
        SessionTurnEvent::DispatchWhileListening { session },
        SessionTurnEvent::EndDispatch {
            session,
            farewell: false,
        },
        SessionTurnEvent::BargeDue {
            session,
            finished: true,
        },
        SessionTurnEvent::ReplyMeasured { session, cut: false },
        SessionTurnEvent::RunEnded { session },
    ]
}

#[test]
fn every_turn_event_names_its_session() {
    let session = handle(7);
    for turn in turn_events(session) {
        assert_eq!(turn.session(), session);
    }
}

fn session_events(session: SessionHandle) -> Vec<SessionEvent> {
    let at = instant();
    vec![
        SessionEvent::Wake {
            session,
            opened: at,
            listen: Some(Duration::from_secs(8)),
            max: Duration::from_secs(60),
            response_due: at,
            reuse_call: false,
        },
        SessionEvent::CallOpened { session },
        SessionEvent::CaptureEnded { session },
        SessionEvent::ReplyStarted { session },
        SessionEvent::ReplyEnded { session },
        SessionEvent::ReplyPlayed {
            session,
            output_stopped: true,
        },
        SessionEvent::ReplySettled { session },
        SessionEvent::Deadline {
            session,
            timer: SessionTimer::Barge,
        },
        SessionEvent::ExplicitEnd { session },
        SessionEvent::RunReleased { session },
        SessionEvent::Tool(SessionToolEvent::Started {
            session,
            tool: tool(),
            action: SessionToolAction::Extend { seconds: 30 },
        }),
        SessionEvent::Tool(SessionToolEvent::Ended { session, tool: tool() }),
        SessionEvent::Turn(SessionTurnEvent::SpeechStarted { session }),
        SessionEvent::TurnObserved {
            turn: SessionTurnEvent::RunEnded { session },
            context: SessionTurnContext::default(),
        },
        SessionEvent::Run {
            session,
            change: SessionChange::CutSettled { receipt_owed: true },
        },
    ]
}

#[test]
fn session_events_name_their_session() {
    let session = handle(2);
    for event in session_events(session) {
        assert_eq!(event.session(), Some(session));
    }
}

#[test]
fn call_close_and_configure_name_no_session() {
    assert_eq!(SessionEvent::CallCloseDue.session(), None);
    assert_eq!(SessionEvent::Configure(SessionKnobs::default()).session(), None);
}

#[test]
fn handles_differ_by_generation() {
    let stale = handle(1);
    let fresh = SessionHandle {
        generation: NonZeroU64::new(2).expect("nonzero"),
        ..stale
    };
    assert_ne!(stale, fresh);
}

#[test]
fn cut_settled_carries_whether_a_receipt_is_owed() {
    for owed in [false, true] {
        let change = SessionChange::CutSettled { receipt_owed: owed };
        assert!(matches!(change, SessionChange::CutSettled { receipt_owed } if receipt_owed == owed));
    }
}

#[test]
fn barge_triggers_have_stable_trace_names() {
    assert_eq!(BargeTrigger::UserTranscript.name(), "user_transcript");
    assert_eq!(BargeTrigger::SpeechStarted.name(), "speech_started");
}

#[test]
fn knobs_default_to_the_speech_start_expiry_and_a_local_cut() {
    let knobs = SessionKnobs::default();
    assert_eq!(knobs.expiry, SPEECH_START_EXPIRY);
    assert_eq!(SPEECH_START_EXPIRY, Duration::from_secs(20));
    assert!(knobs.local_cut);
}

#[test]
fn playback_and_context_default_to_nothing_played() {
    assert_eq!(
        SessionPlayback::default(),
        SessionPlayback {
            played_due: None,
            finished: false,
            voiced: false,
        }
    );
    let context = SessionTurnContext::default();
    assert!(!context.sounded && !context.voiced && !context.listening);
}

#[test]
fn effects_are_taken_in_order_then_run_out() {
    let session = handle(4);
    let mut commands = SessionCommands {
        effects: [
            Some(SessionCommand::StopCapture { session }),
            Some(SessionCommand::CutReply {
                session,
                trigger: Some(BargeTrigger::SpeechStarted),
            }),
        ],
        ..SessionCommands::default()
    };
    assert!(commands.take_effect() == Some(SessionCommand::StopCapture { session }));
    assert!(
        commands.take_effect()
            == Some(SessionCommand::CutReply {
                session,
                trigger: Some(BargeTrigger::SpeechStarted),
            })
    );
    assert!(commands.take_effect().is_none());
    assert!(commands.take_effect().is_none());
}

#[test]
fn commands_default_to_empty() {
    let commands = SessionCommands::default();
    assert!(commands.effects.iter().all(Option::is_none));
    assert_eq!(commands.cut_text, "");
    assert!(commands.outcome.is_none());
}

#[test]
fn tool_decisions_compare_by_value() {
    let refused = SessionCommand::Tool(SessionToolDecision::Refused {
        tool: tool(),
        reason: SessionToolRefusal::Closing,
    });
    let extended = SessionCommand::Tool(SessionToolDecision::Extended {
        tool: tool(),
        deadline_ms: 30_000,
        capped: false,
    });
    assert!(refused != extended);
    assert!(
        refused
            == SessionCommand::Tool(SessionToolDecision::Refused {
                tool: tool(),
                reason: SessionToolRefusal::Closing,
            })
    );
}
