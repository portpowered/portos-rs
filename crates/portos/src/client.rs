use crate::{
    ApiError, Error,
    auth::{RefreshToken, StaticToken, TokenSource},
    retry::{RetryPolicy, Sleeper, TokioSleeper},
    runtime::Request,
    transport::{HttpRequest, HttpResponse, ReqwestTransport, Transport},
};
use serde::de::DeserializeOwned;
use std::{fmt, sync::Arc, time::Duration};

/// A response body with its `ETag` header (send it back as `If-Match` or `If-None-Match`).
#[derive(Clone, Debug, PartialEq)]
pub struct Tagged<T> {
    pub value: T,
    pub etag: Option<String>,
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
}

struct Inner {
    base_url: url::Url,
    transport: Arc<dyn Transport>,
    auth: Option<Arc<dyn TokenSource>>,
    retry: RetryPolicy,
    sleeper: Arc<dyn Sleeper>,
    user_agent: String,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("base_url", &self.inner.base_url.as_str())
            .field("auth", &self.inner.auth.is_some())
            .field("retry", &self.inner.retry)
            .finish_non_exhaustive()
    }
}

/// Configures a [`Client`]. Defaults: the contract's production base URL, a reqwest
/// transport with a 30 s timeout, [`RetryPolicy::default`], no auth.
pub struct ClientBuilder {
    base_url: String,
    timeout: Duration,
    transport: Option<Arc<dyn Transport>>,
    auth: Option<Arc<dyn TokenSource>>,
    retry: RetryPolicy,
    sleeper: Arc<dyn Sleeper>,
    user_agent_suffix: Option<String>,
}

impl Default for ClientBuilder {
    fn default() -> Self {
        Self {
            base_url: crate::generated::DEFAULT_BASE_URL.to_owned(),
            timeout: Duration::from_secs(30),
            transport: None,
            auth: None,
            retry: RetryPolicy::default(),
            sleeper: Arc::new(TokioSleeper),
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

    /// Per-request timeout of the default transport.
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// A static bearer token.
    #[must_use]
    pub fn bearer_token(self, token: impl Into<String>) -> Self {
        self.token_source(StaticToken::new(token))
    }

    /// The OAuth refresh-token grant against the contract's token URL.
    #[must_use]
    pub fn refresh_token(self, client_id: impl Into<String>, refresh_token: impl Into<String>) -> Self {
        self.token_source(RefreshToken::new(client_id, refresh_token))
    }

    /// Any token source, such as [`crate::auth::TokenCallback`].
    #[must_use]
    pub fn token_source(mut self, source: impl TokenSource + 'static) -> Self {
        self.auth = Some(Arc::new(source));
        self
    }

    /// A `portos_auth` sign-in (for example `portos_auth::AuthClient`).
    #[cfg(feature = "auth")]
    #[must_use]
    pub fn portos_auth(self, provider: Arc<dyn portos_auth::TokenProvider>) -> Self {
        self.token_source(crate::auth::PortosAuth(provider))
    }

    #[must_use]
    pub fn retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// Replaces the HTTP transport (tests use a fake one).
    #[must_use]
    pub fn transport(mut self, transport: impl Transport + 'static) -> Self {
        self.transport = Some(Arc::new(transport));
        self
    }

    /// Replaces the retry sleeper (tests record instead of waiting).
    #[must_use]
    pub fn sleeper(mut self, sleeper: impl Sleeper + 'static) -> Self {
        self.sleeper = Arc::new(sleeper);
        self
    }

    /// Appended to the User-Agent, for example `my-app/1.2`.
    #[must_use]
    pub fn user_agent_suffix(mut self, suffix: impl Into<String>) -> Self {
        self.user_agent_suffix = Some(suffix.into());
        self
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
            None => Arc::new(ReqwestTransport::new(self.timeout)?),
        };
        let user_agent = match self.user_agent_suffix {
            Some(suffix) => format!("{} {suffix}", user_agent()),
            None => user_agent(),
        };
        Ok(Client {
            inner: Arc::new(Inner {
                base_url,
                transport,
                auth: self.auth,
                retry: self.retry,
                sleeper: self.sleeper,
                user_agent,
            }),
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
        Ok(Some(Tagged { value, etag }))
    }

    /// Sends with retries, and one fresh token after a 401 when the source can refresh.
    async fn execute(&self, request: &Request) -> Result<HttpResponse, Error> {
        let url = self.url(request);
        let idempotency_key = match &request.idempotency_key {
            Some(key) => Some(key.clone()),
            None if !request.idempotent && request.method != "GET" => Some(crate::runtime::new_idempotency_key()?),
            None => None,
        };
        let mut retry = 0;
        let mut refused = false;
        loop {
            let mut http = self.http_request(request, &url, refused).await?;
            if let Some(key) = &idempotency_key {
                http.headers.push(("Idempotency-Key".to_owned(), key.clone()));
            }
            let outcome = self.inner.transport.send(http).await;
            if let Ok(response) = &outcome {
                if response.is_success() {
                    return outcome.map_err(Error::from);
                }
                if response.status == 401 && !refused && request.auth && self.can_refresh() {
                    refused = true;
                    continue;
                }
            }
            let Some(wait) = self.inner.retry.delay(retry, request.idempotent, &outcome) else {
                return match outcome {
                    Ok(response) => Err(ApiError::from_response(&response).into()),
                    Err(error) => Err(error.into()),
                };
            };
            retry += 1;
            self.inner.sleeper.sleep(wait).await;
        }
    }

    fn can_refresh(&self) -> bool {
        self.inner.auth.as_deref().is_some_and(TokenSource::can_refresh)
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

    async fn http_request(&self, request: &Request, url: &str, refused: bool) -> Result<HttpRequest, Error> {
        let mut headers = vec![
            ("User-Agent".to_owned(), self.inner.user_agent.clone()),
            ("Accept".to_owned(), "application/json".to_owned()),
        ];
        if request.auth
            && let Some(auth) = &self.inner.auth
        {
            let token = auth.access_token(self.inner.transport.as_ref(), refused).await?;
            headers.push(("Authorization".to_owned(), format!("Bearer {}", token.expose())));
        }
        if let Some((content_type, _)) = &request.body {
            headers.push(("Content-Type".to_owned(), (*content_type).to_owned()));
        }
        headers.extend(request.headers.iter().cloned());
        Ok(HttpRequest {
            method: request.method,
            url: url.to_owned(),
            headers,
            body: request.body.as_ref().map(|(_, bytes)| bytes.clone()),
        })
    }
}
