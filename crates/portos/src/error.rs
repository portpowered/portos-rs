use crate::transport::{HttpResponse, TransportError};
use std::{fmt, time::Duration};

/// Everything a call can fail with.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Port OS answered with an error status.
    #[error(transparent)]
    Api(Box<ApiError>),
    /// No HTTP response arrived.
    #[error("Port OS transport failed: {0}")]
    Transport(#[from] TransportError),
    /// A success response did not match the expected model.
    #[error("could not decode the Port OS response: {0}")]
    Decode(String),
    /// The request could not be encoded.
    #[error("could not encode the request: {0}")]
    Encode(String),
    /// No access token could be obtained. The message never contains a credential.
    #[error("Port OS authentication failed: {0}")]
    Auth(String),
    /// An OAuth endpoint (token, device authorization, revocation) refused the request.
    #[error(transparent)]
    OAuth(crate::auth::OAuthError),
    /// The client was configured with an invalid value.
    #[error("invalid Port OS client configuration: {0}")]
    Config(String),
}

impl Error {
    /// The API error, when Port OS answered with one.
    #[must_use]
    pub fn api(&self) -> Option<&ApiError> {
        match self {
            Self::Api(error) => Some(error),
            _ => None,
        }
    }
}

/// A Port OS error response: the `Error` schema plus the HTTP status.
///
/// `code` and `family` are open sets; compare them with the constants in
/// [`crate::generated::errors`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ApiError {
    pub status: u16,
    pub code: String,
    pub family: String,
    pub message: String,
    /// The optional typed `details` of the error, as JSON.
    pub details: Option<serde_json::Value>,
    /// The whole response body when it was JSON.
    pub body: Option<serde_json::Value>,
    /// The `Retry-After` delay the server asked for, if any.
    pub retry_after: Option<Duration>,
    /// The `X-Request-Id` response header, to quote when reporting a problem.
    pub request_id: Option<String>,
}

impl ApiError {
    /// Whether the error has this `code`.
    #[must_use]
    pub fn is(&self, code: &str) -> bool {
        self.code == code
    }

    pub(crate) fn from_response(response: &HttpResponse) -> Self {
        let body: Option<serde_json::Value> = serde_json::from_slice(&response.body).ok();
        let text = |key: &str| {
            body.as_ref()
                .and_then(|value| value.get(key))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let mut message = text("message");
        if message.is_empty() {
            message = String::from_utf8_lossy(&response.body).chars().take(512).collect();
        }
        Self {
            status: response.status,
            code: text("code"),
            family: text("family"),
            message,
            details: body.as_ref().and_then(|value| value.get("details")).cloned(),
            body,
            retry_after: crate::retry::retry_after(response),
            request_id: crate::transport::request_id(response),
        }
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Port OS returned {}", self.status)?;
        if !self.code.is_empty() {
            write!(f, " {} ({})", self.code, self.family)?;
        }
        if !self.message.is_empty() {
            write!(f, ": {}", self.message)?;
        }
        Ok(())
    }
}

impl std::error::Error for ApiError {}

impl From<ApiError> for Error {
    fn from(error: ApiError) -> Self {
        Self::Api(Box::new(error))
    }
}
