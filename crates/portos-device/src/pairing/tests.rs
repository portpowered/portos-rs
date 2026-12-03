use super::*;

const PLUGIN: &str = "port1/systems/zero/plugins/synthetic";
const MODEL: &str = "Synthetic";
const SIGN_IN: &str = "synthetic-sign-in-a";
const NEXT_SIGN_IN: &str = "synthetic-sign-in-b";

#[tokio::test]
async fn endpoint_install_resumes_the_committed_exchange_and_keeps_the_read_back_endpoint() {
    let home = tempfile::tempdir().unwrap();
    let first = EndpointRegistration::open(home.path()).unwrap();
    let pending = first.exchange("Hall Echo", SIGN_IN).await.unwrap().unwrap();
    let key = pending.key().to_owned();
    let body = serde_json::to_value(pending.request(PLUGIN, MODEL)).unwrap();
    let device = body["pluginAuthenticationData"]["deviceId"].as_str().unwrap();
    drop(first);

    let reopened = EndpointRegistration::open(home.path()).unwrap();
    let replay = reopened.exchange("Kitchen", SIGN_IN).await.unwrap().unwrap();
    assert_eq!(replay.key(), key);
    assert_eq!(serde_json::to_value(replay.request(PLUGIN, MODEL)).unwrap(), body);
    reopened
        .complete_exchange(replay, "synthetic-link".into())
        .await
        .unwrap();
    assert_eq!(reopened.device_id().await, device);
    assert_eq!(
        reopened.remember_endpoint("synthetic-link", " ".into()).await,
        Err(portos_auth::AuthError::Protocol)
    );
    assert_eq!(
        reopened
            .remember_endpoint("another-link", "synthetic-endpoint".into())
            .await,
        Err(portos_auth::AuthError::Protocol)
    );
    reopened
        .remember_endpoint("synthetic-link", "synthetic-endpoint".into())
        .await
        .unwrap();
    let install = reopened.installation().await.unwrap();
    assert_eq!(install.endpoint_id.as_deref(), Some("synthetic-endpoint"));
    let rename = reopened.exchange("Kitchen", SIGN_IN).await.unwrap().unwrap();
    let body = serde_json::to_value(rename.request(PLUGIN, MODEL)).unwrap();
    assert_eq!(body["authLinkId"], "synthetic-link");
    assert_eq!(body["pluginAuthenticationData"]["deviceId"], device);
    assert_eq!(body["pluginAuthenticationData"]["deviceName"], "Kitchen");
    assert_ne!(rename.key(), key);

    reopened.unlink().await.unwrap();
    assert!(reopened.installation().await.is_none());
    assert_eq!(
        reopened.complete_exchange(rename, "synthetic-link".into()).await,
        Err(portos_auth::AuthError::Protocol)
    );
}
/// Port OS records the link on the device authorization of the sign-in that
/// exchanged: a new sign-in exchanges once more, renewing the installed link,
/// and an older pending request is never replayed under it.
#[tokio::test]
async fn endpoint_install_is_bound_to_the_sign_in_that_exchanged() {
    let home = tempfile::tempdir().unwrap();
    let store = EndpointRegistration::open(home.path()).unwrap();
    assert_eq!(
        store.exchange("Hall Echo", " ").await.err(),
        Some(portos_auth::AuthError::Protocol)
    );
    let first = store.exchange("Hall Echo", SIGN_IN).await.unwrap().unwrap();
    store.complete_exchange(first, "synthetic-link".into()).await.unwrap();
    store
        .remember_endpoint("synthetic-link", "synthetic-endpoint".into())
        .await
        .unwrap();
    assert!(store.exchange("Hall Echo", SIGN_IN).await.unwrap().is_none());

    let stale = store.exchange("Hall Echo", NEXT_SIGN_IN).await.unwrap().unwrap();
    let body = serde_json::to_value(stale.request(PLUGIN, MODEL)).unwrap();
    assert_eq!(body["authLinkId"], "synthetic-link");
    assert_eq!(body["pluginAuthenticationData"]["deviceName"], "Hall Echo");
    let renewal = store
        .exchange("Hall Echo", "synthetic-sign-in-c")
        .await
        .unwrap()
        .unwrap();
    assert_ne!(renewal.key(), stale.key());
    assert_eq!(serde_json::to_value(renewal.request(PLUGIN, MODEL)).unwrap(), body);
    assert_eq!(
        store.complete_exchange(stale, "synthetic-link".into()).await,
        Err(portos_auth::AuthError::Protocol)
    );
    store.complete_exchange(renewal, "synthetic-link".into()).await.unwrap();
    let install = store.installation().await.unwrap();
    assert_eq!(install.pairing.as_deref(), Some("synthetic-sign-in-c"));
    assert_eq!(install.endpoint_id.as_deref(), Some("synthetic-endpoint"));
    assert!(
        store
            .exchange("Hall Echo", "synthetic-sign-in-c")
            .await
            .unwrap()
            .is_none()
    );
}

