//! Fake transport and sleeper for unit tests: scripted responses, recorded requests, no waiting.
use crate::{
    retry::{SleepFuture, Sleeper},
    transport::{HttpRequest, HttpResponse, Transport, TransportError, TransportFuture},
};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Clone, Default)]
pub(crate) struct FakeTransport {
    responses: Arc<Mutex<VecDeque<Result<HttpResponse, TransportError>>>>,
    pub(crate) requests: Arc<Mutex<Vec<HttpRequest>>>,
}

impl FakeTransport {
    pub(crate) fn new(responses: impl IntoIterator<Item = Result<HttpResponse, TransportError>>) -> Self {
        Self {
            responses: Arc::new(Mutex::new(responses.into_iter().collect())),
            requests: Arc::default(),
        }
    }

    pub(crate) fn sent(&self) -> Vec<HttpRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl Transport for FakeTransport {
    fn send(&self, request: HttpRequest) -> TransportFuture<'_> {
        self.requests.lock().unwrap().push(request);
        let next = self.responses.lock().unwrap().pop_front();
        Box::pin(async move { next.unwrap_or_else(|| Ok(json(599, &serde_json::json!({"message": "script ended"})))) })
    }
}

pub(crate) fn json(status: u16, body: &serde_json::Value) -> HttpResponse {
    HttpResponse {
        status,
        headers: vec![("Content-Type".to_owned(), "application/json".to_owned())],
        body: serde_json::to_vec(body).unwrap(),
    }
}

#[derive(Clone, Default)]
pub(crate) struct RecordingSleeper(pub(crate) Arc<Mutex<Vec<Duration>>>);

impl Sleeper for RecordingSleeper {
    fn sleep(&self, duration: Duration) -> SleepFuture<'_> {
        self.0.lock().unwrap().push(duration);
        Box::pin(async {})
    }
}

pub(crate) fn client(transport: &FakeTransport, sleeper: &RecordingSleeper) -> crate::Client {
    crate::Client::builder()
        .base_url("https://api.test/v1")
        .bearer_token("test-token")
        .transport(transport.clone())
        .sleeper(sleeper.clone())
        .build()
        .unwrap()
}
