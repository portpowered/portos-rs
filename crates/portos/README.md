# portos

[![crates.io](https://img.shields.io/crates/v/portos.svg)](https://crates.io/crates/portos)
[![docs.rs](https://img.shields.io/docsrs/portos)](https://docs.rs/portos)

Rust client for the Port OS REST API. Models, operations, capability message builders and
error constants are generated from the Port OS contract; the runtime (HTTP, retries, auth,
throttling, pagination, wrappers) is hand-written.

## Install

```sh
cargo add portos tokio --features tokio/macros,tokio/rt-multi-thread
```

```toml
[dependencies]
portos = "0.2"                                 # feature: "envelopes"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

- `envelopes`: the per-message capability envelope types (typed variants of
  `CapabilityRequestMessage` / `CapabilityResponseMessage`). Off by default: they are half the
  models and roughly half the compile time.

## First call

```rust,no_run
use portos::{Client, Target, capabilities::power};

# async fn run() -> Result<(), portos::Error> {
let client = Client::with_token(std::env::var("PORTOS_ACCESS_TOKEN").unwrap_or_default())?;
for endpoint in client.list_endpoints().await? {
    println!("{} {}", endpoint.id, endpoint.name.value);
}
let lamp = &client.find_endpoints_by_name("Floor lamp").await?[0];
let request = client.control(Target::endpoint(&lamp.id), &power::turn_off()).await?;
let done = client.wait_for_result(&request).await?;
println!("{}", done.status);
# Ok(())
# }
```

Examples: `cargo run -p portos --example list_endpoints` and `--example control_simulator`
(creates a simulated light, controls it, deletes it).

## Authentication

Every flow ends in a `TokenSource` the client asks for headers before each request. Tokens are
held in `portos::auth::Secret` (no `Debug`, `Display` or `Serialize`; `Tokens` debug-prints `<redacted>`), and
nothing in the crate logs them. The OAuth endpoints default to `https://auth.portoperatingsystem.com`
(`OAuthClient::discover` reads its metadata).

**Static token**: one you already hold.

```rust,no_run
async fn static_token() -> Result<(), portos::Error> {
    let client = portos::Client::builder().bearer_token("ACCESS_TOKEN").build()?;
    client.list_endpoints().await?;
    Ok(())
}
```

**Callback**: your own async provider, called for every request (and again after a 401).

```rust,no_run
use portos::auth::TokenCallback;

async fn callback() -> Result<(), portos::Error> {
    let client = portos::Client::builder()
        .token_source(TokenCallback::new(|| async { Ok("ACCESS_TOKEN".to_owned()) }))
        .build()?;
    client.list_endpoints().await?;
    Ok(())
}
```

**Refresh token**: the access token is cached until 60 s before it expires; concurrent calls
share one refresh; a rotated refresh token reaches `on_tokens` (store it there); a 401 triggers
one refresh and one retry.

```rust,no_run
use portos::auth::RefreshToken;

async fn refresh(stored_refresh_token: String) -> Result<(), portos::Error> {
    let source = RefreshToken::new("CLIENT_ID", stored_refresh_token).on_tokens(|tokens| {
        if let Some(rotated) = &tokens.refresh_token {
            let _ = rotated.expose(); // write it to your secret store
        }
    });
    let client = portos::Client::builder().token_source(source).build()?;
    client.list_endpoints().await?;
    Ok(())
}
```

**Client credentials**: a confidential client. The secret goes in the form body by default, or
with HTTP Basic (`ClientAuthStyle::Basic`); tokens are cached until they expire.

```rust,no_run
use portos::auth::{ClientAuthStyle, ClientCredentials};

async fn client_credentials() -> Result<(), portos::Error> {
    let source = ClientCredentials::new("CLIENT_ID", "CLIENT_SECRET")
        .auth_style(ClientAuthStyle::Basic)
        .scopes(["endpoint:read", "message:send"]);
    let client = portos::Client::builder().token_source(source).build()?;
    client.list_endpoints().await?;
    Ok(())
}
```

**Authorization code with PKCE**: S256 challenge, random `state` (checked on exchange), and a
loopback redirect listener for desktop and CLI apps.

```rust,no_run
use portos::auth::{LoopbackRedirect, OAuthClient};

async fn pkce() -> Result<(), portos::Error> {
    let oauth = OAuthClient::builder("CLIENT_ID").build()?;
    let redirect = LoopbackRedirect::bind(0).await?; // 0 = any free port
    let request = oauth.create_authorization_request(&redirect.redirect_uri(), &["endpoint:read"])?;
    println!("Open {}", request.url);
    let callback = redirect.wait().await?;
    let tokens = oauth.exchange_code(&callback.code, &callback.state, &request).await?;
    let client = portos::Client::builder().token_source(oauth.refresh_source(tokens)?).build()?;
    client.list_endpoints().await?;
    Ok(())
}
```

**Device code** (RFC 8628): for devices without a browser. Port OS binds device-flow refresh
tokens to a DPoP key, which the client generates in memory and signs with automatically; polling
honours `interval` and `slow_down`.

```rust,no_run
use portos::auth::OAuthClient;

async fn device_code() -> Result<(), portos::Error> {
    let oauth = OAuthClient::builder("CLIENT_ID").build()?;
    let device = oauth.start_device_authorization(&["endpoint:read"]).await?;
    println!("Visit {} and enter {}", device.verification_uri, device.user_code);
    let tokens = oauth.poll_device_token(&device).await?;
    let client = portos::Client::builder().token_source(oauth.refresh_source(tokens)?).build()?;
    client.list_endpoints().await?;
    Ok(())
}
```

**DPoP** (RFC 9449): ES256 proofs with `htm`, `htu`, `iat`, `jti`, `ath` and server nonces
(a `use_dpop_nonce` refusal is retried once with the nonce). Token requests carry a proof; the
resource scheme follows the token's `token_type` (`DPoP` → `Authorization: DPoP` plus a proof,
`Bearer` → `Bearer`). Keep the key with `EcKey::to_secret_bytes`, or implement `DpopKey` to
keep it in a keystore.

```rust,no_run
use portos::auth::{Dpop, EcKey, OAuthClient};
use std::sync::Arc;

async fn dpop(stored_key: &[u8]) -> Result<(), portos::Error> {
    let dpop = Arc::new(Dpop::new(EcKey::from_secret_bytes(stored_key)?));
    let oauth = OAuthClient::builder("CLIENT_ID").dpop(dpop.clone()).build()?;
    let device = oauth.start_device_authorization(&["endpoint:read"]).await?;
    let tokens = oauth.poll_device_token(&device).await?;
    let client = portos::Client::builder()
        .token_source(oauth.refresh_source(tokens)?)
        .dpop(dpop) // also binds a static `bearer_token` to this key
        .build()?;
    client.list_endpoints().await?;
    Ok(())
}
```

**Revocation**: `oauth.revoke(token, Some("refresh_token")).await?`.

## Configuration

**HTTP client injection**: pass your own `reqwest::Client` (proxies, TLS roots, pools), or any
`portos::transport::Transport`. Token, device and revocation requests go through the same
transport.

```rust,no_run
use std::time::Duration;

fn http_client() -> Result<portos::Client, portos::Error> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|error| portos::Error::Config(error.to_string()))?;
    portos::Client::builder().bearer_token("ACCESS_TOKEN").http_client(http).build()
}
```

**Retries, throttling and request options**: `RetryPolicy::default()` makes 3 attempts with
exponential backoff (0.5 s doubling, at most 8 s, equal jitter) on transport errors, 429, 502,
503 and 504, and honours `Retry-After` (at most 60 s). Only idempotent requests retry, plus
writes with an `Idempotency-Key` (the client adds one); other writes retry only connect errors
and 429/503 with `Retry-After`. Throttling is off by default.

```rust,no_run
use portos::{RequestOptions, Throttle, retry::RetryPolicy};
use std::time::Duration;

async fn tuned() -> Result<(), portos::Error> {
    let client = portos::Client::builder()
        .bearer_token("ACCESS_TOKEN")
        .base_url("https://api.portoperatingsystem.com/v1")
        .timeout(Duration::from_secs(30))
        .retry(RetryPolicy::with_max_attempts(5))
        .throttle(Throttle::max_concurrent(4).per_second(10.0, 20))
        .user_agent_suffix("my-app/1.2")
        .default_header("X-Team", "home")
        .observer(|exchange| {
            // Authorization and DPoP headers arrive redacted.
            eprintln!("{} {} -> {:?} ({:?})", exchange.method, exchange.url, exchange.status, exchange.request_id);
        })
        .build()?;
    let patient = client.with_options(
        RequestOptions::new()
            .timeout(Duration::from_secs(90))
            .retry(RetryPolicy::none())
            .header("Prefer", "wait=60"),
    );
    patient.list_endpoints().await?;
    Ok(())
}
```

- The sleeper (`ClientBuilder::sleeper`) and clock (`ClientBuilder::clock`) are injectable, so
  tests never wait.
- `ApiError::request_id`, `Tagged::request_id` and `Exchange::request_id` carry the response's
  `X-Request-Id`; quote it when you report a problem.
- `portos::transport::redact_headers` redacts `Authorization`, `Proxy-Authorization`, `DPoP` and
  cookies for your own logging; `HttpRequest`'s `Debug` already does.

## Testing your integration

Pass a fake `Transport` and a recording `Sleeper`: assert what was sent and script what comes
back, with no network and no waiting. This is `tests/readme_testing.rs`, run by `cargo test`:

```rust,ignore
//! The "Testing your integration" example in the README is this file, verbatim.
#![allow(clippy::unwrap_used)]

use portos::{
    Client, Target,
    capabilities::power,
    retry::{SleepFuture, Sleeper},
    transport::{HttpRequest, HttpResponse, Transport, TransportFuture},
};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

/// Answers with canned responses and keeps every request it was sent.
#[derive(Clone, Default)]
struct FakeTransport {
    responses: Arc<Mutex<VecDeque<HttpResponse>>>,
    requests: Arc<Mutex<Vec<HttpRequest>>>,
}

impl FakeTransport {
    fn reply(&self, status: u16, headers: &[(&str, &str)], body: &str) {
        self.responses.lock().unwrap().push_back(HttpResponse {
            status,
            headers: headers.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect(),
            body: body.as_bytes().to_vec(),
        });
    }
}

impl Transport for FakeTransport {
    fn send(&self, request: HttpRequest) -> TransportFuture<'_> {
        self.requests.lock().unwrap().push(request);
        let response = self.responses.lock().unwrap().pop_front().unwrap();
        Box::pin(async move { Ok(response) })
    }
}

/// Records each wait instead of waiting, so retries take no time.
#[derive(Clone, Default)]
struct RecordingSleeper(Arc<Mutex<Vec<Duration>>>);

impl Sleeper for RecordingSleeper {
    fn sleep(&self, duration: Duration) -> SleepFuture<'_> {
        self.0.lock().unwrap().push(duration);
        Box::pin(async {})
    }
}

#[tokio::test]
async fn turning_off_the_lamp_retries_after_a_429() {
    let (transport, sleeper) = (FakeTransport::default(), RecordingSleeper::default());
    transport.reply(429, &[("Retry-After", "2")], r#"{"code":"TOO_MANY_REQUESTS"}"#);
    transport.reply(202, &[], r#"{"id":"req-1","status":"QUEUED"}"#);
    let client = Client::builder()
        .bearer_token("test-token")
        .transport(transport.clone())
        .sleeper(sleeper.clone())
        .build()
        .unwrap();

    let request = client
        .control(Target::endpoint("me/ep/lamp"), &power::turn_off())
        .await
        .unwrap();

    assert_eq!(request.id, "req-1");
    assert_eq!(*sleeper.0.lock().unwrap(), [Duration::from_secs(2)]);
    let sent = transport.requests.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1].method, "POST");
    assert!(sent[1].url.ends_with("/message-requests"));
    assert_eq!(sent[1].header("Authorization"), Some("Bearer test-token"));
    // Both attempts carry the same Idempotency-Key, so the retry cannot act twice.
    assert_eq!(sent[0].header("Idempotency-Key"), sent[1].header("Idempotency-Key"));
    let body: serde_json::Value = serde_json::from_slice(sent[1].body.as_deref().unwrap()).unwrap();
    assert_eq!(body["target"]["id"], "me/ep/lamp");
    assert_eq!(body["message"]["header"]["name"], "turn-off");
}
```

## Runtime behaviour

- Operations: `client.<group>().<operation>(&params, &body)`, one async method per
  operationId in snake_case. Parameters are in `portos::params::<OperationId>Params`.
- Retries: see [Configuration](#configuration).
- `Idempotency-Key`: left `None` in params, the client sends a random UUID and reuses it across
  retries, which makes those writes retry-safe. `portos::new_idempotency_key()` gives you one
  to keep across restarts.
- ETags: single-resource reads also have `<operation>_with_etag`, returning
  `Tagged { value, etag }`, or `None` on 304 Not Modified. Send etags back as `If-Match`
  (`portos::quoted` adds the quotes a body `etag` field may lack).
- Errors: `Error::Api(ApiError { status, code, family, message, details, retry_after, request_id, .. })`;
  compare `code` with `portos::errors::codes::*`. Token-endpoint refusals are
  `Error::OAuth(OAuthError { status, error, description })`.
- Pagination: paginated operations also have `<operation>_pages(params)`, a `Pages` with
  `next_page()` and `all_items()`; it follows `paginationContext.nextToken`.
- User-Agent: `portos-rust/<crate version> contract/<contract version>`, plus your
  `user_agent_suffix`.

## Wrappers

`list_endpoints`, `query_endpoints(query)`, `find_endpoints_by_name`, `control(target, message)`
(`POST /message-requests`), `control_with(.., response_type)`, `wait_for_result(request)`
(long-polls `getMessageRequest` with `If-None-Match` and `Prefer: wait=30`), `endpoint_state`,
`read_attribute(endpoint_id, capability::attributes::X)`, `list_subscriptions`,
`create_subscription`, `delete_subscription(id)` (reads the etag for `If-Match`).

## Generated code and naming

`src/generated/` is written only by [portos-sdkgen](https://github.com/portpowered/portos-sdkgen), from the
`@portpowered/reference-data` release that [`contract.json`](contract.json) names, with the generator version it pins.
CI regenerates and fails on any difference. From the repository root (needs Go and bash):

```sh
scripts/generate.sh                                  # PORTOS_SDKGEN=<checkout> uses a local portos-sdkgen
```

Generated files start with `// Code generated by portos-sdkgen. DO NOT EDIT.`, are
deterministic and rustfmt-formatted (the emitter runs `rustfmt` with this workspace's
toolchain); never edit them by hand.

- Types keep the contract's PascalCase names (`Model` suffix when they would clash with a
  Rust or prelude name); fields and methods are snake_case with `#[serde(rename)]` to the wire
  name; keywords use `r#`.
- Optional fields are `Option<T>`; optional and nullable fields are `Option<Option<T>>`
  (absent = `None`, JSON null = `Some(None)`). Objects decode leniently (`#[serde(default)]`).
  `additionalProperties` land in a flattened `extra` map.
- Enums are open: `#[non_exhaustive]` with `Unknown(String)` (or `Unknown(i64)`), written back
  unchanged.
- Unions with a discriminator, or with at most 8 structurally distinct variants, are enums with
  an `Unknown(serde_json::Value)` fallback. Larger or ambiguous discriminator-less unions (the
  capability message unions) are raw JSON newtypes: build them with `From<Variant>`, read them
  with `decode::<Variant>()`, which checks the variant's header constants first.
- Capabilities: `portos::capabilities::<name>` has `NAME`, `VERSION`, `NAMESPACE`, one builder
  per inbound message (`power::turn_off()`, `brightness::set_brightness(40)`) returning a
  `CapabilityMessage<Payload>` (adjust optional body fields with `.with(|body| ..)`), payload
  type aliases, and `attributes::X: Attribute<T>` descriptors.

## Tests

`cargo test -p portos` runs unit tests with a fake transport, a fake clock and a recording
sleeper (no network, no waiting); the README's snippets compile as doctests. `tests/live.rs` runs against Port OS only when `PORTOS_ACCESS_TOKEN` is set:
a sign-in check, a paginated list, a query, and a simulator it creates, controls and deletes.
