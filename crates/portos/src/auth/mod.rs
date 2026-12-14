//! Credentials for Port OS requests.
//!
//! Every credential is a [`TokenSource`]: the client asks it for the `Authorization` headers
//! of each request ([`TokenSource::authorize`]) and tells it about a 401
//! ([`TokenSource::unauthorized`]), retrying once when it says a fresh token may help.
//!
//! - [`StaticToken`]: one token, as given (for example from `port auth token`).
//! - [`TokenCallback`]: your own async function, asked before each request.
//! - [`RefreshToken`]: the OAuth refresh-token grant, refreshed 60 s before expiry,
//!   single-flight, with rotated refresh tokens reported to [`RefreshToken::on_tokens`].
//! - [`ClientCredentials`]: the client-credentials grant for servers and automation.
//! - [`OAuthClient`]: authorization code with PKCE (plus [`LoopbackRedirect`]), device code,
//!   revocation and discovery.
//! - [`Dpop`]: DPoP proofs (RFC 9449) with an injectable [`DpopKey`]; composes with all of them.
//!
//! Tokens are held in [`Secret`], which has no `Debug` or `Display`; no error message
//! ever contains one.
mod client_credentials;
mod dpop;
mod loopback;
mod oauth;
mod refresh;
#[cfg(test)]
mod tests;
mod token_endpoint;

pub use crate::secret::{Clock, PausedClock, Secret, SystemClock};
pub use client_credentials::ClientCredentials;
pub use dpop::{Dpop, DpopKey, EcKey, PublicJwk};
pub use loopback::{Callback, LoopbackRedirect};
pub use oauth::{
    AuthorizationRequest, AuthorizationServerMetadata, DeviceAuthorization, OAuthClient, OAuthClientBuilder,
};
pub use refresh::RefreshToken;
pub use token_endpoint::{ClientAuth, ClientAuthStyle, OAuthError, Tokens};

use crate::{
    Error,
    transport::{HttpResponse, Transport},
};
use std::{future::Future, pin::Pin, sync::Arc};

pub type TokenFuture<'a> = Pin<Box<dyn Future<Output = Result<Secret<String>, Error>> + Send + 'a>>;

/// Header name and value pairs (`Authorization`, and `DPoP` for a bound token).
pub type AuthHeaders = Vec<(String, String)>;

pub type HeadersFuture<'a> = Pin<Box<dyn Future<Output = Result<AuthHeaders, Error>> + Send + 'a>>;

/// The request a [`TokenSource`] authorizes.
#[derive(Clone, Copy)]
pub struct AuthRequest<'a> {
    pub method: &'a str,
    /// The full request URL; a DPoP proof's `htu` drops its query.
    pub url: &'a str,
    /// The client's transport, for token requests.
    pub transport: &'a dyn Transport,
    /// True after Port OS refused the previous attempt with 401.
    pub refused: bool,
}

/// Supplies credentials.
pub trait TokenSource: Send + Sync {
    /// The token for the next request. `refused` is true after Port OS refused the
    /// previous token with 401, so a cached token must not be reused.
    fn access_token<'a>(&'a self, transport: &'a dyn Transport, refused: bool) -> TokenFuture<'a>;

    /// Whether a 401 is worth one more attempt with [`Self::access_token`] (`refused = true`).
    fn can_refresh(&self) -> bool {
        false
    }

    /// The headers that authorize `request`. The default sends `Authorization: Bearer`.
    fn authorize<'a>(&'a self, request: AuthRequest<'a>) -> HeadersFuture<'a> {
        Box::pin(async move {
            let token = self.access_token(request.transport, request.refused).await?;
            Ok(vec![bearer(&token)])
        })
    }

    /// Told about a 401 for `url`; returns whether one retry with fresh headers may succeed.
    fn unauthorized(&self, url: &str, response: &HttpResponse) -> bool {
        let _ = (url, response);
        self.can_refresh()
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

    fn authorize<'a>(&'a self, request: AuthRequest<'a>) -> HeadersFuture<'a> {
        (**self).authorize(request)
    }

    fn unauthorized(&self, url: &str, response: &HttpResponse) -> bool {
        (**self).unauthorized(url, response)
    }
}

fn bearer(token: &Secret<String>) -> (String, String) {
    ("Authorization".to_owned(), format!("Bearer {}", token.expose()))
}

/// The headers for `tokens`: DPoP scheme and proof when the token is DPoP-bound and a key is
/// at hand, Bearer otherwise.
pub(crate) fn headers_for(
    token: &Secret<String>,
    dpop_bound: bool,
    dpop: Option<&Dpop>,
    request: &AuthRequest<'_>,
) -> Result<AuthHeaders, Error> {
    match dpop {
        Some(dpop) if dpop_bound => {
            let proof = dpop.proof(request.method, request.url, Some(token.expose()))?;
            Ok(vec![
                ("Authorization".to_owned(), format!("DPoP {}", token.expose())),
                ("DPoP".to_owned(), proof.expose().clone()),
            ])
        }
        _ => Ok(vec![bearer(token)]),
    }
}

/// Stores a nonce a 401 asked for; true when the request is worth one more attempt.
pub(crate) fn nonce_retry(dpop: Option<&Dpop>, url: &str, response: &HttpResponse) -> bool {
    dpop.is_some_and(|dpop| dpop::wants_nonce(response) && dpop.observe(url, response))
}

/// One fixed token: Bearer, or DPoP-bound with [`StaticToken::with_dpop`].
pub struct StaticToken {
    token: Secret<String>,
    dpop: Option<Arc<Dpop>>,
}

impl StaticToken {
    #[must_use]
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            token: Secret::new(token.into()),
            dpop: None,
        }
    }

    /// Sends the token as DPoP-bound: `Authorization: DPoP <token>` with a proof signed by `dpop`.
    #[must_use]
    pub fn with_dpop(mut self, dpop: Arc<Dpop>) -> Self {
        self.dpop = Some(dpop);
        self
    }
}

impl TokenSource for StaticToken {
    fn access_token<'a>(&'a self, _: &'a dyn Transport, _: bool) -> TokenFuture<'a> {
        let token = self.token.clone();
        Box::pin(async move { Ok(token) })
    }

    fn authorize<'a>(&'a self, request: AuthRequest<'a>) -> HeadersFuture<'a> {
        let headers = headers_for(&self.token, true, self.dpop.as_deref(), &request);
        Box::pin(async move { headers })
    }

    fn unauthorized(&self, url: &str, response: &HttpResponse) -> bool {
        nonce_retry(self.dpop.as_deref(), url, response)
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
