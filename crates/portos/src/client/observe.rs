//! Per-request options and the request/response observer.
use crate::{
    retry::RetryPolicy,
    transport::{HttpRequest, HttpResponse, TransportError, redact_headers},
};
use std::{sync::Arc, time::Duration};

/// The observer the client calls after every attempt.
pub type Observer = Arc<dyn Fn(&Exchange<'_>) + Send + Sync>;

/// One attempt, as the observer sees it: credentials are already redacted.
#[derive(Debug)]
#[non_exhaustive]
pub struct Exchange<'a> {
    pub method: &'a str,
    pub url: &'a str,
    /// 0 for the first attempt of a call, then 1, 2, ...
    pub attempt: u32,
    /// The request headers with `Authorization`, `DPoP` and cookies redacted.
    pub request_headers: Vec<(String, String)>,
    /// The response status, or `None` when no response arrived.
    pub status: Option<u16>,
    /// The response headers (`Set-Cookie` redacted).
    pub response_headers: Vec<(String, String)>,
    /// The `X-Request-Id` response header.
    pub request_id: Option<&'a str>,
    /// Why no response arrived.
    pub error: Option<&'a TransportError>,
    /// From sending the request to the response, on the client's clock.
    pub elapsed: Duration,
}

impl<'a> Exchange<'a> {
    pub(crate) fn new(
        request: &'a HttpRequest,
        outcome: &'a Result<HttpResponse, TransportError>,
        attempt: u32,
        elapsed: Duration,
    ) -> Self {
        let response = outcome.as_ref().ok();
        Self {
            method: request.method,
            url: &request.url,
            attempt,
            request_headers: redact_headers(&request.headers),
            status: response.map(|response| response.status),
            response_headers: response.map_or_else(Vec::new, |response| redact_headers(&response.headers)),
            request_id: response.and_then(|response| response.header("X-Request-Id")),
            error: outcome.as_ref().err(),
            elapsed,
        }
    }
}

/// Overrides for the calls of one [`crate::Client::with_options`] handle.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RequestOptions {
    /// Gives up on an attempt after this long (on top of the transport's own timeout).
    pub timeout: Option<Duration>,
    /// Replaces the client's retry policy.
    pub retry: Option<RetryPolicy>,
    /// Headers that replace any of the same name.
    pub headers: Vec<(String, String)>,
    /// The `Idempotency-Key`; it also makes the call retry-safe.
    pub idempotency_key: Option<String>,
}

impl RequestOptions {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    #[must_use]
    pub fn retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = Some(retry);
        self
    }

    #[must_use]
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    #[must_use]
    pub fn idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = Some(key.into());
        self
    }
}

/// Replaces headers of the same name (case-insensitively) with `overrides`.
pub(crate) fn override_headers(headers: &mut Vec<(String, String)>, overrides: &[(String, String)]) {
    for (name, value) in overrides {
        headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
        headers.push((name.clone(), value.clone()));
    }
}
