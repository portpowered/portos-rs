use super::{
    AuthRequest, HeadersFuture, TokenFuture, TokenSource,
    dpop::Dpop,
    headers_for, nonce_retry,
    refresh::EXPIRY_MARGIN,
    token_endpoint::{ClientAuth, ClientAuthStyle, Form, FormPost, Tokens},
};
use crate::{
    Error,
    secret::{Clock, SystemClock},
    transport::{HttpResponse, Transport},
};
use std::sync::Arc;

/// The OAuth client-credentials grant, for servers and automation with no user present.
///
/// The access token is cached until 60 s before it expires, then requested again (this grant
/// has no refresh token). Concurrent callers share one request. The secret goes in the form
/// body by default, or with HTTP Basic ([`ClientAuthStyle::Basic`]).
pub struct ClientCredentials {
    token_url: String,
    client: ClientAuth,
    scopes: Vec<String>,
    clock: Arc<dyn Clock>,
    dpop: Option<Arc<Dpop>>,
    cache: tokio::sync::Mutex<Option<Tokens>>,
}

impl ClientCredentials {
    /// Client credentials against the contract's [`TOKEN_URL`](crate::generated::TOKEN_URL),
    /// with the secret in the form body.
    #[must_use]
    pub fn new(client_id: impl Into<String>, client_secret: impl Into<String>) -> Self {
        Self {
            token_url: crate::generated::TOKEN_URL.to_owned(),
            client: ClientAuth::confidential(client_id, client_secret, ClientAuthStyle::Body),
            scopes: Vec::new(),
            clock: Arc::new(SystemClock),
            dpop: None,
            cache: tokio::sync::Mutex::new(None),
        }
    }

    /// Sends the secret as `style` says.
    #[must_use]
    pub fn auth_style(mut self, style: ClientAuthStyle) -> Self {
        self.client.style = style;
        self
    }

    /// The scopes to request, such as `endpoint:read`.
    #[must_use]
    pub fn scopes<S: Into<String>>(mut self, scopes: impl IntoIterator<Item = S>) -> Self {
        self.scopes = scopes.into_iter().map(Into::into).collect();
        self
    }

    #[must_use]
    pub fn token_url(mut self, token_url: impl Into<String>) -> Self {
        self.token_url = token_url.into();
        self
    }

    #[must_use]
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Signs token requests with `dpop`; a `token_type: DPoP` access token is sent with proofs.
    #[must_use]
    pub fn dpop(mut self, dpop: Arc<Dpop>) -> Self {
        self.dpop = Some(dpop);
        self
    }

    async fn current(&self, transport: &dyn Transport, refused: bool) -> Result<Tokens, Error> {
        let mut cache = self.cache.lock().await;
        if let Some(tokens) = cache.as_ref()
            && !refused
            && tokens.fresh_at(self.clock.now(), EXPIRY_MARGIN)
        {
            return Ok(tokens.clone());
        }
        let post = FormPost {
            transport,
            url: &self.token_url,
            client: &self.client,
            dpop: self.dpop.as_deref(),
        };
        let scope = self.scopes.join(" ");
        let tokens = post
            .tokens(self.clock.as_ref(), || {
                let mut form = Form::new(&[("grant_type", "client_credentials")]);
                form.push_opt("scope", Some(&scope));
                form
            })
            .await?;
        *cache = Some(tokens.clone());
        Ok(tokens)
    }
}

impl TokenSource for ClientCredentials {
    fn access_token<'a>(&'a self, transport: &'a dyn Transport, refused: bool) -> TokenFuture<'a> {
        Box::pin(async move { Ok(self.current(transport, refused).await?.access_token) })
    }

    fn can_refresh(&self) -> bool {
        true
    }

    fn authorize<'a>(&'a self, request: AuthRequest<'a>) -> HeadersFuture<'a> {
        Box::pin(async move {
            let tokens = self.current(request.transport, request.refused).await?;
            headers_for(&tokens.access_token, tokens.is_dpop(), self.dpop.as_deref(), &request)
        })
    }

    fn unauthorized(&self, url: &str, response: &HttpResponse) -> bool {
        nonce_retry(self.dpop.as_deref(), url, response) || self.can_refresh()
    }
}
