use super::*;
use crate::{
    auth::RefreshToken,
    capabilities::{brightness, power},
    test_support::{FakeTransport, RecordingSleeper, client, json},
    transport::HttpResponse,
};
use portos_types::PausedClock;
use serde_json::json as j;
use std::{sync::Arc, time::Duration, time::UNIX_EPOCH};

fn body(request: &crate::transport::HttpRequest) -> serde_json::Value {
    serde_json::from_slice(request.body.as_deref().unwrap()).unwrap()
}

fn endpoint(id: &str) -> serde_json::Value {
    j!({"id": id, "name": {"type": "PLAIN", "value": id}, "interfaces": []})
}

#[tokio::test]
async fn list_endpoints_follows_pages_and_honours_retry_after() {
    let mut busy = json(503, &j!({"code": "SERVICE_UNAVAILABLE"}));
    busy.headers.push(("Retry-After".to_owned(), "2".to_owned()));
    let transport = FakeTransport::new([
        Ok(busy),
        Ok(json(
            200,
            &j!({"results": [endpoint("a")], "paginationContext": {"nextToken": "t2"}}),
        )),
        Ok(json(200, &j!({"results": [endpoint("b")], "paginationContext": {}}))),
    ]);
    let sleeper = RecordingSleeper::default();
    let endpoints = client(&transport, &sleeper).list_endpoints().await.unwrap();

    let ids: Vec<_> = endpoints.iter().map(|endpoint| endpoint.id.as_str()).collect();
    assert_eq!(ids, ["a", "b"]);
    assert_eq!(*sleeper.0.lock().unwrap(), [Duration::from_secs(2)]);
    let sent = transport.sent();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[0].url, "https://api.test/v1/endpoints");
    assert_eq!(sent[2].url, "https://api.test/v1/endpoints?nextToken=t2");
    assert_eq!(sent[0].header("Authorization"), Some("Bearer test-token"));
    assert!(sent[0].header("User-Agent").unwrap().starts_with("portos-rust/"));
    assert!(!format!("{:?}", sent[0]).contains("test-token"));
}

#[tokio::test]
async fn control_posts_a_message_request_with_one_idempotency_key_across_retries() {
    let transport = FakeTransport::new([
        Ok(json(502, &j!({}))),
        Ok(json(
            200,
            &j!({"id": "mr1", "status": "QUEUED", "results": [], "errors": []}),
        )),
    ]);
    let sleeper = RecordingSleeper::default();
    let request = client(&transport, &sleeper)
        .control(Target::endpoint("me/ep/lamp"), &brightness::set_brightness(40))
        .await
        .unwrap();

    assert_eq!(request.id, "mr1");
    let sent = transport.sent();
    assert_eq!(sent[0].url, "https://api.test/v1/message-requests");
    let key = sent[0].header("Idempotency-Key").unwrap();
    assert_eq!(sent[1].header("Idempotency-Key"), Some(key));
    assert_eq!(
        body(&sent[0]),
        j!({
            "target": {"id": "me/ep/lamp", "type": "ENDPOINT"},
            "message": {
                "header": {"namespace": brightness::NAMESPACE, "name": "set-brightness", "version": "1.0"},
                "body": {"brightness": 40}
            }
        })
    );
}

#[tokio::test]
async fn api_errors_decode_and_non_retryable_writes_are_sent_once() {
    let transport = FakeTransport::new([Ok(json(
        403,
        &j!({"code": "FORBIDDEN", "family": "AUTHORIZATION", "message": "no"}),
    ))]);
    let sleeper = RecordingSleeper::default();
    let error = client(&transport, &sleeper)
        .control(Target::endpoint("me/ep/x"), &power::turn_off())
        .await
        .unwrap_err();
    let api = error.api().unwrap();
    assert_eq!(
        (api.status, api.code.as_str(), api.family.as_str()),
        (403, "FORBIDDEN", "AUTHORIZATION")
    );
    assert!(api.is(crate::errors::codes::FORBIDDEN));
    assert_eq!(transport.sent().len(), 1);
}

