use super::{
    AuthRequest, HeadersFuture, TokenFuture, TokenSource,
    dpop::Dpop,
    headers_for, nonce_retry,
    token_endpoint::{ClientAuth, ClientAuthStyle, Form, FormPost, Tokens},
};
use crate::{
    Error,
    secret::{Clock, Secret, SystemClock},
    transport::{HttpResponse, Transport},
};
use std::{sync::Arc, time::Duration};

/// Renew this long before the access token expires.
pub(crate) const EXPIRY_MARGIN: Duration = Duration::from_secs(60);

type TokensCallback = Arc<dyn Fn(&Tokens) + Send + Sync>;

/// The OAuth refresh-token grant (RFC 6749 section 6) with a cached access token.
///
/// The access token is renewed 60 s before it expires (read from the [`Clock`]) and after a
/// 401. Concurrent callers share one refresh. Port OS rotates refresh tokens: each new set of
/// tokens goes to [`RefreshToken::on_tokens`] (persist the refresh token there) and stays
/// readable with [`RefreshToken::current_refresh_token`].
pub struct RefreshToken {
    token_url: String,
    client: ClientAuth,
    clock: Arc<dyn Clock>,
    dpop: Option<Arc<Dpop>>,
    resource: Option<String>,
    on_tokens: Option<TokensCallback>,
    state: tokio::sync::Mutex<RefreshState>,
}

struct RefreshState {
    refresh_token: Secret<String>,
    access: Option<Tokens>,
}

impl RefreshToken {
    /// A refresh-token source for the public client `client_id` against the contract's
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
            client: ClientAuth::public(client_id),
            clock,
            dpop: None,
            resource: None,
            on_tokens: None,
            state: tokio::sync::Mutex::new(RefreshState {
                refresh_token: Secret::new(refresh_token.into()),
                access: None,
            }),
        }
    }

    /// A source that starts from tokens you hold (for example from
    /// [`super::OAuthClient::exchange_code`]); the access token is used until it expires.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] when `tokens` has no refresh token.
    pub fn from_tokens(token_url: impl Into<String>, client: ClientAuth, tokens: Tokens) -> Result<Self, Error> {
        let refresh = tokens
            .refresh_token
            .clone()
            .ok_or_else(|| Error::Config("the tokens have no refresh_token".to_owned()))?;
        let source = Self::with_clock(token_url, "", "", Arc::new(SystemClock)).client(client);
        Ok(source.seeded(refresh, tokens))
    }

    fn seeded(self, refresh_token: Secret<String>, tokens: Tokens) -> Self {
        Self {
            state: tokio::sync::Mutex::new(RefreshState {
                refresh_token,
                access: Some(tokens),
            }),
            ..self
        }
    }

    /// Authenticates as `client` (a confidential client sends its secret on refresh).
    #[must_use]
    pub fn client(mut self, client: ClientAuth) -> Self {
        self.client = client;
        self
    }

    /// The client secret of a confidential client, sent as `style` says.
    #[must_use]
    pub fn client_secret(mut self, secret: impl Into<String>, style: ClientAuthStyle) -> Self {
        self.client = ClientAuth::confidential(self.client.client_id.clone(), secret, style);
        self
    }

    /// Signs each refresh with `dpop` (the key the refresh token is bound to) and sends a
    /// `token_type: DPoP` access token with DPoP proofs.
    #[must_use]
    pub fn dpop(mut self, dpop: Arc<Dpop>) -> Self {
        self.dpop = Some(dpop);
        self
    }

    /// The `resource` parameter (RFC 8707) to send on refresh.
    #[must_use]
    pub fn resource(mut self, resource: impl Into<String>) -> Self {
        self.resource = Some(resource.into());
        self
    }

    /// Reads expiry against `clock`.
    #[must_use]
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Called with every new set of tokens, after the source took them; persist the
    /// (rotated) refresh token here.
    #[must_use]
    pub fn on_tokens(mut self, callback: impl Fn(&Tokens) + Send + Sync + 'static) -> Self {
        self.on_tokens = Some(Arc::new(callback));
        self
    }

    /// The refresh token now in use (rotated by the server or as given).
    pub async fn current_refresh_token(&self) -> Secret<String> {
        self.state.lock().await.refresh_token.clone()
    }

    async fn current(&self, transport: &dyn Transport, refused: bool) -> Result<Tokens, Error> {
        let mut state = self.state.lock().await;
        if let Some(tokens) = &state.access
            && !refused
            && tokens.fresh_at(self.clock.now(), EXPIRY_MARGIN)
        {
            return Ok(tokens.clone());
        }
        self.refresh(transport, &mut state).await
    }

    async fn refresh(&self, transport: &dyn Transport, state: &mut RefreshState) -> Result<Tokens, Error> {
        let post = FormPost {
            transport,
            url: &self.token_url,
            client: &self.client,
            dpop: self.dpop.as_deref(),
        };
        let mut tokens = post
            .tokens(self.clock.as_ref(), || {
                let mut form = Form::new(&[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", state.refresh_token.expose()),
                ]);
                form.push_opt("resource", self.resource.as_deref());
                form
            })
            .await?;
        match &tokens.refresh_token {
            Some(rotated) => state.refresh_token = rotated.clone(),
            None => tokens.refresh_token = Some(state.refresh_token.clone()),
        }
        state.access = Some(tokens.clone());
        if let Some(callback) = &self.on_tokens {
            callback(&tokens);
        }
        Ok(tokens)
    }
}

impl TokenSource for RefreshToken {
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
