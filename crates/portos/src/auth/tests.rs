use super::*;
use crate::test_support::{FakeTime, FakeTransport, Yielding, field, form, json, with_headers};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use p256::ecdsa::{Signature, VerifyingKey, signature::Verifier};
use serde_json::{Value, json as j};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

const TOKEN_URL: &str = "https://auth.test/auth/token";

/// The header and claims of a proof whose signature verifies with the key in its own header.
fn verified(proof: &str) -> (Value, Value) {
    let parts: Vec<&str> = proof.split('.').collect();
    assert_eq!(parts.len(), 3);
    let decode = |part: &str| serde_json::from_slice::<Value>(&B64.decode(part).unwrap()).unwrap();
    let (header, claims) = (decode(parts[0]), decode(parts[1]));
    let coordinate = |name: &str| B64.decode(header["jwk"][name].as_str().unwrap()).unwrap();
    let point = [vec![4], coordinate("x"), coordinate("y")].concat();
    let key = VerifyingKey::from_sec1_bytes(&point).unwrap();
    let signature = Signature::from_slice(&B64.decode(parts[2]).unwrap()).unwrap();
    key.verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
        .unwrap();
    (header, claims)
}

fn oauth(transport: &FakeTransport, time: &FakeTime) -> OAuthClient {
    OAuthClient::builder("app-client")
        .issuer("https://auth.test")
        .transport(transport.clone())
        .clock(Arc::new(time.clone()))
        .sleeper(time.clone())
        .build()
        .unwrap()
}

#[test]
fn dpop_proofs_verify_and_carry_htm_htu_ath_and_a_fresh_jti() {
    let time = FakeTime::new();
    let dpop = Dpop::generate().with_clock(time.clone());
    let proof = dpop
        .proof("GET", "https://api.test/endpoints?owner=me#top", Some("access-1"))
        .unwrap();
    let (header, claims) = verified(proof.expose());
    assert_eq!(header["typ"], "dpop+jwt");
    assert_eq!(header["alg"], "ES256");
    assert_eq!(header["jwk"]["kty"], "EC");
    assert_eq!(header["jwk"]["crv"], "P-256");
    assert!(header["jwk"].get("d").is_none());
    assert_eq!(claims["htm"], "GET");
    assert_eq!(claims["htu"], "https://api.test/endpoints");
    assert_eq!(claims["iat"], 1_800_000_000);
    assert_eq!(claims["ath"], dpop::s256("access-1"));
    assert!(claims.get("nonce").is_none());
    let again = dpop.proof("GET", "https://api.test/endpoints", None).unwrap();
    let (_, second) = verified(again.expose());
    assert_ne!(claims["jti"], second["jti"]);
    assert!(second.get("ath").is_none());
    assert_eq!(dpop.thumbprint().len(), 43);
}

#[test]
fn an_ec_key_round_trips_through_its_secret_bytes() {
    let key = EcKey::generate();
    let restored = EcKey::from_secret_bytes(key.to_secret_bytes().expose()).unwrap();
    assert_eq!(key.public_jwk(), restored.public_jwk());
    assert!(EcKey::from_secret_bytes(&[0; 3]).is_err());
}

#[test]
fn pkce_requests_carry_the_s256_challenge_and_a_random_state() {
    let (transport, time) = (FakeTransport::default(), FakeTime::new());
    let client = oauth(&transport, &time);
    let request = client
        .create_authorization_request("http://127.0.0.1:8123/callback", &["endpoint:read", "message:send"])
        .unwrap();
    let url = url::Url::parse(&request.url).unwrap();
    assert_eq!(
        url.as_str().split('?').next(),
        Some("https://auth.test/oauth/authorize")
    );
    let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(query["client_id"], "app-client");
    assert_eq!(query["response_type"], "code");
    assert_eq!(query["redirect_uri"], "http://127.0.0.1:8123/callback");
    assert_eq!(query["code_challenge_method"], "S256");
    assert_eq!(query["code_challenge"], dpop::s256(request.code_verifier.expose()));
    assert_eq!(query["state"], request.state);
    assert_eq!(query["scope"], "endpoint:read message:send");
    assert_eq!(request.code_verifier.expose().len(), 43);
    let other = client
        .create_authorization_request("http://x/cb", &[] as &[&str])
        .unwrap();
    assert_ne!(other.state, request.state);
    assert!(!other.url.contains("scope="));
}

