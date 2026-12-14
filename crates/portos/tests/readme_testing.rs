//! The "Testing your integration" example in the README is this file, verbatim.
#![allow(clippy::unwrap_used)]

use portos::{
    Client, Target,
    capabilities::power,
    retry::{SleepFuture, Sleeper},
    transport::{HttpRequest, HttpResponse, Transport, TransportFuture},
};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

/// Answers with canned responses and keeps every request it was sent.
#[derive(Clone, Default)]
struct FakeTransport {
    responses: Arc<Mutex<VecDeque<HttpResponse>>>,
    requests: Arc<Mutex<Vec<HttpRequest>>>,
}

impl FakeTransport {
    fn reply(&self, status: u16, headers: &[(&str, &str)], body: &str) {
        self.responses.lock().unwrap().push_back(HttpResponse {
            status,
            headers: headers.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect(),
            body: body.as_bytes().to_vec(),
        });
    }
}

impl Transport for FakeTransport {
    fn send(&self, request: HttpRequest) -> TransportFuture<'_> {
        self.requests.lock().unwrap().push(request);
        let response = self.responses.lock().unwrap().pop_front().unwrap();
        Box::pin(async move { Ok(response) })
    }
}

/// Records each wait instead of waiting, so retries take no time.
#[derive(Clone, Default)]
struct RecordingSleeper(Arc<Mutex<Vec<Duration>>>);

impl Sleeper for RecordingSleeper {
    fn sleep(&self, duration: Duration) -> SleepFuture<'_> {
        self.0.lock().unwrap().push(duration);
        Box::pin(async {})
    }
}

#[tokio::test]
async fn turning_off_the_lamp_retries_after_a_429() {
    let (transport, sleeper) = (FakeTransport::default(), RecordingSleeper::default());
    transport.reply(429, &[("Retry-After", "2")], r#"{"code":"TOO_MANY_REQUESTS"}"#);
    transport.reply(202, &[], r#"{"id":"req-1","status":"QUEUED"}"#);
    let client = Client::builder()
        .bearer_token("test-token")
        .transport(transport.clone())
        .sleeper(sleeper.clone())
        .build()
        .unwrap();

    let request = client
        .control(Target::endpoint("me/ep/lamp"), &power::turn_off())
        .await
        .unwrap();

    assert_eq!(request.id, "req-1");
    assert_eq!(*sleeper.0.lock().unwrap(), [Duration::from_secs(2)]);
    let sent = transport.requests.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1].method, "POST");
    assert!(sent[1].url.ends_with("/message-requests"));
    assert_eq!(sent[1].header("Authorization"), Some("Bearer test-token"));
    // Both attempts carry the same Idempotency-Key, so the retry cannot act twice.
    assert_eq!(sent[0].header("Idempotency-Key"), sent[1].header("Idempotency-Key"));
    let body: serde_json::Value = serde_json::from_slice(sent[1].body.as_deref().unwrap()).unwrap();
    assert_eq!(body["target"]["id"], "me/ep/lamp");
    assert_eq!(body["message"]["header"]["name"], "turn-off");
}

#[test]
fn the_readme_shows_this_file() {
    let readme = include_str!("../README.md").replace("\r\n", "\n");
    let this = include_str!("readme_testing.rs").replace("\r\n", "\n");
    let body = this.split_once("\n#[test]").unwrap().0;
    assert!(
        readme.contains(body.trim_end()),
        "README.md must embed tests/readme_testing.rs"
    );
}
