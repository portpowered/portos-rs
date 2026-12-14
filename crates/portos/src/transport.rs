//! The HTTP seam: one request in, one response out. [`ReqwestTransport`] is the default;
//! tests pass their own [`Transport`] to [`crate::ClientBuilder::transport`].
use std::{fmt, future::Future, pin::Pin, time::Duration};

/// One HTTP request, fully built (URL with query, headers, body).
#[derive(Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

impl HttpRequest {
    /// The first header with this name, compared case-insensitively.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        find_header(&self.headers, name)
    }
}

/// Headers whose values are credentials: never logged.
pub const SENSITIVE_HEADERS: &[&str] = &["authorization", "proxy-authorization", "dpop", "cookie", "set-cookie"];

/// The headers with every credential value ([`SENSITIVE_HEADERS`]) replaced by `<redacted>`.
#[must_use]
pub fn redact_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| {
            let sensitive = SENSITIVE_HEADERS.iter().any(|secret| name.eq_ignore_ascii_case(secret));
            let shown = if sensitive { "<redacted>" } else { value.as_str() };
            (name.clone(), shown.to_owned())
        })
        .collect()
}

/// The `X-Request-Id` of a response.
pub(crate) fn request_id(response: &HttpResponse) -> Option<String> {
    response.header("X-Request-Id").map(str::to_owned)
}

/// `Debug` never shows a credential header's value (see [`redact_headers`]).
impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let headers = redact_headers(&self.headers);
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("headers", &headers)
            .field("body_len", &self.body.as_ref().map(Vec::len))
            .finish()
    }
}

/// One HTTP response.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// The first header with this name, compared case-insensitively.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        find_header(&self.headers, name)
    }

    #[must_use]
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

fn find_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// A request that got no HTTP response.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{kind:?}: {message}")]
pub struct TransportError {
    pub kind: TransportErrorKind,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TransportErrorKind {
    /// No connection was made, so the server never saw the request.
    Connect,
    /// The request timed out; the server may have acted on it.
    Timeout,
    /// Any other failure, including a broken body.
    Other,
}

pub type TransportFuture<'a> = Pin<Box<dyn Future<Output = Result<HttpResponse, TransportError>> + Send + 'a>>;

/// Sends one HTTP request. Implementations must not retry; the client does.
pub trait Transport: Send + Sync {
    fn send(&self, request: HttpRequest) -> TransportFuture<'_>;
}

/// The default transport: reqwest with rustls and the platform's root certificates.
#[derive(Clone, Debug)]
pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl ReqwestTransport {
    /// A transport whose requests time out after `timeout`.
    ///
    /// # Errors
    ///
    /// [`TransportError`] when the TLS backend cannot start.
    pub fn new(timeout: Duration) -> Result<Self, TransportError> {
        Self::with_timeouts(timeout, timeout.min(Duration::from_secs(10)))
    }

    /// A transport with a request timeout and a separate connect timeout.
    ///
    /// # Errors
    ///
    /// [`TransportError`] when the TLS backend cannot start.
    pub fn with_timeouts(request: Duration, connect: Duration) -> Result<Self, TransportError> {
        let client = reqwest::Client::builder()
            .timeout(request)
            .connect_timeout(connect)
            .build()
            .map_err(|error| classify(&error))?;
        Ok(Self { client })
    }

    /// Your own reqwest client (proxies, TLS roots, pool settings, middleware-free timeouts).
    #[must_use]
    pub fn from_client(client: reqwest::Client) -> Self {
        Self { client }
    }
}

impl Transport for ReqwestTransport {
    fn send(&self, request: HttpRequest) -> TransportFuture<'_> {
        Box::pin(async move {
            let method = reqwest::Method::from_bytes(request.method.as_bytes()).map_err(|_| TransportError {
                kind: TransportErrorKind::Other,
                message: format!("invalid method {}", request.method),
            })?;
            let mut builder = self.client.request(method, &request.url);
            for (name, value) in &request.headers {
                builder = builder.header(name, value);
            }
            if let Some(body) = request.body {
                builder = builder.body(body);
            }
            let response = builder.send().await.map_err(|error| classify(&error))?;
            let status = response.status().as_u16();
            let headers = response
                .headers()
                .iter()
                .filter_map(|(name, value)| Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned())))
                .collect();
            let body = response.bytes().await.map_err(|error| classify(&error))?.to_vec();
            Ok(HttpResponse { status, headers, body })
        })
    }
}

/// reqwest errors carry the URL (never a header), so the message is safe to keep.
fn classify(error: &reqwest::Error) -> TransportError {
    let kind = if error.is_connect() {
        TransportErrorKind::Connect
    } else if error.is_timeout() {
        TransportErrorKind::Timeout
    } else {
        TransportErrorKind::Other
    };
    TransportError {
        kind,
        message: error.to_string(),
    }
}
