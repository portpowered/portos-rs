use crate::{
    ApiError, Error,
    auth::{AuthRequest, Dpop, RefreshToken, StaticToken, TokenSource},
    retry::{RetryPolicy, Sleeper, TokioSleeper},
    runtime::Request,
    secret::{Clock, SystemClock},
    throttle::{Limiter, Throttle},
    transport::{HttpRequest, HttpResponse, ReqwestTransport, Transport, TransportError, TransportErrorKind},
};
use serde::de::DeserializeOwned;
use std::{fmt, sync::Arc, time::Duration};

mod observe;
#[cfg(test)]
mod tests;
pub use observe::{Exchange, Observer, RequestOptions};

/// A response body with its `ETag` and `X-Request-Id` headers (send the etag back as
/// `If-Match` or `If-None-Match`).
#[derive(Clone, Debug, PartialEq)]
pub struct Tagged<T> {
    pub value: T,
    pub etag: Option<String>,
    pub request_id: Option<String>,
}

/// `portos-rust/<crate version> contract/<contract version>`.
#[must_use]
pub fn user_agent() -> String {
    format!(
        "portos-rust/{} contract/{}",
        env!("CARGO_PKG_VERSION"),
        crate::generated::CONTRACT_VERSION
    )
}

/// The Port OS REST client. Cheap to clone; clones share the transport and auth.
///
/// Generated operations hang off group accessors (`client.endpoints().enumerate_endpoints(..)`);
/// the common tasks are methods on the client itself (see [`Client::control`]).
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
    options: Option<Arc<RequestOptions>>,
}

struct Inner {
    base_url: url::Url,
    transport: Arc<dyn Transport>,
    auth: Option<Arc<dyn TokenSource>>,
    dpop: Option<Arc<Dpop>>,
    retry: RetryPolicy,
    sleeper: Arc<dyn Sleeper>,
    clock: Arc<dyn Clock>,
    limiter: Limiter,
    observer: Option<Observer>,
    default_headers: Vec<(String, String)>,
    user_agent: String,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("base_url", &self.inner.base_url.as_str())
            .field("auth", &self.inner.auth.is_some())
            .field("dpop", &self.inner.dpop.is_some())
            .field("retry", &self.inner.retry)
            .finish_non_exhaustive()
    }
}

enum AuthSpec {
    None,
    Static(String),
    Refresh(String, String),
    Source(Arc<dyn TokenSource>),
}

/// Configures a [`Client`]. Defaults: the contract's production base URL, a reqwest
/// transport with a 30 s request and 10 s connect timeout, [`RetryPolicy::default`], no
/// throttle, no auth.
pub struct ClientBuilder {
    base_url: String,
    timeout: Duration,
    connect_timeout: Duration,
    transport: Option<Arc<dyn Transport>>,
    auth: AuthSpec,
    dpop: Option<Arc<Dpop>>,
    retry: RetryPolicy,
    throttle: Throttle,
    sleeper: Arc<dyn Sleeper>,
    clock: Arc<dyn Clock>,
    observer: Option<Observer>,
    default_headers: Vec<(String, String)>,
    user_agent_suffix: Option<String>,
}

impl Default for ClientBuilder {
    fn default() -> Self {
        Self {
            base_url: crate::generated::DEFAULT_BASE_URL.to_owned(),
            timeout: Duration::from_secs(30),
            connect_timeout: Duration::from_secs(10),
            transport: None,
            auth: AuthSpec::None,
            dpop: None,
            retry: RetryPolicy::default(),
            throttle: Throttle::default(),
            sleeper: Arc::new(TokioSleeper),
            clock: Arc::new(SystemClock),
            observer: None,
            default_headers: Vec::new(),
            user_agent_suffix: None,
        }
    }
}

impl ClientBuilder {
    #[must_use]
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Request timeout of the default transport (30 s).
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Connect timeout of the default transport (10 s).
    #[must_use]
    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    /// A static access token: `Bearer`, or DPoP-bound when [`ClientBuilder::dpop`] is set.
    #[must_use]
    pub fn bearer_token(mut self, token: impl Into<String>) -> Self {
        self.auth = AuthSpec::Static(token.into());
        self
    }

