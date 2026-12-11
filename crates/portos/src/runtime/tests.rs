use super::*;
use crate::models as m;
use serde_json::json;

#[test]
fn path_segments_and_parameters_encode_like_the_wire_expects() {
    assert_eq!(path_segment("me/ep/a b"), "me%2Fep%2Fa%20b");
    let mut request = Request::new("GET", "/x");
    request.query("ids", &vec!["a", "b"]);
    request.query_joined("expand", &vec!["x", "y"]);
    request.query("missing", &None::<String>);
    request.query("max", &Some(5));
    request.header("If-Match", &"\"e1\"");
    assert_eq!(
        request.query,
        [("ids", "a"), ("ids", "b"), ("expand", "x,y"), ("max", "5")].map(|(k, v)| (k.to_owned(), v.to_owned()))
    );
    assert_eq!(request.headers, vec![("If-Match".to_owned(), "\"e1\"".to_owned())]);
    request
        .form(&json!({"grant_type": "refresh_token", "scope": ["a", "b"]}))
        .unwrap();
    let (kind, body) = request.body.unwrap();
    assert_eq!(kind, "application/x-www-form-urlencoded");
    assert_eq!(
        String::from_utf8(body).unwrap(),
        "grant_type=refresh_token&scope=a&scope=b"
    );
}

#[test]
fn an_idempotency_key_is_a_v4_uuid_or_the_callers_own() {
    let mut request = Request::new("POST", "/x");
    request.idempotency_key(None).unwrap();
    let key = request.idempotency_key.clone().unwrap();
    assert_eq!(key.len(), 36);
    assert_eq!(&key[14..15], "4");
    assert!(request.idempotent);
    request.idempotency_key(Some("mine")).unwrap();
    assert_eq!(request.idempotency_key.as_deref(), Some("mine"));
}

#[test]
fn open_enums_keep_unknown_values() {
    let known: m::MessageRequestStatus = serde_json::from_value(json!("SUCCEEDED")).unwrap();
    assert_eq!(known, m::MessageRequestStatus::Succeeded);
    let unknown: m::MessageRequestStatus = serde_json::from_value(json!("ARCHIVED")).unwrap();
    assert_eq!(unknown, m::MessageRequestStatus::Unknown("ARCHIVED".to_owned()));
    assert_eq!(serde_json::to_value(&unknown).unwrap(), json!("ARCHIVED"));
}

#[test]
fn objects_decode_leniently_and_nullable_fields_keep_null() {
    let value = json!({"id": "s1", "etag": "\"e\"", "expiresAt": null, "future": 1});
    let subscription: m::Subscription = serde_json::from_value(value).unwrap();
    assert_eq!(subscription.expires_at, Some(None));
    let out = serde_json::to_value(&subscription).unwrap();
    assert_eq!(out["expiresAt"], serde_json::Value::Null);
    assert!(out.get("future").is_none());
    let absent: m::Subscription = serde_json::from_value(json!({"id": "s2"})).unwrap();
    assert_eq!(absent.expires_at, None);
    assert!(serde_json::to_value(&absent).unwrap().get("expiresAt").is_none());
}

#[test]
fn discriminated_unions_pick_by_tag_and_keep_unknown_variants() {
    let known = m::Secret::from_value(json!({"type": "PERSONAL_ACCESS_TOKEN", "id": "s"}));
    assert!(matches!(known, m::Secret::PersonalAccessTokenSecret(_)));
    let raw = json!({"type": "QUANTUM_KEY", "id": "q"});
    let unknown = m::Secret::from_value(raw.clone());
    assert_eq!(unknown, m::Secret::Unknown(raw.clone()));
    assert_eq!(serde_json::to_value(&unknown).unwrap(), raw);
}

#[test]
fn union_fits_checks_required_keys_and_constants() {
    let value = json!({"header": {"name": "turn-off", "namespace": "ns"}, "body": {}});
    assert!(union::fits(
        &value,
        &["header", "body"],
        &[(&["header", "name"], "turn-off")]
    ));
    assert!(!union::fits(
        &value,
        &["header", "body"],
        &[(&["header", "name"], "turn-on")]
    ));
    assert!(!union::fits(&value, &["missing"], &[]));
    assert!(!union::fits(&json!([1]), &[], &[]));
}