#[tokio::test]
async fn code_exchange_checks_state_and_posts_the_verifier_without_a_secret() {
    let time = FakeTime::new();
    let transport = FakeTransport::new([Ok(json(
        200,
        &j!({"access_token": "a1", "token_type": "Bearer", "expires_in": "86400", "refresh_token": "r1"}),
    ))]);
    let client = oauth(&transport, &time);
    let request = client
        .create_authorization_request("http://127.0.0.1:1/callback", &["endpoint:read"])
        .unwrap();
    let mismatch = client.exchange_code("code-1", "forged", &request).await;
    assert!(matches!(mismatch, Err(crate::Error::Auth(_))));
    assert_eq!(transport.sent().len(), 0);
    let tokens = client.exchange_code("code-1", &request.state, &request).await.unwrap();
    let sent = &transport.sent()[0];
    assert_eq!(sent.url, "https://auth.test/auth/token");
    assert_eq!(
        form(sent),
        [
            ("grant_type", "authorization_code"),
            ("code", "code-1"),
            ("redirect_uri", "http://127.0.0.1:1/callback"),
            ("code_verifier", request.code_verifier.expose().as_str()),
            ("client_id", "app-client"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
    );
    assert!(sent.header("DPoP").is_none() && sent.header("Authorization").is_none());
    assert_eq!(tokens.access_token.expose(), "a1");
    assert_eq!(tokens.expires_at, Some(time.now() + Duration::from_hours(24)));
    assert!(!tokens.is_dpop());
}

#[tokio::test]
async fn concurrent_callers_share_one_refresh_and_rotations_reach_on_tokens() {
    let time = FakeTime::new();
    let transport = FakeTransport::new([
        Ok(json(
            200,
            &j!({"access_token": "a1", "expires_in": 3600, "refresh_token": "r2"}),
        )),
        Ok(json(
            200,
            &j!({"access_token": "a2", "expires_in": 3600, "refresh_token": "r3"}),
        )),
    ]);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    let source = Arc::new(
        RefreshToken::with_clock(TOKEN_URL, "app-client", "r1", Arc::new(time.clone())).on_tokens(move |tokens| {
            record
                .lock()
                .unwrap()
                .push(tokens.refresh_token.clone().unwrap().expose().clone());
        }),
    );
    let slow = Yielding::new(transport.clone());
    let (a, b, c) = tokio::join!(
        source.access_token(&slow, false),
        source.access_token(&slow, false),
        source.access_token(&slow, false)
    );
    for token in [a, b, c] {
        assert_eq!(token.unwrap().expose(), "a1");
    }
    assert_eq!(transport.sent().len(), 1);
    assert_eq!(field(&transport.sent()[0], "refresh_token").as_deref(), Some("r1"));
    time.advance(Duration::from_secs(3600 - 59));
    assert_eq!(source.access_token(&transport, false).await.unwrap().expose(), "a2");
    assert_eq!(field(&transport.sent()[1], "refresh_token").as_deref(), Some("r2"));
    assert_eq!(*seen.lock().unwrap(), ["r2", "r3"]);
    assert_eq!(source.current_refresh_token().await.expose(), "r3");
}

#[tokio::test]
async fn client_credentials_send_the_secret_in_the_body_or_with_basic() {
    let transport = FakeTransport::new([
        Ok(json(200, &j!({"access_token": "a1", "expires_in": 60}))),
        Ok(json(200, &j!({"access_token": "a2", "expires_in": 60}))),
    ]);
    let body = ClientCredentials::new("port1/clients/c1", "s&1").scopes(["endpoint:read", "message:send"]);
    assert_eq!(body.access_token(&transport, false).await.unwrap().expose(), "a1");
    let basic = ClientCredentials::new("port1/clients/c1", "s&1").auth_style(ClientAuthStyle::Basic);
    assert_eq!(basic.access_token(&transport, false).await.unwrap().expose(), "a2");
    let sent = transport.sent();
    assert_eq!(
        form(&sent[0]),
        [
            ("grant_type", "client_credentials"),
            ("scope", "endpoint:read message:send"),
            ("client_id", "port1/clients/c1"),
            ("client_secret", "s&1"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
    );
    assert!(sent[0].header("Authorization").is_none());
    assert_eq!(sent[0].url, crate::generated::TOKEN_URL);
    let expected = base64::engine::general_purpose::STANDARD.encode("port1%2Fclients%2Fc1:s%261");
    assert_eq!(
        sent[1].header("Authorization"),
        Some(format!("Basic {expected}").as_str())
    );
    assert_eq!(
        form(&sent[1]),
        [("grant_type".to_owned(), "client_credentials".to_owned())]
    );
}

fn device_code() -> serde_json::Value {
    j!({"device_code": "dc", "user_code": "ABCD-1234", "verification_uri": "https://example.test/verify",
        "expires_in": 1800, "interval": 5})
}

#[tokio::test]
async fn device_flow_signs_with_dpop_and_polls_with_slow_down_on_the_fake_sleeper() {
    let time = FakeTime::new();
    let pending = || Ok(json(400, &j!({"error": "authorization_pending"})));
    let transport = FakeTransport::new([
        Ok(json(200, &device_code())),
        pending(),
        Ok(json(400, &j!({"error": "slow_down"}))),
        pending(),
        Ok(json(
            200,
            &j!({"access_token": "a1", "token_type": "DPoP", "refresh_token": "r1", "expires_in": 3600}),
        )),
    ]);
    let client = OAuthClient::builder("device-client")
        .issuer("https://auth.test")
        .resource("https://api.test")
        .transport(transport.clone())
        .clock(Arc::new(time.clone()))
        .sleeper(time.clone())
        .build()
        .unwrap();
    let device = client.start_device_authorization(&["endpoint:read"]).await.unwrap();
    assert_eq!(device.user_code, "ABCD-1234");
    let tokens = client.poll_device_token(&device).await.unwrap();
    assert!(tokens.is_dpop());
    assert_eq!(time.slept(), [5, 10, 10].map(Duration::from_secs));
    let sent = transport.sent();
    assert_eq!(sent[0].url, "https://auth.test/auth/device-authorization");
    assert_eq!(field(&sent[0], "resource").as_deref(), Some("https://api.test"));
    assert_eq!(field(&sent[0], "scope").as_deref(), Some("endpoint:read"));
    assert_eq!(field(&sent[1], "grant_type").as_deref(), Some(DEVICE_GRANT_FOR_TESTS));
    assert_eq!(field(&sent[1], "device_code").as_deref(), Some("dc"));
    let jkt = client.dpop().unwrap().thumbprint();
    for request in &sent {
        let (header, claims) = verified(request.header("DPoP").unwrap());
        assert_eq!(claims["htm"], "POST");
        assert_eq!(claims["htu"], request.url);
        let restored = Dpop::new(PublicOnly(serde_json::from_value(header["jwk"].clone()).unwrap()));
        assert_eq!(restored.thumbprint(), jkt);
    }
    let refresh = client.refresh_source(tokens).unwrap();
    assert_eq!(refresh.current_refresh_token().await.expose(), "r1");
}

const DEVICE_GRANT_FOR_TESTS: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// A key that only knows its public half, to compute a thumbprint.
struct PublicOnly(PublicJwk);

impl DpopKey for PublicOnly {
    fn public_jwk(&self) -> PublicJwk {
        self.0.clone()
    }

    fn sign(&self, _: &[u8]) -> Result<Vec<u8>, crate::Error> {
        Err(crate::Error::Auth("public key only".to_owned()))
    }
}

#[tokio::test]
async fn device_polling_stops_when_the_code_expires() {
    let time = FakeTime::new();
    let pending = || Ok(json(400, &j!({"error": "authorization_pending"})));
    let transport = FakeTransport::new([pending(), pending(), pending()]);
    let client = oauth(&transport, &time);
    let mut device: DeviceAuthorization = serde_json::from_value(device_code()).unwrap();
    device.expires_in = 12;
    let error = client.poll_device_token(&device).await.err().unwrap();
    assert!(
        matches!(error, crate::Error::OAuth(ref e) if e.error == "expired_token"),
        "{error}"
    );
    assert_eq!(time.slept(), [5, 5].map(Duration::from_secs));
    let denied = FakeTransport::new([Ok(json(400, &j!({"error": "access_denied"})))]);
    let error = oauth(&denied, &time).poll_device_token(&device).await.err().unwrap();
    assert!(matches!(error, crate::Error::OAuth(ref e) if e.error == "access_denied"));
}

#[tokio::test]
async fn the_token_endpoint_nonce_is_stored_and_the_request_retried_once() {
    let time = FakeTime::new();
    let dpop = Arc::new(Dpop::generate().with_clock(time.clone()));
    let transport = FakeTransport::new([
        Ok(with_headers(
            json(400, &j!({"error": "use_dpop_nonce"})),
            &[("DPoP-Nonce", "n1")],
        )),
        Ok(json(
            200,
            &j!({"access_token": "a1", "token_type": "DPoP", "refresh_token": "r2"}),
        )),
    ]);
    let source = RefreshToken::with_clock(TOKEN_URL, "app-client", "r1", Arc::new(time.clone())).dpop(dpop.clone());
    assert_eq!(source.access_token(&transport, false).await.unwrap().expose(), "a1");
    let sent = transport.sent();
    assert_eq!(sent.len(), 2);
    let (_, first) = verified(sent[0].header("DPoP").unwrap());
    let (_, second) = verified(sent[1].header("DPoP").unwrap());
    assert!(first.get("nonce").is_none());
    assert_eq!(second["nonce"], "n1");
    assert_eq!(dpop.nonce("https://auth.test/other").as_deref(), Some("n1"));
}

#[tokio::test]
async fn revocation_and_discovery_use_the_issuer_endpoints() {
    let time = FakeTime::new();
    let transport = FakeTransport::new([
        Ok(json(200, &j!({}))),
        Ok(json(
            200,
            &j!({"issuer": "https://auth.test", "authorization_endpoint": "https://auth.test/oauth/authorize",
                 "token_endpoint": "https://auth.test/auth/token", "revocation_endpoint": "https://auth.test/auth/revoke",
                 "device_authorization_endpoint": "https://auth.test/auth/device-authorization",
                 "dpop_signing_alg_values_supported": ["ES256"]}),
        )),
    ]);
    let client = oauth(&transport, &time);
    client.revoke("r1", Some("refresh_token")).await.unwrap();
    let metadata = client.discover().await.unwrap();
    let sent = transport.sent();
    assert_eq!(sent[0].url, "https://auth.test/auth/revoke");
    assert_eq!(
        form(&sent[0]),
        [
            ("token", "r1"),
            ("token_type_hint", "refresh_token"),
            ("client_id", "app-client")
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
    );
    assert_eq!(sent[1].method, "GET");
    assert_eq!(sent[1].url, "https://auth.test/.well-known/oauth-authorization-server");
    assert_eq!(metadata.dpop_signing_alg_values_supported, ["ES256"]);
    let rebuilt = OAuthClient::builder("c").metadata(&metadata).build().unwrap();
    assert_eq!(rebuilt.token_url(), "https://auth.test/auth/token");
}

#[tokio::test]
async fn the_loopback_redirect_returns_code_and_state() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let redirect = LoopbackRedirect::bind(0).await.unwrap();
    let uri = url::Url::parse(&redirect.redirect_uri()).unwrap();
    assert_eq!(uri.path(), "/callback");
    let port = uri.port().unwrap();
    let browser = tokio::spawn(async move {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        stream
            .write_all(b"GET /callback?code=c%201&state=s1 HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        let mut page = String::new();
        stream.read_to_string(&mut page).await.unwrap();
        page
    });
    let callback = redirect.wait().await.unwrap();
    assert_eq!(
        callback,
        Callback {
            code: "c 1".to_owned(),
            state: "s1".to_owned()
        }
    );
    assert!(browser.await.unwrap().starts_with("HTTP/1.1 200"));
}

#[test]
fn tokens_debug_hides_the_tokens() {
    let mut tokens = Tokens::bearer("very-secret-access");
    tokens.refresh_token = Some(Secret::new("very-secret-refresh".to_owned()));
    let shown = format!("{tokens:?}");
    assert!(!shown.contains("very-secret"), "{shown}");
}
