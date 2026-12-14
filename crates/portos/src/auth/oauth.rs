//! Interactive and device sign-in: authorization code with PKCE, device code (RFC 8628),
//! revocation (RFC 7009) and authorization server metadata (RFC 8414).
use super::{
    ClientCredentials, RefreshToken,
    dpop::{Dpop, random_b64, s256},
    token_endpoint::{ClientAuth, ClientAuthStyle, Form, FormPost, OAuthError, Tokens},
};
use crate::{
    Error,
    retry::{Sleeper, TokioSleeper},
    secret::{Clock, Secret, SystemClock},
    transport::{HttpRequest, ReqwestTransport, Transport},
};
use std::{
    fmt,
    sync::{Arc, OnceLock},
    time::Duration,
};

/// The Port OS OAuth issuer (the authorization server).
pub const DEFAULT_ISSUER: &str = "https://auth.portoperatingsystem.com";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// An OAuth client for sign-in flows. Build one with [`OAuthClient::builder`].
///
/// Its requests go through the transport you give the builder (use the same one as the
/// [`crate::Client`] so tests see every request).
pub struct OAuthClient {
    client: ClientAuth,
    issuer: String,
    authorization_url: String,
    token_url: String,
    device_authorization_url: String,
    revocation_url: String,
    resource: Option<String>,
    transport: Arc<dyn Transport>,
    clock: Arc<dyn Clock>,
    sleeper: Arc<dyn Sleeper>,
    dpop: OnceLock<Arc<Dpop>>,
}

/// Configures an [`OAuthClient`]. Endpoints default to the Port OS issuer's.
pub struct OAuthClientBuilder {
    client: ClientAuth,
    issuer: String,
    authorization_url: Option<String>,
    token_url: Option<String>,
    device_authorization_url: Option<String>,
    revocation_url: Option<String>,
    resource: Option<String>,
    transport: Option<Arc<dyn Transport>>,
    clock: Arc<dyn Clock>,
    sleeper: Arc<dyn Sleeper>,
    dpop: Option<Arc<Dpop>>,
}

impl OAuthClientBuilder {
    /// The secret of a confidential client (public clients, such as apps, send none).
    #[must_use]
    pub fn client_secret(mut self, secret: impl Into<String>, style: ClientAuthStyle) -> Self {
        self.client = ClientAuth::confidential(self.client.client_id.clone(), secret, style);
        self
    }

    /// The issuer; endpoints not set explicitly use its standard Port OS paths.
    #[must_use]
    pub fn issuer(mut self, issuer: impl Into<String>) -> Self {
        issuer.into().trim_end_matches('/').clone_into(&mut self.issuer);
        self
    }

    #[must_use]
    pub fn authorization_url(mut self, url: impl Into<String>) -> Self {
        self.authorization_url = Some(url.into());
        self
    }

    #[must_use]
    pub fn token_url(mut self, url: impl Into<String>) -> Self {
        self.token_url = Some(url.into());
        self
    }

    #[must_use]
    pub fn device_authorization_url(mut self, url: impl Into<String>) -> Self {
        self.device_authorization_url = Some(url.into());
        self
    }

    #[must_use]
    pub fn revocation_url(mut self, url: impl Into<String>) -> Self {
        self.revocation_url = Some(url.into());
        self
    }

    /// Takes every endpoint the metadata names (see [`OAuthClient::discover`]).
    #[must_use]
    pub fn metadata(mut self, metadata: &AuthorizationServerMetadata) -> Self {
        metadata.issuer.trim_end_matches('/').clone_into(&mut self.issuer);
        self.authorization_url = Some(metadata.authorization_endpoint.clone());
        self.token_url = Some(metadata.token_endpoint.clone());
        self.device_authorization_url
            .clone_from(&metadata.device_authorization_endpoint);
        self.revocation_url.clone_from(&metadata.revocation_endpoint);
        self
    }

    /// The `resource` (RFC 8707) to send on device authorization and refresh, such as
    /// `https://api.portoperatingsystem.com` for a self-registered device client.
    #[must_use]
    pub fn resource(mut self, resource: impl Into<String>) -> Self {
        self.resource = Some(resource.into());
        self
    }

    /// The HTTP transport (tests pass a fake one).
    #[must_use]
    pub fn transport(mut self, transport: impl Transport + 'static) -> Self {
        self.transport = Some(Arc::new(transport));
        self
    }

