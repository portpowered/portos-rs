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
        .retry(crate::retry::RetryPolicy {
            jitter: false,
            ..crate::retry::RetryPolicy::default()
        })
        .transport(transport.clone())
        .sleeper(sleeper.clone())
        .build()
        .unwrap()
}

/// A clock that only moves when something sleeps on it: [`Clock`](crate::auth::Clock) and
/// [`Sleeper`] in one, recording every wait.
#[derive(Clone)]
pub(crate) struct FakeTime {
    now: Arc<Mutex<std::time::SystemTime>>,
    pub(crate) sleeps: Arc<Mutex<Vec<Duration>>>,
}

impl FakeTime {
    pub(crate) fn new() -> Self {
        Self {
            now: Arc::new(Mutex::new(
                std::time::UNIX_EPOCH + Duration::from_hours(500_000), /* 1_800_000_000 s */
            )),
            sleeps: Arc::default(),
        }
    }

    pub(crate) fn advance(&self, by: Duration) {
        *self.now.lock().unwrap() += by;
    }

    pub(crate) fn slept(&self) -> Vec<Duration> {
        self.sleeps.lock().unwrap().clone()
    }
}

impl crate::auth::Clock for FakeTime {
    fn now(&self) -> std::time::SystemTime {
        *self.now.lock().unwrap()
    }
}

impl Sleeper for FakeTime {
    fn sleep(&self, duration: Duration) -> SleepFuture<'_> {
        self.sleeps.lock().unwrap().push(duration);
        self.advance(duration);
        Box::pin(async {})
    }
}

/// A form body as name/value pairs.
pub(crate) fn form(request: &HttpRequest) -> Vec<(String, String)> {
    url::form_urlencoded::parse(request.body.as_deref().unwrap_or_default())
        .into_owned()
        .collect()
}

pub(crate) fn field(request: &HttpRequest, name: &str) -> Option<String> {
    form(request)
        .into_iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value)
}

pub(crate) fn with_headers(mut response: HttpResponse, headers: &[(&str, &str)]) -> HttpResponse {
    response.headers.extend(
        headers
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
    );
    response
}

/// Wraps a transport so every send yields once before answering, as a real network would,
/// and records the most requests ever in flight at once.
#[derive(Clone, Default)]
pub(crate) struct Yielding {
    pub(crate) inner: FakeTransport,
    in_flight: Arc<Mutex<(usize, usize)>>,
}

impl Yielding {
    pub(crate) fn new(inner: FakeTransport) -> Self {
        Self {
            inner,
            in_flight: Arc::default(),
        }
    }

    pub(crate) fn peak(&self) -> usize {
        self.in_flight.lock().unwrap().1
    }
}

impl Transport for Yielding {
    fn send(&self, request: HttpRequest) -> TransportFuture<'_> {
        Box::pin(async move {
            {
                let mut counts = self.in_flight.lock().unwrap();
                counts.0 += 1;
                counts.1 = counts.1.max(counts.0);
            }
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
            let response = self.inner.send(request).await;
            self.in_flight.lock().unwrap().0 -= 1;
            response
        })
    }
}
