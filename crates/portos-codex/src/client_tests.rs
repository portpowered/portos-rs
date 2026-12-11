use super::*;
use crate::{
    CodexEvent, EventKind, ThreadSettings, ThreadStart,
    fake::{self, FakeAppServer},
};
use portos_jsonrpc::Limits;
use tokio::io::{DuplexStream, ReadHalf, WriteHalf, duplex, split};

type Io = CodexRpc<ReadHalf<DuplexStream>, WriteHalf<DuplexStream>>;

fn client() -> ClientInfo {
    ClientInfo::new("portos_test", "Port OS test", "0.1.0")
}

/// IO connected to a fake app server running on its own task.
fn connect(server: FakeAppServer) -> (Io, tokio::task::JoinHandle<std::io::Result<()>>) {
    let (near, far) = duplex(1 << 16);
    let (reader, writer) = split(far);
    let task = tokio::spawn(server.serve(reader, writer));
    let (reader, writer) = split(near);
    (RpcIo::new(reader, writer, Limits::default()).unwrap(), task)
}

async fn ready(server: FakeAppServer) -> (Io, tokio::task::JoinHandle<std::io::Result<()>>) {
    let (mut io, task) = connect(server);
    initialize(&mut io, &client()).await.unwrap();
    (io, task)
}

fn events(seen: &mut Vec<CodexEvent>) -> impl FnMut(&mut Io, Message) + '_ {
    |_, message| seen.extend(CodexEvent::from_message(&message))
}

#[tokio::test]
async fn calls_before_initialize_are_refused_and_initialize_sends_client_info() {
    let (mut io, _task) = connect(FakeAppServer::new());
    assert_eq!(signed_in(&mut io).await, Err(ClientError::Rpc(Error::Remote(-32002))));
    initialize(&mut io, &client()).await.unwrap();
    assert!(signed_in(&mut io).await.unwrap());
    let params = initialize_params(&client());
    assert_eq!(
        params,
        json!({"clientInfo": {"name": "portos_test", "title": "Port OS test", "version": "0.1.0"},
            "capabilities": {"experimentalApi": true}})
    );
}

#[tokio::test]
async fn signed_out_account_signs_in_with_a_device_code() {
    let (mut io, _task) = ready(FakeAppServer::signed_out()).await;
    assert!(!signed_in(&mut io).await.unwrap());
    let account = account_read(&mut io).await.unwrap();
    assert!(account.account.is_none());
    assert!(account.requires_openai_auth);
    let login = start_device_login(&mut io).await.unwrap();
    assert_eq!(
        (
            login.login_id.as_str(),
            login.url.as_str(),
            login.code.expose().as_str()
        ),
        ("fake-login", fake::DEVICE_URL, fake::DEVICE_CODE)
    );
    let event = CodexEvent::from_message(&io.next_event().await.unwrap()).unwrap();
    assert_eq!(
        event,
        CodexEvent {
            kind: EventKind::LoginCompleted {
                login_id: Some("fake-login".into()),
                success: true,
                error: None
            },
            emitted_at_ms: Some(1_001),
        }
    );
    assert!(signed_in(&mut io).await.unwrap());
    assert!(matches!(
        account_read(&mut io).await.unwrap().account,
        Some(crate::protocol::Account::Chatgpt { .. })
    ));
}

