//! Access tokens for the `Authorization: Bearer` header.
//!
//! - [`StaticToken`]: one token, as given.
//! - [`TokenCallback`]: your own async function, asked before each request.
//! - [`RefreshToken`]: the OAuth refresh-token grant against the contract's token URL,
//!   caching the access token until shortly before it expires.
//! - With the `auth` feature, any `portos_auth::TokenProvider` (such as `AuthClient`,
//!   which signs in with the device-code grant) through [`PortosAuth`].
//!
//! Tokens are held in [`Secret`], which has no `Debug` or `Display`; no error message
//! ever contains one.
use crate::{
    Error,
    transport::{HttpRequest, Transport},
};
use portos_types::{Clock, Secret, SystemClock};
use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    time::{Duration, SystemTime},
};

pub type TokenFuture<'a> = Pin<Box<dyn Future<Output = Result<Secret<String>, Error>> + Send + 'a>>;

/// Supplies access tokens.
pub trait TokenSource: Send + Sync {
    /// The token for the next request. `refused` is true after Port OS refused the
    /// previous token with 401, so a cached token must not be reused.
    fn access_token<'a>(&'a self, transport: &'a dyn Transport, refused: bool) -> TokenFuture<'a>;

    /// Whether a 401 is worth one more attempt with [`Self::access_token`] (`refused = true`).
    fn can_refresh(&self) -> bool {
        false
    }
}

/// A shared source, so the caller keeps a handle (for example to read a rotated
/// [`RefreshToken::current_refresh_token`]).
impl<T: TokenSource + ?Sized> TokenSource for Arc<T> {
    fn access_token<'a>(&'a self, transport: &'a dyn Transport, refused: bool) -> TokenFuture<'a> {
        (**self).access_token(transport, refused)
    }

    fn can_refresh(&self) -> bool {
        (**self).can_refresh()
    }
}

/// One fixed bearer token.
pub struct StaticToken(Secret<String>);

impl StaticToken {
    #[must_use]
    pub fn new(token: impl Into<String>) -> Self {
        Self(Secret::new(token.into()))
    }
}

impl TokenSource for StaticToken {
    fn access_token<'a>(&'a self, _: &'a dyn Transport, _: bool) -> TokenFuture<'a> {
        let token = Secret::new(self.0.expose().clone());
        Box::pin(async move { Ok(token) })
    }
}

/// A boxed error from a token callback.
pub type CallbackError = Box<dyn std::error::Error + Send + Sync>;

/// Calls an async function for every request (and again after a 401).
pub struct TokenCallback<F>(F);

impl<F, Fut> TokenCallback<F>
where
    F: Fn() -> Fut + Send + Sync,
    Fut: Future<Output = Result<String, CallbackError>> + Send,
{
    pub fn new(callback: F) -> Self {
        Self(callback)
    }
}

impl<F, Fut> TokenSource for TokenCallback<F>
where
    F: Fn() -> Fut + Send + Sync,
    Fut: Future<Output = Result<String, CallbackError>> + Send,
{
    fn access_token<'a>(&'a self, _: &'a dyn Transport, _: bool) -> TokenFuture<'a> {
        Box::pin(async move {
            (self.0)()
                .await
                .map(Secret::new)
                .map_err(|error| Error::Auth(format!("token callback failed: {error}")))
        })
    }

    fn can_refresh(&self) -> bool {
        true
    }
}

/// Renew this long before the access token expires.
const EXPIRY_MARGIN: Duration = Duration::from_secs(60);

/// The OAuth refresh-token grant (RFC 6749 section 6) with a cached access token.
///
/// A rotated refresh token replaces the old one in memory; read it back with
/// [`RefreshToken::current_refresh_token`] to persist it.
pub struct RefreshToken {
    token_url: String,
    client_id: String,
    clock: Arc<dyn Clock + Send + Sync>,
    state: tokio::sync::Mutex<RefreshState>,
}

struct RefreshState {
    refresh_token: Secret<String>,
    access: Option<(Secret<String>, Option<SystemTime>)>,
}

#[derive(serde::Deserialize)]
struct TokenResponse {
    access_token: Secret<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    refresh_token: Option<Secret<String>>,
}