    /// A shared transport, the same one a [`crate::Client`] uses.
    #[must_use]
    pub fn shared_transport(mut self, transport: Arc<dyn Transport>) -> Self {
        self.transport = Some(transport);
        self
    }

    /// A reqwest client of your own (proxies, TLS, connection pool).
    #[must_use]
    pub fn http_client(self, client: reqwest::Client) -> Self {
        self.transport(ReqwestTransport::from_client(client))
    }

    #[must_use]
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Waits between device-code polls (tests record instead of waiting).
    #[must_use]
    pub fn sleeper(mut self, sleeper: impl Sleeper + 'static) -> Self {
        self.sleeper = Arc::new(sleeper);
        self
    }

    /// Signs token requests with `dpop`, so Port OS binds the tokens to its key.
    #[must_use]
    pub fn dpop(mut self, dpop: Arc<Dpop>) -> Self {
        self.dpop = Some(dpop);
        self
    }

    /// # Errors
    ///
    /// [`Error::Transport`] when the default transport cannot start.
    pub fn build(self) -> Result<OAuthClient, Error> {
        let transport = match self.transport {
            Some(transport) => transport,
            None => Arc::new(ReqwestTransport::new(Duration::from_secs(30))?),
        };
        let issuer = self.issuer;
        let dpop = OnceLock::new();
        if let Some(configured) = self.dpop {
            let _ = dpop.set(configured);
        }
        Ok(OAuthClient {
            client: self.client,
            authorization_url: self
                .authorization_url
                .unwrap_or_else(|| format!("{issuer}/oauth/authorize")),
            token_url: self.token_url.unwrap_or_else(|| format!("{issuer}/auth/token")),
            device_authorization_url: self
                .device_authorization_url
                .unwrap_or_else(|| format!("{issuer}/auth/device-authorization")),
            revocation_url: self.revocation_url.unwrap_or_else(|| format!("{issuer}/auth/revoke")),
            issuer,
            resource: self.resource,
            transport,
            clock: self.clock,
            sleeper: self.sleeper,
            dpop,
        })
    }
}

/// An authorization request to send the user's browser to, and what to keep for the exchange.
pub struct AuthorizationRequest {
    /// The URL to open.
    pub url: String,
    /// The random `state`; the redirect must bring it back.
    pub state: String,
    /// The PKCE code verifier (the URL carries only its S256 challenge).
    pub code_verifier: Secret<String>,
    pub redirect_uri: String,
}

impl fmt::Debug for AuthorizationRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthorizationRequest")
            .field("url", &self.url)
            .field("redirect_uri", &self.redirect_uri)
            .finish_non_exhaustive()
    }
}

/// A device authorization (RFC 8628 section 3.2): show `user_code` and `verification_uri`.
#[derive(Clone, serde::Deserialize)]
pub struct DeviceAuthorization {
    pub device_code: Secret<String>,
    pub user_code: String,
    pub verification_uri: String,
    #[serde(default)]
    pub verification_uri_complete: Option<String>,
    /// Seconds until the codes expire.
    pub expires_in: u64,
    /// Seconds between polls (5 when the server sends none).
    #[serde(default = "default_interval")]
    pub interval: u64,
}

fn default_interval() -> u64 {
    5
}

impl fmt::Debug for DeviceAuthorization {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceAuthorization")
            .field("user_code", &self.user_code)
            .field("verification_uri", &self.verification_uri)
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .finish_non_exhaustive()
    }
}

/// OAuth authorization server metadata (RFC 8414).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
pub struct AuthorizationServerMetadata {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub device_authorization_endpoint: Option<String>,
    pub revocation_endpoint: Option<String>,
    pub registration_endpoint: Option<String>,
    pub jwks_uri: Option<String>,
    pub scopes_supported: Vec<String>,
    pub grant_types_supported: Vec<String>,
    pub code_challenge_methods_supported: Vec<String>,
    pub token_endpoint_auth_methods_supported: Vec<String>,
    pub dpop_signing_alg_values_supported: Vec<String>,
}