    /// The OAuth refresh-token grant for a public client against the contract's token URL
    /// (signed with [`ClientBuilder::dpop`] when set). Use [`RefreshToken`] with
    /// [`ClientBuilder::token_source`] for a secret, a rotation callback or another URL.
    #[must_use]
    pub fn refresh_token(mut self, client_id: impl Into<String>, refresh_token: impl Into<String>) -> Self {
        self.auth = AuthSpec::Refresh(client_id.into(), refresh_token.into());
        self
    }

    /// Any token source, such as [`crate::auth::TokenCallback`] or [`crate::auth::ClientCredentials`].
    #[must_use]
    pub fn token_source(mut self, source: impl TokenSource + 'static) -> Self {
        self.auth = AuthSpec::Source(Arc::new(source));
        self
    }

    /// DPoP: binds [`ClientBuilder::bearer_token`] and [`ClientBuilder::refresh_token`] to this
    /// key, and stores the `DPoP-Nonce` of every response. Give a token source the same `Arc`.
    #[must_use]
    pub fn dpop(mut self, dpop: Arc<Dpop>) -> Self {
        self.dpop = Some(dpop);
        self
    }

    #[must_use]
    pub fn retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// Client-side throttling (off by default).
    #[must_use]
    pub fn throttle(mut self, throttle: Throttle) -> Self {
        self.throttle = throttle;
        self
    }

    /// Replaces the HTTP transport (tests use a fake one). Token requests use it too.
    #[must_use]
    pub fn transport(mut self, transport: impl Transport + 'static) -> Self {
        self.transport = Some(Arc::new(transport));
        self
    }

    /// A transport shared with something else, such as an [`crate::auth::OAuthClient`].
    #[must_use]
    pub fn shared_transport(mut self, transport: Arc<dyn Transport>) -> Self {
        self.transport = Some(transport);
        self
    }

    /// Your own reqwest client (proxies, TLS roots, pool); its timeouts replace the builder's.
    #[must_use]
    pub fn http_client(self, client: reqwest::Client) -> Self {
        self.transport(ReqwestTransport::from_client(client))
    }

    /// Replaces the retry and throttle sleeper (tests record instead of waiting).
    #[must_use]
    pub fn sleeper(mut self, sleeper: impl Sleeper + 'static) -> Self {
        self.sleeper = Arc::new(sleeper);
        self
    }

    /// Replaces the clock the throttle and the observer's durations read.
    #[must_use]
    pub fn clock(mut self, clock: impl Clock + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    /// Called after every attempt, with credentials redacted (see [`Exchange`]).
    #[must_use]
    pub fn observer(mut self, observer: impl Fn(&Exchange<'_>) + Send + Sync + 'static) -> Self {
        self.observer = Some(Arc::new(observer));
        self
    }

    /// A header sent on every request.
    #[must_use]
    pub fn default_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.default_headers.push((name.into(), value.into()));
        self
    }

    /// Appended to the User-Agent, for example `my-app/1.2`.
    #[must_use]
    pub fn user_agent_suffix(mut self, suffix: impl Into<String>) -> Self {
        self.user_agent_suffix = Some(suffix.into());
        self
    }

    fn make_source(auth: AuthSpec, dpop: Option<&Arc<Dpop>>) -> Option<Arc<dyn TokenSource>> {
        match (auth, dpop) {
            (AuthSpec::None, _) => None,
            (AuthSpec::Static(token), None) => Some(Arc::new(StaticToken::new(token))),
            (AuthSpec::Static(token), Some(dpop)) => Some(Arc::new(StaticToken::new(token).with_dpop(dpop.clone()))),
            (AuthSpec::Refresh(client, refresh), None) => Some(Arc::new(RefreshToken::new(client, refresh))),
            (AuthSpec::Refresh(client, refresh), Some(dpop)) => {
                Some(Arc::new(RefreshToken::new(client, refresh).dpop(dpop.clone())))
            }
            (AuthSpec::Source(source), _) => Some(source),
        }
    }

    /// # Errors
    ///
    /// [`Error::Config`] for a base URL that is not absolute http(s), and
    /// [`Error::Transport`] when the default transport cannot start.
    pub fn build(self) -> Result<Client, Error> {
        let base_url = url::Url::parse(self.base_url.trim_end_matches('/'))
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https") && url.query().is_none())
            .ok_or_else(|| Error::Config("base_url must be an absolute http(s) URL without a query".to_owned()))?;
        let transport = match self.transport {
            Some(transport) => transport,
            None => Arc::new(ReqwestTransport::with_timeouts(self.timeout, self.connect_timeout)?),
        };
        let user_agent = match self.user_agent_suffix {
            Some(suffix) => format!("{} {suffix}", user_agent()),
            None => user_agent(),
        };
        Ok(Client {
            inner: Arc::new(Inner {
                base_url,
                transport,
                auth: Self::make_source(self.auth, self.dpop.as_ref()),
                dpop: self.dpop,
                retry: self.retry,
                sleeper: self.sleeper,
                clock: self.clock,
                limiter: Limiter::new(self.throttle),
                observer: self.observer,
                default_headers: self.default_headers,
                user_agent,
            }),
            options: None,
        })
    }
}

impl Client {
    #[must_use]
    pub fn builder() -> ClientBuilder {
        ClientBuilder::default()
    }