impl RefreshToken {
    /// A refresh-token source for `client_id` against the contract's
    /// [`TOKEN_URL`](crate::generated::TOKEN_URL).
    #[must_use]
    pub fn new(client_id: impl Into<String>, refresh_token: impl Into<String>) -> Self {
        Self::with_clock(
            crate::generated::TOKEN_URL,
            client_id,
            refresh_token,
            Arc::new(SystemClock),
        )
    }

    /// The same with an explicit token URL and clock (tests use a paused clock).
    #[must_use]
    pub fn with_clock(
        token_url: impl Into<String>,
        client_id: impl Into<String>,
        refresh_token: impl Into<String>,
        clock: Arc<dyn Clock + Send + Sync>,
    ) -> Self {
        Self {
            token_url: token_url.into(),
            client_id: client_id.into(),
            clock,
            state: tokio::sync::Mutex::new(RefreshState {
                refresh_token: Secret::new(refresh_token.into()),
                access: None,
            }),
        }
    }

    /// The refresh token now in use (rotated by the server or as given).
    pub async fn current_refresh_token(&self) -> Secret<String> {
        Secret::new(self.state.lock().await.refresh_token.expose().clone())
    }

    async fn refresh(&self, transport: &dyn Transport, state: &mut RefreshState) -> Result<Secret<String>, Error> {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "refresh_token")
            .append_pair("refresh_token", state.refresh_token.expose())
            .append_pair("client_id", &self.client_id)
            .finish();
        let request = HttpRequest {
            method: "POST",
            url: self.token_url.clone(),
            headers: vec![
                (
                    "Content-Type".to_owned(),
                    "application/x-www-form-urlencoded".to_owned(),
                ),
                ("Accept".to_owned(), "application/json".to_owned()),
                ("User-Agent".to_owned(), crate::client::user_agent()),
            ],
            body: Some(body.into_bytes()),
        };
        let response = transport.send(request).await?;
        if !response.is_success() {
            let oauth_error = serde_json::from_slice::<serde_json::Value>(&response.body)
                .ok()
                .and_then(|value| value.get("error")?.as_str().map(str::to_owned))
                .unwrap_or_default();
            return Err(Error::Auth(format!(
                "refresh refused with status {} {oauth_error}",
                response.status
            )));
        }
        let granted: TokenResponse = serde_json::from_slice(&response.body)
            .map_err(|_| Error::Auth("the token response has no access_token".to_owned()))?;
        if let Some(rotated) = granted.refresh_token {
            state.refresh_token = rotated;
        }
        let now = self.clock.now().wall;
        let expires = granted
            .expires_in
            .and_then(|seconds| now.checked_add(Duration::from_secs(seconds)));
        let token = Secret::new(granted.access_token.expose().clone());
        state.access = Some((granted.access_token, expires));
        Ok(token)
    }
}

impl TokenSource for RefreshToken {
    fn access_token<'a>(&'a self, transport: &'a dyn Transport, refused: bool) -> TokenFuture<'a> {
        Box::pin(async move {
            let mut state = self.state.lock().await;
            let now = self.clock.now().wall;
            if let Some((token, expires)) = &state.access {
                let fresh = expires.is_none_or(|at| now.checked_add(EXPIRY_MARGIN).is_some_and(|soon| soon < at));
                if fresh && !refused {
                    return Ok(Secret::new(token.expose().clone()));
                }
            }
            self.refresh(transport, &mut state).await
        })
    }

    fn can_refresh(&self) -> bool {
        true
    }
}

/// A `portos_auth::TokenProvider` (for example `portos_auth::AuthClient`) as a token source.
#[cfg(feature = "auth")]
pub struct PortosAuth(pub Arc<dyn portos_auth::TokenProvider>);

#[cfg(feature = "auth")]
impl TokenSource for PortosAuth {
    fn access_token<'a>(&'a self, _: &'a dyn Transport, _: bool) -> TokenFuture<'a> {
        Box::pin(async move {
            self.0
                .access_token()
                .await
                .map_err(|error| Error::Auth(error.to_string()))
        })
    }

    fn can_refresh(&self) -> bool {
        true
    }
}
