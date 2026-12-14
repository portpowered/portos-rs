# Changelog

All notable changes to the `portos` crate. Versions follow [Semantic Versioning](https://semver.org) (at 0.x, a
minor bump may break).

## 0.2.0

### Added

- OAuth flows in `portos::auth`: `OAuthClient` (authorization code with PKCE S256 and `state` check, device code
  per RFC 8628 with `interval`/`slow_down`/expiry handling, revocation, metadata discovery), `ClientCredentials`
  (secret in the body or HTTP Basic), `LoopbackRedirect` (a `127.0.0.1` redirect listener for desktop and CLI apps).
- `RefreshToken`: single-flight refresh (concurrent callers share one token request), `on_tokens` callback for
  rotated refresh tokens, confidential clients (`client_secret`), `resource`, `from_tokens`, and `Tokens` with
  `token_type`, `expires_at` and `scope`. `expires_in` may be a number or a string.
- DPoP (RFC 9449): `Dpop` signs ES256 proofs (`typ: dpop+jwt`, public `jwk`, `htm`, `htu`, `iat`, `jti`, `ath`),
  remembers each server's `DPoP-Nonce` and retries once on `use_dpop_nonce` (token endpoint and resource 401).
  `EcKey` is the in-memory key (`to_secret_bytes`/`from_secret_bytes`); implement `DpopKey` for a keystore. The
  resource scheme follows the token's `token_type`. `ClientBuilder::dpop` binds static and refresh tokens.
- `TokenSource::authorize` and `TokenSource::unauthorized` (default methods) so a source can return several headers
  and decide whether a 401 is worth one retry.
- Configuration: `ClientBuilder::http_client(reqwest::Client)`, `connect_timeout`, `throttle(Throttle)` (max
  concurrent requests and a requests-per-second token bucket, off by default), `clock`, `observer` (every attempt,
  credentials redacted), `default_header`, `user_agent_suffix`; `Client::with_options(RequestOptions)` for
  per-request timeout, retry policy, headers and `Idempotency-Key`; `Client::transport()`.
- `RetryPolicy` gains `multiplier`, `jitter` (equal jitter), `retryable_statuses`, `with_max_attempts` and
  `max_attempts`.
- `X-Request-Id` on `ApiError::request_id`, `Tagged::request_id` and `Exchange::request_id`.
- `transport::redact_headers` and `transport::SENSITIVE_HEADERS`; `ReqwestTransport::with_timeouts` and
  `from_client`.
- README: Authentication, Configuration and "Testing your integration" sections; README snippets compile as
  doctests and the testing example runs as `tests/readme_testing.rs`.

### Changed (breaking)

- `RetryPolicy` has new public fields (`multiplier`, `jitter`, `retryable_statuses`): struct literals need
  `..RetryPolicy::default()`.
- `RetryPolicy::default()` changed: 3 attempts in all (`max_retries` 3 → 2), first backoff 250 ms → 500 ms, and
  jitter on. Set `jitter: false` for exact delays in tests.
- Token-endpoint refusals are `Error::OAuth(OAuthError { status, error, description })` (were `Error::Auth`).
- `ApiError` and `Tagged` have a new `request_id` field: struct literals and exhaustive patterns break.
- `auth::Clock` now requires `Send + Sync`.
- `HttpRequest`'s `Debug` redacts `DPoP`, `Proxy-Authorization` and cookies as well as `Authorization`.
- The crate version is set in `crates/portos/Cargo.toml` (no longer `version.workspace`).
- New dependencies: `p256` (ECDSA), `sha2`, `base64`; tokio features `net` and `io-util` (for the loopback
  listener).

## 0.1.0

- First release: generated models, operations and capability builders; client with retries, `Retry-After`,
  idempotency keys, ETags, pagination, wrappers; static, callback and refresh-token auth.