impl OAuthClient {
    /// A builder for the public client `client_id`.
    pub fn builder(client_id: impl Into<String>) -> OAuthClientBuilder {
        OAuthClientBuilder {
            client: ClientAuth::public(client_id),
            issuer: DEFAULT_ISSUER.to_owned(),
            authorization_url: None,
            token_url: None,
            device_authorization_url: None,
            revocation_url: None,
            resource: None,
            transport: None,
            clock: Arc::new(SystemClock),
            sleeper: Arc::new(TokioSleeper),
            dpop: None,
        }
    }

    #[must_use]
    pub fn token_url(&self) -> &str {
        &self.token_url
    }

    /// The DPoP the client signs with: the configured one, or the in-memory key the device
    /// flow created. Keep it with tokens bound to it.
    #[must_use]
    pub fn dpop(&self) -> Option<Arc<Dpop>> {
        self.dpop.get().cloned()
    }

    fn post<'a>(&'a self, url: &'a str) -> FormPost<'a> {
        FormPost {
            transport: self.transport.as_ref(),
            url,
            client: &self.client,
            dpop: self.dpop.get().map(Arc::as_ref),
        }
    }

    /// Starts the authorization code flow with PKCE (S256): a URL with a fresh `state` and
    /// code challenge. Keep the request for [`OAuthClient::exchange_code`].
    ///
    /// # Errors
    ///
    /// [`Error::Config`] when the authorization URL is not absolute.
    pub fn create_authorization_request<S: AsRef<str>>(
        &self,
        redirect_uri: &str,
        scopes: &[S],
    ) -> Result<AuthorizationRequest, Error> {
        let code_verifier = random_b64(32);
        let state = random_b64(16);
        let mut url = url::Url::parse(&self.authorization_url)
            .map_err(|_| Error::Config("the authorization URL is not absolute".to_owned()))?;
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("client_id", &self.client.client_id)
                .append_pair("redirect_uri", redirect_uri)
                .append_pair("response_type", "code")
                .append_pair("code_challenge", &s256(&code_verifier))
                .append_pair("code_challenge_method", "S256")
                .append_pair("state", &state);
            let scope = scopes.iter().map(AsRef::as_ref).collect::<Vec<_>>().join(" ");
            if !scope.is_empty() {
                query.append_pair("scope", &scope);
            }
        }
        Ok(AuthorizationRequest {
            url: url.into(),
            state,
            code_verifier: Secret::new(code_verifier),
            redirect_uri: redirect_uri.to_owned(),
        })
    }

    /// Exchanges the `code` the redirect brought for tokens, after checking its `state`.
    ///
    /// # Errors
    ///
    /// [`Error::Auth`] when `state` is not the request's, [`Error::OAuth`] when the token
    /// endpoint refuses the code.
    pub async fn exchange_code(
        &self,
        code: &str,
        state: &str,
        request: &AuthorizationRequest,
    ) -> Result<Tokens, Error> {
        if state != request.state {
            return Err(Error::Auth(
                "the redirect's state does not match the request".to_owned(),
            ));
        }
        self.post(&self.token_url)
            .tokens(self.clock.as_ref(), || {
                Form::new(&[
                    ("grant_type", "authorization_code"),
                    ("code", code),
                    ("redirect_uri", &request.redirect_uri),
                    ("code_verifier", request.code_verifier.expose()),
                ])
            })
            .await
    }

    /// A [`RefreshToken`] source that starts from `tokens` and refreshes with this client
    /// (its secret, DPoP key, clock and resource).
    ///
    /// # Errors
    ///
    /// [`Error::Config`] when `tokens` has no refresh token.
    pub fn refresh_source(&self, tokens: Tokens) -> Result<RefreshToken, Error> {
        let mut source =
            RefreshToken::from_tokens(&self.token_url, self.client.clone(), tokens)?.clock(self.clock.clone());
        if let Some(dpop) = self.dpop() {
            source = source.dpop(dpop);
        }
        if let Some(resource) = &self.resource {
            source = source.resource(resource);
        }
        Ok(source)
    }

    /// A [`ClientCredentials`] source for this (confidential) client.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] when the client has no secret.
    pub fn client_credentials<S: Into<String>>(
        &self,
        scopes: impl IntoIterator<Item = S>,
    ) -> Result<ClientCredentials, Error> {
        let Some(secret) = &self.client.secret else {
            return Err(Error::Config("client credentials need a client secret".to_owned()));
        };
        let mut source = ClientCredentials::new(&self.client.client_id, secret.expose())
            .auth_style(self.client.style)
            .token_url(&self.token_url)
            .scopes(scopes)
            .clock(self.clock.clone());
        if let Some(dpop) = self.dpop() {
            source = source.dpop(dpop);
        }
        Ok(source)
    }

    fn device_dpop(&self) -> &Dpop {
        self.dpop.get_or_init(|| Arc::new(Dpop::generate()))
    }

    /// Starts the device flow. The request carries a DPoP proof; without a configured key
    /// the client creates an in-memory one (see [`OAuthClient::dpop`]).
    ///
    /// # Errors
    ///
    /// [`Error::OAuth`] when the server refuses, [`Error::Decode`] for a malformed answer.
    pub async fn start_device_authorization<S: AsRef<str>>(&self, scopes: &[S]) -> Result<DeviceAuthorization, Error> {
        self.device_dpop();
        let scope = scopes.iter().map(AsRef::as_ref).collect::<Vec<_>>().join(" ");
        let response = self
            .post(&self.device_authorization_url)
            .send(|| {
                let mut form = Form::default();
                form.push_opt("scope", Some(&scope));
                form.push_opt("resource", self.resource.as_deref());
                form
            })
            .await?;
        serde_json::from_slice(&response.body).map_err(|error| Error::Decode(format!("device authorization: {error}")))
    }

    /// Polls the token endpoint until the user approves the device: waits `interval` after
    /// `authorization_pending`, 5 s longer after each `slow_down`, and stops with
    /// `expired_token` once the codes expire (measured on the client's clock).
    ///
    /// # Errors
    ///
    /// [`Error::OAuth`] with `access_denied`, `expired_token` or any other refusal.
    pub async fn poll_device_token(&self, device: &DeviceAuthorization) -> Result<Tokens, Error> {
        self.device_dpop();
        let deadline = self.clock.now().checked_add(Duration::from_secs(device.expires_in));
        let mut interval = Duration::from_secs(device.interval);
        loop {
            match self.device_token_once(device).await {
                Err(Error::OAuth(error)) if error.error == "authorization_pending" => {}
                Err(Error::OAuth(error)) if error.error == "slow_down" => interval += Duration::from_secs(5),
                other => return other,
            }
            let next = self.clock.now().checked_add(interval);
            if deadline.zip(next).is_some_and(|(deadline, next)| next > deadline) {
                return Err(Error::OAuth(OAuthError {
                    status: 400,
                    error: "expired_token".to_owned(),
                    description: Some("the device code expired before the user approved it".to_owned()),
                }));
            }
            self.sleeper.sleep(interval).await;
        }
    }

    async fn device_token_once(&self, device: &DeviceAuthorization) -> Result<Tokens, Error> {
        self.post(&self.token_url)
            .tokens(self.clock.as_ref(), || {
                Form::new(&[
                    ("grant_type", DEVICE_GRANT),
                    ("device_code", device.device_code.expose()),
                ])
            })
            .await
    }

    /// Revokes a token (RFC 7009), for sign-out. `token_type_hint` is `refresh_token` or
    /// `access_token`.
    ///
    /// # Errors
    ///
    /// [`Error::OAuth`] when the server refuses.
    pub async fn revoke(&self, token: &str, token_type_hint: Option<&str>) -> Result<(), Error> {
        self.post(&self.revocation_url)
            .send(|| {
                let mut form = Form::new(&[("token", token)]);
                form.push_opt("token_type_hint", token_type_hint);
                form
            })
            .await
            .map(drop)
    }

    /// Fetches the issuer's metadata from `/.well-known/oauth-authorization-server`.
    ///
    /// # Errors
    ///
    /// [`Error::Transport`], [`Error::OAuth`] for a non-2xx answer, [`Error::Decode`].
    pub async fn discover(&self) -> Result<AuthorizationServerMetadata, Error> {
        let request = HttpRequest {
            method: "GET",
            url: format!("{}/.well-known/oauth-authorization-server", self.issuer),
            headers: vec![
                ("Accept".to_owned(), "application/json".to_owned()),
                ("User-Agent".to_owned(), crate::client::user_agent()),
            ],
            body: None,
        };
        let response = self.transport.send(request).await?;
        if !response.is_success() {
            return Err(Error::OAuth(OAuthError::from_response(&response)));
        }
        serde_json::from_slice(&response.body).map_err(|error| Error::Decode(format!("metadata: {error}")))
    }
}