/// An installation saved before the binding names no sign-in: it renews its link once.
#[tokio::test]
async fn endpoint_install_without_a_sign_in_renews_once() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(home.path().join("portos-endpoint")).unwrap();
    std::fs::write(
        home.path().join("portos-endpoint/registration.json"),
        serde_json::json!({"version":1,"deviceId":"5e1ec7ed-0000-4000-8000-00000000ec40",
            "installation":{"authLinkId":"synthetic-link","deviceName":"Hall Echo"}})
        .to_string(),
    )
    .unwrap();
    let store = EndpointRegistration::open(home.path()).unwrap();
    let renewal = store.exchange("Hall Echo", SIGN_IN).await.unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(renewal.request(PLUGIN, MODEL)).unwrap()["authLinkId"],
        "synthetic-link"
    );
    store.complete_exchange(renewal, "synthetic-link".into()).await.unwrap();
    assert!(store.exchange("Hall Echo", SIGN_IN).await.unwrap().is_none());
    drop(store);
    let reopened = EndpointRegistration::open(home.path()).unwrap();
    assert_eq!(reopened.installation().await.unwrap().pairing.as_deref(), Some(SIGN_IN));
}

use portos_auth::{TokenFuture, mock::Mock};
use portos_types::{Secret, endpoint::DeviceIdentity};
use serde_json::json;

struct EndpointToken;

impl EndpointTokenSource for EndpointToken {
    fn access_token(&self) -> TokenFuture<'_> {
        Box::pin(async { Ok(Secret::new("synthetic-endpoint-access".into())) })
    }
}

#[test]
fn endpoint_exchange_requires_a_secure_base() {
    let timeout = Duration::from_secs(2);
    for value in [
        "http://127.0.0.1",
        "https://@127.0.0.1", // lint-rules: allow-literal offline credentials rejection fixture
        "https://127.0.0.1/?query",
        "https://127.0.0.1/#fragment",
        "https://127.0.0.1/{substitution}",
    ] {
        assert_eq!(
            EndpointExchange::open(value, timeout, None).err(),
            Some(ExchangeError::Unavailable)
        );
    }
    assert!(EndpointExchange::open("https://127.0.0.1", timeout, None).is_ok());
}

