//! The OAuth token endpoint: client authentication, DPoP proofs with one nonce retry,
//! token responses and OAuth error responses.
use super::dpop::{Dpop, basic};
use crate::{
    Error,
    secret::{Clock, Secret},
    transport::{HttpRequest, HttpResponse, Transport},
};
use std::{
    fmt,
    time::{Duration, SystemTime},
};

/// How a confidential client sends its secret to the token endpoint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum ClientAuthStyle {
    /// `client_id` and `client_secret` in the form body (`client_secret_post`).
    #[default]
    Body,
    /// HTTP Basic with the form-encoded id and secret (`client_secret_basic`).
    Basic,
}

/// An OAuth client: its id, and the secret of a confidential client.
#[derive(Clone)]
pub struct ClientAuth {
    pub(crate) client_id: String,
    pub(crate) secret: Option<Secret<String>>,
    pub(crate) style: ClientAuthStyle,
}

impl ClientAuth {
    /// A public client (no secret).
    pub fn public(client_id: impl Into<String>) -> Self {
        Self {
            client_id: client_id.into(),
            secret: None,
            style: ClientAuthStyle::Body,
        }
    }

    /// A confidential client.
    pub fn confidential(client_id: impl Into<String>, secret: impl Into<String>, style: ClientAuthStyle) -> Self {
        Self {
            client_id: client_id.into(),
            secret: Some(Secret::new(secret.into())),
            style,
        }
    }

    #[must_use]
    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    /// Adds the client's credentials to a form and its headers.
    pub(crate) fn apply(&self, form: &mut Form, headers: &mut Vec<(String, String)>) {
        match (&self.secret, self.style) {
            (Some(secret), ClientAuthStyle::Basic) => {
                let encode = |text: &str| url::form_urlencoded::byte_serialize(text.as_bytes()).collect::<String>();
                let credentials = basic(&encode(&self.client_id), &encode(secret.expose()));
                headers.push(("Authorization".to_owned(), format!("Basic {credentials}")));
            }
            (Some(secret), ClientAuthStyle::Body) => {
                form.push("client_id", &self.client_id);
                form.push("client_secret", secret.expose());
            }
            (None, _) => form.push("client_id", &self.client_id),
        }
    }
}

/// An `application/x-www-form-urlencoded` body under construction.
#[derive(Default)]
pub(crate) struct Form(Vec<(String, String)>);

impl Form {
    pub(crate) fn new(pairs: &[(&str, &str)]) -> Self {
        Self(
            pairs
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
        )
    }

    pub(crate) fn push(&mut self, name: &str, value: &str) {
        self.0.push((name.to_owned(), value.to_owned()));
    }

    pub(crate) fn push_opt(&mut self, name: &str, value: Option<&str>) {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            self.push(name, value);
        }
    }

    fn finish(self) -> Vec<u8> {
        url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(self.0)
            .finish()
            .into_bytes()
    }
}

/// An error response of the token, device or revocation endpoint (RFC 6749 section 5.2).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub struct OAuthError {
    pub status: u16,
    /// The OAuth error code, such as `invalid_grant`; the HTTP reason when the body had none.
    pub error: String,
    pub description: Option<String>,
}

impl fmt::Display for OAuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "OAuth endpoint returned {} {}", self.status, self.error)?;
        if let Some(description) = &self.description {
            write!(f, ": {description}")?;
        }
        Ok(())
    }
}

impl OAuthError {
    pub(crate) fn from_response(response: &HttpResponse) -> Self {
        let body: serde_json::Value = serde_json::from_slice(&response.body).unwrap_or_default();
        let text = |key: &str| body.get(key).and_then(serde_json::Value::as_str).map(str::to_owned);
        Self {
            status: response.status,
            error: text("error").unwrap_or_else(|| format!("HTTP {}", response.status)),
            description: text("error_description"),
        }
    }
}

/// Tokens from the token endpoint.
#[derive(Clone)]
pub struct Tokens {
    pub access_token: Secret<String>,
    /// `Bearer` or `DPoP`: the `Authorization` scheme resource requests use.
    pub token_type: String,
    pub refresh_token: Option<Secret<String>>,
    /// When the access token expires (from `expires_in`), if the server said.
    pub expires_at: Option<SystemTime>,
    pub scope: Option<String>,
}