    /// A client for the production API with a static bearer token.
    ///
    /// # Errors
    ///
    /// [`Error::Transport`] when the default transport cannot start.
    pub fn with_token(token: impl Into<String>) -> Result<Self, Error> {
        Self::builder().bearer_token(token).build()
    }

    #[must_use]
    pub fn base_url(&self) -> &str {
        self.inner.base_url.as_str()
    }

    /// The transport, to share with an [`crate::auth::OAuthClient`].
    #[must_use]
    pub fn transport(&self) -> Arc<dyn Transport> {
        self.inner.transport.clone()
    }

    /// A handle whose calls use `options` (timeout, retries, headers, idempotency key);
    /// it shares everything else with this client.
    #[must_use]
    pub fn with_options(&self, options: RequestOptions) -> Self {
        Self {
            inner: self.inner.clone(),
            options: Some(Arc::new(options)),
        }
    }

    pub(crate) async fn send<T: DeserializeOwned>(&self, request: Request) -> Result<T, Error> {
        let response = self.execute(&request).await?;
        let body: &[u8] = if response.body.is_empty() {
            b"null"
        } else {
            &response.body
        };
        serde_json::from_slice(body)
            .map_err(|error| Error::Decode(format!("{} {}: {error}", request.method, request.path)))
    }

    pub(crate) async fn send_unit(&self, request: Request) -> Result<(), Error> {
        self.execute(&request).await.map(drop)
    }

    /// The decoded body with the `ETag` header; `None` for 304 Not Modified.
    pub(crate) async fn send_tagged<T: DeserializeOwned>(&self, request: Request) -> Result<Option<Tagged<T>>, Error> {
        let response = match self.execute(&request).await {
            Ok(response) => response,
            Err(Error::Api(error)) if error.status == 304 => return Ok(None),
            Err(error) => return Err(error),
        };
        let value = serde_json::from_slice(&response.body)
            .map_err(|error| Error::Decode(format!("{} {}: {error}", request.method, request.path)))?;
        let etag = response.header("ETag").map(str::to_owned);
        let request_id = crate::transport::request_id(&response);
        Ok(Some(Tagged {
            value,
            etag,
            request_id,
        }))
    }

    /// Sends with retries, and once more with fresh credentials after a 401 when the source
    /// says it may help.
    async fn execute(&self, request: &Request) -> Result<HttpResponse, Error> {
        let url = self.url(request);
        let options = self.options.as_deref();
        let retry = options.and_then(|options| options.retry).unwrap_or(self.inner.retry);
        let (idempotent, idempotency_key) = Self::idempotency(request, options)?;
        let mut retries = 0;
        let mut attempt = 0;
        let mut refused = false;
        loop {
            let http = self
                .http_request(request, &url, refused, idempotency_key.as_deref())
                .await?;
            let outcome = self.attempt(http, attempt).await;
            attempt += 1;
            if let Ok(response) = &outcome {
                if response.is_success() {
                    return outcome.map_err(Error::from);
                }
                if response.status == 401 && !refused && request.auth && self.unauthorized(&url, response) {
                    refused = true;
                    continue;
                }
            }
            let Some(wait) = retry.delay(retries, idempotent, &outcome) else {
                return match outcome {
                    Ok(response) => Err(ApiError::from_response(&response).into()),
                    Err(error) => Err(error.into()),
                };
            };
            retries += 1;
            self.inner.sleeper.sleep(wait).await;
        }
    }