#[tokio::test]
async fn t3_endpoint_exchange_uses_one_path_and_endpoint_bearer() {
    let mock = Mock::bind().await.unwrap();
    let exchange = EndpointExchange::new(Url::parse(&mock.base).unwrap(), Duration::from_secs(2), None).unwrap();
    let device_id = "00000000-0000-4000-8000-000000000001";
    let key = "00000000-0000-4000-8000-000000000002";
    let auth_link = "synthetic/link %";
    let result = json!({"authLinkId": auth_link, "id": "exchange-1", "etag": "v1", "status": "SUCCEEDED"});
    mock.fault(EXCHANGE_PATH, 200, result.clone());
    let identity = |name| DeviceIdentity {
        device_id,
        device_name: name,
        model: MODEL,
    };
    let install = InstallRequest::new(PLUGIN, identity("Hall Echo"), None);
    let installed = exchange.submit(&EndpointToken, key, &install).await.unwrap();
    assert_eq!(installed.auth_link_id, auth_link);
    assert_eq!(installed.id, "exchange-1");
    assert_eq!(installed.etag, "v1");

    let rename_key = "00000000-0000-4000-8000-000000000003";
    let rename = InstallRequest::new(PLUGIN, identity("Kitchen Echo"), Some(auth_link));
    mock.fault(EXCHANGE_PATH, 200, result);
    assert_eq!(
        exchange
            .submit(&EndpointToken, rename_key, &rename)
            .await
            .unwrap()
            .auth_link_id,
        auth_link
    );
    let duplicate_key = "00000000-0000-4000-8000-000000000004";
    mock.fault(EXCHANGE_PATH, 409, json!({"error": "conflict"}));
    assert_eq!(
        exchange.submit(&EndpointToken, duplicate_key, &install).await.err(),
        Some(ExchangeError::Conflict)
    );

    let state = mock.state.lock().unwrap();
    let expected = |name: &str| {
        json!({
            "principalId": "~self",
            "pluginId": PLUGIN,
            "pluginAuthenticationData": {"deviceId": device_id, "deviceName": name, "model": MODEL}
        })
    };
    let mut renamed = expected("Kitchen Echo");
    renamed["authLinkId"] = json!(auth_link);
    assert_eq!(state.requests.len(), 3);
    for (request, (key, body)) in state.requests.iter().zip([
        (key, expected("Hall Echo")),
        (rename_key, renamed),
        (duplicate_key, expected("Hall Echo")),
    ]) {
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, EXCHANGE_PATH);
        assert_eq!(request.headers["authorization"], "Bearer synthetic-endpoint-access");
        assert_eq!(request.headers["idempotency-key"], key);
        assert!(!request.headers.contains_key("dpop"));
        assert_eq!(request.json.as_ref(), Some(&body));
    }
}

#[test]
fn endpoint_exchange_refuses_unusable_configured_roots() {
    let timeout = Duration::from_secs(2);
    for pem in [
        b"".as_slice(),
        b"not PEM",
        b"-----BEGIN CERTIFICATE-----\nbad\n-----END CERTIFICATE-----",
    ] {
        assert_eq!(
            EndpointExchange::open("https://127.0.0.1", timeout, Some(pem)).err(),
            Some(ExchangeError::Unavailable)
        );
    }
}

/// Each failure keeps its HTTP status and a fixed reason; only an unanswered
/// request and a server error are sent again.
#[tokio::test]
async fn t3_endpoint_exchange_failures_keep_status_and_reason() {
    let mock = Mock::bind().await.unwrap();
    let exchange = EndpointExchange::new(Url::parse(&mock.base).unwrap(), Duration::from_secs(2), None).unwrap();
    let identity = DeviceIdentity {
        device_id: "00000000-0000-4000-8000-000000000001",
        device_name: "Hall Echo",
        model: MODEL,
    };
    let install = InstallRequest::new(PLUGIN, identity, None);
    let key = "00000000-0000-4000-8000-000000000002";
    for (status, expected, reason, retryable) in [
        (503, ExchangeError::Server(503), "server_error", true),
        (401, ExchangeError::Rejected(401), "rejected", false),
        (409, ExchangeError::Conflict, "conflict", false),
    ] {
        mock.fault(EXCHANGE_PATH, status, json!({"error": "synthetic"}));
        let error = exchange.submit(&EndpointToken, key, &install).await.err().unwrap();
        assert_eq!(error, expected);
        assert_eq!(
            (error.reason(), error.http_status(), error.retryable()),
            (reason, Some(status), retryable)
        );
    }
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", closed.local_addr().unwrap()); // lint-rules: allow-literal loopback listener address
    drop(closed);
    let refused = EndpointExchange::new(Url::parse(&base).unwrap(), Duration::from_secs(2), None).unwrap();
    let error = refused.submit(&EndpointToken, key, &install).await.err().unwrap();
    // Linux refuses a closed loopback port at once; Windows retries the SYN
    // until the request timeout. Either way nothing answered, and it retries.
    let cause = if cfg!(windows) && error == ExchangeError::Transport(Unanswered::Timeout) {
        Unanswered::Timeout
    } else {
        Unanswered::Connect
    };
    assert_eq!(error, ExchangeError::Transport(cause));
    assert_eq!(
        (error.reason(), error.http_status(), error.retryable()),
        (cause.reason(), None, true)
    );
}