impl Tokens {
    /// A bearer access token you already hold.
    pub fn bearer(access_token: impl Into<String>) -> Self {
        Self {
            access_token: Secret::new(access_token.into()),
            token_type: "Bearer".to_owned(),
            refresh_token: None,
            expires_at: None,
            scope: None,
        }
    }

    /// Whether the access token is DPoP-bound (`token_type` `DPoP`).
    #[must_use]
    pub fn is_dpop(&self) -> bool {
        self.token_type.eq_ignore_ascii_case("dpop")
    }

    /// Whether the access token is still good `margin` from `now`; one without an expiry always is.
    #[must_use]
    pub fn fresh_at(&self, now: SystemTime, margin: Duration) -> bool {
        self.expires_at
            .is_none_or(|at| now.checked_add(margin).is_some_and(|soon| soon < at))
    }
}

/// `Debug` shows no token.
impl fmt::Debug for Tokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tokens")
            .field("token_type", &self.token_type)
            .field("refresh_token", &self.refresh_token.is_some())
            .field("expires_at", &self.expires_at)
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

#[derive(serde::Deserialize)]
struct TokenResponse {
    access_token: Secret<String>,
    #[serde(default)]
    token_type: Option<String>,
    #[serde(default)]
    expires_in: Option<serde_json::Value>,
    #[serde(default)]
    refresh_token: Option<Secret<String>>,
    #[serde(default)]
    scope: Option<String>,
}

/// `expires_in` as a number or a numeric string.
fn seconds(value: &serde_json::Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

/// One POST of a form to an OAuth endpoint.
pub(crate) struct FormPost<'a> {
    pub(crate) transport: &'a dyn Transport,
    pub(crate) url: &'a str,
    pub(crate) client: &'a ClientAuth,
    pub(crate) dpop: Option<&'a Dpop>,
}

impl FormPost<'_> {
    /// Sends `form` with the client's credentials and a fresh proof, retrying once when the
    /// server asks for a DPoP nonce. Any non-2xx answer is an [`OAuthError`].
    pub(crate) async fn send(&self, build: impl Fn() -> Form) -> Result<HttpResponse, Error> {
        let mut response = self.send_once(build()).await?;
        if let Some(dpop) = self.dpop {
            let fresh_nonce = dpop.observe(self.url, &response);
            if fresh_nonce && !response.is_success() && OAuthError::from_response(&response).error == "use_dpop_nonce" {
                response = self.send_once(build()).await?;
                dpop.observe(self.url, &response);
            }
        }
        if response.is_success() {
            Ok(response)
        } else {
            Err(Error::OAuth(OAuthError::from_response(&response)))
        }
    }

    async fn send_once(&self, mut form: Form) -> Result<HttpResponse, Error> {
        let mut headers = vec![
            (
                "Content-Type".to_owned(),
                "application/x-www-form-urlencoded".to_owned(),
            ),
            ("Accept".to_owned(), "application/json".to_owned()),
            ("User-Agent".to_owned(), crate::client::user_agent()),
        ];
        self.client.apply(&mut form, &mut headers);
        if let Some(dpop) = self.dpop {
            let proof = dpop.proof("POST", self.url, None)?;
            headers.push(("DPoP".to_owned(), proof.expose().clone()));
        }
        let request = HttpRequest {
            method: "POST",
            url: self.url.to_owned(),
            headers,
            body: Some(form.finish()),
        };
        Ok(self.transport.send(request).await?)
    }

    /// Sends `form` and decodes the token response.
    pub(crate) async fn tokens(&self, clock: &dyn Clock, build: impl Fn() -> Form) -> Result<Tokens, Error> {
        let response = self.send(build).await?;
        parse_tokens(&response, clock)
    }
}

pub(crate) fn parse_tokens(response: &HttpResponse, clock: &dyn Clock) -> Result<Tokens, Error> {
    let granted: TokenResponse = serde_json::from_slice(&response.body)
        .map_err(|_| Error::Auth("the token response has no access_token".to_owned()))?;
    let expires_at = granted
        .expires_in
        .as_ref()
        .and_then(seconds)
        .and_then(|secs| clock.now().checked_add(Duration::from_secs(secs)));
    Ok(Tokens {
        access_token: granted.access_token,
        token_type: granted.token_type.unwrap_or_else(|| "Bearer".to_owned()),
        refresh_token: granted.refresh_token,
        expires_at,
        scope: granted.scope,
    })
}