    fn idempotency(request: &Request, options: Option<&RequestOptions>) -> Result<(bool, Option<String>), Error> {
        if let Some(key) = options.and_then(|options| options.idempotency_key.clone()) {
            return Ok((true, Some(key)));
        }
        let key = match &request.idempotency_key {
            Some(key) => Some(key.clone()),
            None if !request.idempotent && request.method != "GET" => Some(crate::runtime::new_idempotency_key()?),
            None => None,
        };
        Ok((request.idempotent, key))
    }

    /// One send: throttle, per-request timeout, nonce bookkeeping and the observer.
    async fn attempt(&self, http: HttpRequest, attempt: u32) -> Result<HttpResponse, TransportError> {
        let inner = &self.inner;
        let _permit = inner
            .limiter
            .acquire(inner.clock.as_ref(), inner.sleeper.as_ref())
            .await;
        let started = inner.clock.now();
        let seen = inner.observer.as_ref().map(|_| http.clone());
        let url = http.url.clone();
        let send = inner.transport.send(http);
        let outcome = match self.options.as_deref().and_then(|options| options.timeout) {
            Some(limit) => tokio::time::timeout(limit, send).await.unwrap_or_else(|_| {
                Err(TransportError {
                    kind: TransportErrorKind::Timeout,
                    message: format!("no response within {limit:?}"),
                })
            }),
            None => send.await,
        };
        if let (Some(dpop), Ok(response)) = (&inner.dpop, &outcome) {
            dpop.observe(&url, response);
        }
        if let (Some(observer), Some(request)) = (&inner.observer, &seen) {
            let elapsed = inner.clock.now().duration_since(started).unwrap_or_default();
            observer(&Exchange::new(request, &outcome, attempt, elapsed));
        }
        outcome
    }

    fn unauthorized(&self, url: &str, response: &HttpResponse) -> bool {
        self.inner
            .auth
            .as_deref()
            .is_some_and(|auth| auth.unauthorized(url, response))
    }

    fn url(&self, request: &Request) -> String {
        let mut url = self.inner.base_url.clone();
        let base_path = url.path().trim_end_matches('/').to_owned();
        url.set_path(&format!("{base_path}{}", request.path));
        if !request.query.is_empty() {
            url.query_pairs_mut().extend_pairs(&request.query);
        }
        url.into()
    }

    async fn http_request(
        &self,
        request: &Request,
        url: &str,
        refused: bool,
        idempotency_key: Option<&str>,
    ) -> Result<HttpRequest, Error> {
        let mut headers = vec![
            ("User-Agent".to_owned(), self.inner.user_agent.clone()),
            ("Accept".to_owned(), "application/json".to_owned()),
        ];
        headers.extend(self.inner.default_headers.iter().cloned());
        if request.auth
            && let Some(auth) = &self.inner.auth
        {
            let target = AuthRequest {
                method: request.method,
                url,
                transport: self.inner.transport.as_ref(),
                refused,
            };
            headers.extend(auth.authorize(target).await?);
        }
        if let Some((content_type, _)) = &request.body {
            headers.push(("Content-Type".to_owned(), (*content_type).to_owned()));
        }
        headers.extend(request.headers.iter().cloned());
        if let Some(key) = idempotency_key {
            headers.push(("Idempotency-Key".to_owned(), key.to_owned()));
        }
        if let Some(options) = self.options.as_deref() {
            observe::override_headers(&mut headers, &options.headers);
        }
        Ok(HttpRequest {
            method: request.method,
            url: url.to_owned(),
            headers,
            body: request.body.as_ref().map(|(_, bytes)| bytes.clone()),
        })
    }
}