#[tokio::test]
async fn turns_return_the_final_message_and_ignore_other_threads() {
    let (mut io, _task) = ready(FakeAppServer::new()).await;
    let cwd = std::env::temp_dir();
    let thread = start_thread(&mut io, &ThreadStart::ephemeral().in_dir(&cwd))
        .await
        .unwrap();
    assert_eq!(thread.thread.id, "thread-1");
    let mut others = Vec::new();
    let answer = run_turn(&mut io, "thread-1", "hello there", |_, message| others.push(message)).await;
    assert_eq!(answer.unwrap(), "You said: hello there");
    let methods: Vec<String> = others
        .iter()
        .filter_map(|message| match message {
            Message::Notification { method, .. } => Some(method.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(methods, ["item/agentMessage/delta", "turn/started"]);
    let answer = run_turn(&mut io, "thread-1", "deltas: only", ignore).await;
    assert_eq!(answer.unwrap(), "You said: deltas: only");
    let settings = ThreadSettings::new(vec![]);
    assert_eq!(start_thread(&mut io, &settings).await.unwrap().thread.id, "thread-2");
}

#[tokio::test]
async fn failed_turns_are_typed_and_keep_the_message_out_of_debug() {
    let (mut io, _task) = ready(FakeAppServer::new()).await;
    let failed = run_turn(&mut io, "thread-1", "fail", ignore).await;
    let detail = match failed {
        Err(TurnError::Failed(detail)) => detail.unwrap(),
        other => unreachable!("the turn did not fail: {other:?}"),
    };
    assert_eq!(detail.text(), "synthetic failure");
    assert!(!format!("{detail:?}").contains("synthetic"));
    let mut finish = TurnAnswer {
        thread_id: "t",
        turn_id: None,
        deltas: String::new(),
        last: None,
    };
    let interrupted = json!({"turn": {"id": "x", "status": "interrupted"}});
    assert_eq!(finish.finish(&interrupted), Err(TurnError::Interrupted));
    let failed = json!({"turn": {"id": "x", "status": "failed"}});
    assert_eq!(finish.finish(&failed), Err(TurnError::Failed(None)));
}

#[tokio::test]
async fn turn_start_failures_say_whether_the_turn_may_have_run() {
    let (mut io, _task) = connect(FakeAppServer::new());
    assert_eq!(
        run_turn(&mut io, "thread-1", "hi", ignore).await,
        Err(TurnError::Refused(Error::Remote(-32002)))
    );
    let (mut io, task) = ready(FakeAppServer::new()).await;
    task.abort();
    let _ = task.await;
    let lost = run_turn(&mut io, "thread-1", "hi", ignore).await;
    assert!(matches!(lost, Err(TurnError::OutcomeUnknown(_))), "{lost:?}");
    let refused = run_turn(&mut io, "thread-1", "hi", ignore).await;
    assert!(matches!(refused, Err(TurnError::NotSent(_))), "{refused:?}");
}

#[tokio::test]
async fn a_call_returns_the_sdp_answer_and_stop_closes_it() {
    let (mut io, _task) = ready(FakeAppServer::new()).await;
    let mut seen = Vec::new();
    let start = RealtimeStart::new("thread-1", "v=0 offer");
    assert_eq!(
        start_call(&mut io, &start, events(&mut seen)).await.unwrap(),
        fake::SDP_ANSWER
    );
    assert_eq!(seen, []);
    let transcript = CodexEvent::from_message(&io.next_event().await.unwrap()).unwrap();
    assert_eq!(
        transcript.kind,
        EventKind::TranscriptDone {
            thread_id: "thread-1".into(),
            role: "assistant".into(),
            text: "hello".into()
        }
    );
    assert_eq!(transcript.emitted_at_ms, Some(1_003));
    stop_call(&mut io, "thread-1").await.unwrap();
    let closed = CodexEvent::from_message(&io.next_event().await.unwrap()).unwrap();
    assert_eq!(
        closed.kind,
        EventKind::CallClosed {
            thread_id: "thread-1".into(),
            reason: Some("requested".into())
        }
    );
}

#[tokio::test]
async fn a_refused_call_is_typed() {
    let (mut io, _task) = ready(FakeAppServer::new()).await;
    let start = RealtimeStart::realtime("thread-1", "refuse", "gpt-realtime", "marin", "low");
    let detail = match start_call(&mut io, &start, ignore).await {
        Err(CallError::Failed(detail)) => detail,
        other => unreachable!("the call was not refused: {other:?}"),
    };
    assert_eq!(detail.text(), "synthetic refusal");
    let closed = json!({"method": "thread/realtime/closed", "params": {"threadId": "t", "reason": "gone"}});
    let closed = portos_jsonrpc::decode_value::<Codex>(closed).unwrap();
    assert!(matches!(
        call_answer("t", closed),
        Observed::Finished(Err(CallError::Closed(Some(_))))
    ));
}

#[test]
fn realtime_start_serializes_v3_and_v2() {
    let live = serde_json::to_value(RealtimeStart::new("t", "offer")).unwrap();
    assert_eq!(
        live,
        json!({"threadId": "t", "outputModality": "audio", "transport": {"type": "webrtc", "sdp": "offer"},
            "version": "v3", "includeStartupContext": false, "clientManagedHandoffs": false})
    );
    let api = serde_json::to_value(RealtimeStart::realtime(
        "t",
        "offer",
        "gpt-realtime-2.1",
        "marin",
        "low",
    ))
    .unwrap();
    assert_eq!(api["version"], "v2");
    assert_eq!(api["model"], "gpt-realtime-2.1");
    assert_eq!(api["voice"], "marin");
    assert_eq!(api["reasoningEffort"], "low");
    assert_eq!(api["includeStartupContext"], false);
    assert_eq!(api["clientManagedHandoffs"], false);
    let start = serde_json::to_value(ThreadStart::ephemeral()).unwrap();
    assert_eq!(start, json!({"ephemeral": true}));
}
