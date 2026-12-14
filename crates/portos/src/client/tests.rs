use super::*;
use crate::params::ListEndpointsParams;
use crate::{
    auth::{ClientCredentials, Dpop, RefreshToken},
    test_support::{FakeTime, FakeTransport, RecordingSleeper, Yielding, json, with_headers},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use serde_json::json as j;
use std::sync::Mutex;

fn claims(proof: &str) -> serde_json::Value {
    serde_json::from_slice(&B64.decode(proof.split('.').nth(1).unwrap()).unwrap()).unwrap()
}

fn page() -> HttpResponse {
    json(200, &j!({"results": [], "paginationContext": {}}))
}

fn builder(transport: impl Transport + 'static) -> ClientBuilder {
    Client::builder()
        .base_url("https://api.test")
        .transport(transport)
        .sleeper(RecordingSleeper::default())
}

#[tokio::test]
async fn a_dpop_bound_token_sends_proofs_and_retries_once_with_the_nonce_a_401_asks_for() {
    let time = FakeTime::new();
    let dpop = Arc::new(Dpop::generate().with_clock(time.clone()));
    let refusal = with_headers(
        json(401, &j!({"code": "UNAUTHORIZED"})),
        &[
            ("WWW-Authenticate", r#"DPoP error="use_dpop_nonce""#),
            ("DPoP-Nonce", "n2"),
        ],
    );
    let transport = FakeTransport::new([Ok(refusal), Ok(page())]);
    let client = builder(transport.clone())
        .bearer_token("tok")
        .dpop(dpop)
        .build()
        .unwrap();
    client
        .endpoints()
        .list_endpoints(&ListEndpointsParams::default())
        .await
        .unwrap();
    let sent = transport.sent();
    assert_eq!(sent.len(), 2);
    for request in &sent {
        assert_eq!(request.header("Authorization"), Some("DPoP tok"));
        let proof = claims(request.header("DPoP").unwrap());
        assert_eq!(proof["htm"], "GET");
        assert_eq!(proof["htu"], "https://api.test/endpoints");
        assert_eq!(proof["ath"], B64.encode(<sha2::Sha256 as sha2::Digest>::digest(b"tok")));
    }
    assert!(claims(sent[0].header("DPoP").unwrap()).get("nonce").is_none());
    assert_eq!(claims(sent[1].header("DPoP").unwrap())["nonce"], "n2");
}

#[tokio::test]
async fn the_token_type_picks_the_scheme_and_token_requests_use_the_injected_transport() {
    let time = FakeTime::new();
    let dpop = Arc::new(Dpop::generate().with_clock(time.clone()));
    let transport = FakeTransport::new([
        Ok(json(
            200,
            &j!({"access_token": "bound", "token_type": "DPoP", "expires_in": 3600}),
        )),
        Ok(page()),
    ]);
    let source = RefreshToken::with_clock("https://auth.test/auth/token", "app", "r1", Arc::new(time.clone()))
        .dpop(dpop.clone());
    let client = builder(transport.clone()).token_source(source).build().unwrap();
    client
        .endpoints()
        .list_endpoints(&ListEndpointsParams::default())
        .await
        .unwrap();
    let sent = transport.sent();
    assert_eq!(sent[0].url, "https://auth.test/auth/token");
    assert!(sent[0].header("DPoP").is_some());
    assert_eq!(sent[1].header("Authorization"), Some("DPoP bound"));

    let bearer = FakeTransport::new([
        Ok(json(200, &j!({"access_token": "plain", "token_type": "Bearer"}))),
        Ok(page()),
    ]);
    let source = ClientCredentials::new("svc", "secret").dpop(dpop);
    let client = builder(bearer.clone()).token_source(source).build().unwrap();
    client
        .endpoints()
        .list_endpoints(&ListEndpointsParams::default())
        .await
        .unwrap();
    let sent = bearer.sent();
    assert!(sent[0].header("DPoP").is_some(), "the token request is still signed");
    assert_eq!(sent[1].header("Authorization"), Some("Bearer plain"));
    assert!(sent[1].header("DPoP").is_none());
}

#[tokio::test]
async fn the_throttle_caps_requests_in_flight() {
    let transport = Yielding::new(FakeTransport::new((0..6).map(|_| Ok(page()))));
    let client = builder(transport.clone())
        .throttle(Throttle::max_concurrent(2))
        .build()
        .unwrap();
    let params = ListEndpointsParams::default();
    let endpoints = client.endpoints();
    let call = || endpoints.list_endpoints(&params);
    let results = tokio::join!(call(), call(), call(), call(), call(), call());
    for result in [results.0, results.1, results.2, results.3, results.4, results.5] {
        result.unwrap();
    }
    assert_eq!(transport.peak(), 2);

    let unthrottled = Yielding::new(FakeTransport::new((0..3).map(|_| Ok(page()))));
    let client = builder(unthrottled.clone()).build().unwrap();
    let endpoints = client.endpoints();
    let call = || endpoints.list_endpoints(&params);
    let _ = tokio::join!(call(), call(), call());
    assert_eq!(unthrottled.peak(), 3);
}

#[tokio::test]
async fn the_token_bucket_spaces_requests_on_the_fake_clock() {
    let time = FakeTime::new();
    let transport = FakeTransport::new((0..4).map(|_| Ok(page())));
    let client = builder(transport.clone())
        .clock(time.clone())
        .sleeper(time.clone())
        .throttle(Throttle::default().per_second(2.0, 2))
        .build()
        .unwrap();
    for _ in 0..4 {
        client
            .endpoints()
            .list_endpoints(&ListEndpointsParams::default())
            .await
            .unwrap();
    }
    assert_eq!(time.slept(), [Duration::from_millis(500), Duration::from_millis(500)]);
}

#[tokio::test]
async fn the_observer_sees_every_attempt_redacted_and_errors_carry_the_request_id() {
    let refusal = with_headers(
        json(503, &j!({"code": "UNAVAILABLE", "message": "busy"})),
        &[("Retry-After", "1"), ("X-Request-Id", "req-1")],
    );
    let failure = with_headers(json(404, &j!({"code": "NOT_FOUND"})), &[("X-Request-Id", "req-2")]);
    let transport = FakeTransport::new([Ok(refusal), Ok(failure)]);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    let client = builder(transport)
        .bearer_token("secret-token")
        .default_header("X-Team", "home")
        .observer(move |exchange| {
            record.lock().unwrap().push((
                exchange.attempt,
                exchange.status,
                exchange.request_id.map(str::to_owned),
                format!("{:?}", exchange.request_headers),
            ));
        })
        .build()
        .unwrap();
    let error = client
        .endpoints()
        .list_endpoints(&ListEndpointsParams::default())
        .await
        .unwrap_err();
    assert_eq!(error.api().unwrap().request_id.as_deref(), Some("req-2"));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(
        (seen[0].0, seen[0].1, seen[0].2.as_deref()),
        (0, Some(503), Some("req-1"))
    );
    assert_eq!((seen[1].0, seen[1].1), (1, Some(404)));
    assert!(!seen[0].3.contains("secret-token"));
    assert!(seen[0].3.contains(r#"("Authorization", "<redacted>")"#));
    assert!(seen[0].3.contains(r#"("X-Team", "home")"#));
}

#[tokio::test]
async fn request_options_override_headers_retries_and_the_idempotency_key() {
    let transport = FakeTransport::new([Ok(json(503, &j!({}))), Ok(page())]);
    let client = builder(transport.clone())
        .default_header("X-Trace", "default")
        .build()
        .unwrap();
    let once = client.with_options(
        RequestOptions::new()
            .retry(RetryPolicy::none())
            .header("x-trace", "mine")
            .timeout(Duration::from_secs(5)),
    );
    let error = once
        .endpoints()
        .list_endpoints(&ListEndpointsParams::default())
        .await
        .unwrap_err();
    assert_eq!(error.api().unwrap().status, 503);
    let sent = transport.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].header("X-Trace"), Some("mine"));
    assert_eq!(
        sent[0]
            .headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("x-trace"))
            .count(),
        1
    );
    let keyed = client.with_options(RequestOptions::new().idempotency_key("key-1"));
    keyed
        .endpoints()
        .list_endpoints(&ListEndpointsParams::default())
        .await
        .unwrap();
    assert_eq!(transport.sent()[1].header("Idempotency-Key"), Some("key-1"));
}