#[tokio::test]
async fn wait_for_result_long_polls_with_the_etag_until_final() {
    let mut first = json(
        200,
        &j!({"id": "mr1", "status": "IN_PROGRESS", "results": [], "errors": []}),
    );
    first.headers.push(("ETag".to_owned(), "\"v1\"".to_owned()));
    let not_modified = HttpResponse {
        status: 304,
        ..HttpResponse::default()
    };
    let transport = FakeTransport::new([
        Ok(first),
        Ok(not_modified),
        Ok(json(
            200,
            &j!({"id": "mr1", "status": "SUCCEEDED", "results": [], "errors": []}),
        )),
    ]);
    let sleeper = RecordingSleeper::default();
    let queued: m::MessageRequest =
        serde_json::from_value(j!({"id": "mr1", "status": "QUEUED", "results": [], "errors": []})).unwrap();
    let done = client(&transport, &sleeper).wait_for_result(&queued).await.unwrap();

    assert_eq!(done.status, m::MessageRequestStatus::Succeeded);
    let sent = transport.sent();
    assert_eq!(sent[0].header("If-None-Match"), None);
    assert_eq!(sent[1].header("If-None-Match"), Some("\"v1\""));
    assert_eq!(sent[1].header("Prefer"), Some("wait=30"));
    assert!(sleeper.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_refused_token_is_refreshed_once_and_the_rotation_kept() {
    let transport = FakeTransport::new([
        Ok(json(
            200,
            &j!({"access_token": "a1", "expires_in": 3600, "refresh_token": "r2"}),
        )),
        Ok(json(401, &j!({"code": "UNAUTHENTICATED"}))),
        Ok(json(200, &j!({"access_token": "a2", "expires_in": 3600}))),
        Ok(json(200, &j!({"results": [], "paginationContext": {}}))),
    ]);
    let source = Arc::new(RefreshToken::with_clock(
        "https://auth.test/token",
        "client",
        "r1",
        Arc::new(PausedClock::new(UNIX_EPOCH + Duration::from_secs(1_000_000))),
    ));
    let client = Client::builder()
        .base_url("https://api.test")
        .token_source(source.clone())
        .transport(transport.clone())
        .sleeper(RecordingSleeper::default())
        .build()
        .unwrap();
    client.list_endpoints().await.unwrap();

    let sent = transport.sent();
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[1].header("Authorization"), Some("Bearer a1"));
    assert_eq!(sent[3].header("Authorization"), Some("Bearer a2"));
    let refresh = String::from_utf8(sent[2].body.clone().unwrap()).unwrap();
    assert!(refresh.contains("refresh_token=r2"));
    assert_eq!(source.current_refresh_token().await.expose(), "r2");
}

#[tokio::test]
async fn read_attribute_finds_and_decodes_an_endpoint_attribute() {
    let mut lamp = endpoint("me/ep/lamp");
    lamp["attributes"] = j!([{"namespace": power::NAMESPACE, "name": "power", "value": {"value": "ON"}}]);
    let transport = FakeTransport::new([Ok(json(200, &j!({"results": [lamp]})))]);
    let value = client(&transport, &RecordingSleeper::default())
        .read_attribute("me/ep/lamp", power::attributes::POWER)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(value.value, m::PowerPowerAttributeValue::On);
    assert_eq!(
        transport.sent()[0].url,
        "https://api.test/v1/endpoints?id=me%2Fep%2Flamp&expand=interfaces.attributes"
    );
}

#[tokio::test]
async fn delete_subscription_reads_the_etag_for_if_match() {
    let transport = FakeTransport::new([Ok(json(200, &j!({"id": "s1", "etag": "e7"}))), Ok(json(204, &j!(null)))]);
    client(&transport, &RecordingSleeper::default())
        .delete_subscription("port1/principals/p1/subscriptions/s1")
        .await
        .unwrap();
    let sent = transport.sent();
    assert_eq!(sent[1].method, "DELETE");
    assert_eq!(sent[1].url, "https://api.test/v1/port1/principals/p1/subscriptions/s1");
    assert_eq!(sent[1].header("If-Match"), Some("\"e7\""));
    assert!(sent[1].header("Idempotency-Key").is_some());
    assert!(matches!(
        client(&transport, &RecordingSleeper::default())
            .delete_subscription("bad")
            .await,
        Err(Error::Config(_))
    ));
}

#[test]
fn raw_message_unions_build_from_capability_messages() {
    let value = serde_json::to_value(power::turn_on()).unwrap();
    assert_eq!(value["header"]["name"], "turn-on");
    let message = m::CapabilityRequestMessage(value);
    assert_eq!(message.0["body"], j!({}));
    assert_eq!(quoted("\"x\""), "\"x\"");
}
