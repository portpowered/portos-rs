use super::*;
use serde::Serialize;
use serde_json::{Value, json, to_value};

const NAMESPACE: &str = "port1/systems/zero/plugins/synthetic";

#[test]
fn frames_decode_the_gateway_envelope_and_name_the_interface() {
    let frame: Frame = serde_json::from_value(json!({
        "header":{"namespace":"port1/systems/zero/capability-interfaces/snapshot","name":"GetSnapshot",
            "version":"1.0","id":"command-1"},
        "context":{"deviceId":"synthetic-device","sentAt":"2026-11-21T12:00:00Z"}
    }))
    .unwrap();
    assert_eq!(frame.header.interface(), Some("snapshot"));
    assert_eq!(frame.header.id, "command-1");
    assert_eq!(frame.context.device_id, "synthetic-device");
    assert_eq!(frame.body, Value::Null);
    let foreign = FrameHeader {
        namespace: "synthetic/other".into(),
        name: "X".into(),
        version: VERSION.into(),
        id: "x".into(),
    };
    assert_eq!(foreign.interface(), None);
    assert!(serde_json::from_value::<Frame>(json!({"header":{}})).is_err());
}

#[test]
fn uplinks_address_the_route_in_the_callers_namespace() {
    let uplink = Uplink::report_state(NAMESPACE, "synthetic-device", json!({"sampledAtMs":1}));
    assert_eq!(uplink.payload(), &json!({"sampledAtMs":1}));
    assert_eq!(
        to_value(uplink).unwrap(),
        json!({
            "header":{"namespace":NAMESPACE,"name":"report-state","version":"1.0"},
            "target":{"type":"ROUTE","value":"synthetic-device"},
            "payload":{"sampledAtMs":1}
        })
    );
    let named = Uplink::new(NAMESPACE, "synthetic-name", "route-2", json!({}));
    assert_eq!(to_value(named).unwrap()["header"]["name"], "synthetic-name");
}

#[test]
fn install_requests_carry_the_callers_plugin_and_identity() {
    let identity = DeviceIdentity {
        device_id: "synthetic-device",
        device_name: "Desk",
        model: "Synthetic",
    };
    let install = InstallRequest::new(NAMESPACE, identity, None);
    assert_eq!((install.plugin_id(), install.auth_link_id()), (NAMESPACE, None));
    assert_eq!(install.plugin_authentication_data(), &identity);
    assert_eq!(
        to_value(install).unwrap(),
        json!({"principalId":"~self","pluginId":NAMESPACE,
            "pluginAuthenticationData":{"deviceId":"synthetic-device","deviceName":"Desk","model":"Synthetic"}})
    );
    let renewal = InstallRequest::new(NAMESPACE, json!({"custom":true}), Some("synthetic-link"));
    assert_eq!(
        to_value(renewal).unwrap(),
        json!({"principalId":"~self","pluginId":NAMESPACE,"pluginAuthenticationData":{"custom":true},
            "authLinkId":"synthetic-link"})
    );
}

#[test]
fn install_results_need_success_and_ignore_new_fields() {
    let result: InstallResult = serde_json::from_value(json!({
        "authLinkId":"link","id":"install","etag":"e1","status":"SUCCEEDED","added":true
    }))
    .unwrap();
    assert_eq!((result.auth_link_id.as_str(), result.etag.as_str()), ("link", "e1"));
    let pending = json!({"authLinkId":"link","id":"install","etag":"e1","status":"PENDING"});
    assert!(serde_json::from_value::<InstallResult>(pending).is_err());
}

#[test]
fn snapshot_format_is_optional_and_the_reply_is_inline() {
    let request: GetSnapshot = serde_json::from_value(json!({"responseFormat":"URL"})).unwrap();
    assert!(matches!(request.response_format, Some(SnapshotFormat::Url)));
    let request: GetSnapshot = serde_json::from_value(json!({})).unwrap();
    assert!(request.response_format.is_none());
    assert!(serde_json::from_value::<GetSnapshot>(json!({"responseFormat":"base64"})).is_err());
    let reply = SnapshotReply {
        width: 2,
        height: 1,
        data: "AA==".into(),
    };
    assert_eq!(to_value(reply).unwrap(), json!({"width":2,"height":1,"data":"AA=="}));
}

#[test]
fn route_pages_read_the_nested_cursor_and_match_device_and_link() {
    let page = |body: Value| serde_json::from_value::<RoutePage>(body).unwrap();
    assert_eq!(
        page(json!({"paginationContext":{"nextToken":"abc"}})).next_token(),
        Some("abc")
    );
    assert_eq!(page(json!({"nextToken":"abc"})).next_token(), None);
    assert_eq!(page(json!({"paginationContext":{"nextToken":""}})).next_token(), None);
    let route = |link: &str, endpoint: &str| {
        json!({"associatedPluginRouteId":"synthetic-device","associatedAuthLinkId":link,
            "associatedEndpointId":endpoint})
    };
    let both = page(json!({"results":[route("old", "old-endpoint"), route("new", "endpoint")]}));
    assert_eq!(both.endpoint_for("synthetic-device", "new"), Some("endpoint"));
    assert_eq!(both.endpoint_for("synthetic-other", "new"), None);
    assert_eq!(
        page(json!({"results":[route("new", " ")]})).endpoint_for("synthetic-device", "new"),
        None
    );
}

#[test]
fn endpoint_scopes_are_the_rest_scopes() {
    assert_eq!(ENDPOINT_SCOPES, ["message:send", "endpoint:write", "endpoint:read"]);
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct SyntheticConfiguration {
    max_items: u8,
}

impl InterfaceConfiguration for SyntheticConfiguration {
    fn within_bounds(&self) -> bool {
        self.max_items > 0
    }
}

#[test]
fn route_interfaces_name_the_canonical_namespace_and_omit_no_configuration() {
    for (name, expected) in [
        (SNAPSHOT, "snapshot"),
        (SPEAKER, "speaker"),
        (ASSISTANT_SESSION, "assistant-session"),
        (REMINDERS_PROVIDER, "reminders-provider"),
        (CONNECTIVITY, "connectivity"),
    ] {
        assert_eq!(name, expected);
    }
    let plain = RouteInterface::<SyntheticConfiguration>::new(SPEAKER, None);
    assert_eq!(
        to_value(&plain).unwrap(),
        json!({"name":"port1/systems/zero/capability-interfaces/speaker","version":"1.0"})
    );
    let configured = RouteInterface::new("synthetic", Some(SyntheticConfiguration { max_items: 3 }));
    assert_eq!(
        to_value(&configured).unwrap(),
        json!({"name":format!("{CAPABILITY_PREFIX}synthetic"),"version":"1.0","configuration":{"maxItems":3}})
    );
}

#[test]
fn interfaces_are_listed_once_with_each_configuration_inside_its_bounds() {
    let snapshot = RouteInterface::new(SNAPSHOT, None);
    let good = RouteInterface::new("synthetic", Some(SyntheticConfiguration { max_items: 1 }));
    let bad = RouteInterface::new("synthetic", Some(SyntheticConfiguration { max_items: 0 }));
    assert!(interfaces_within_bounds(&[snapshot.clone(), good.clone()]));
    assert!(interfaces_within_bounds::<SyntheticConfiguration>(&[]));
    assert!(
        !interfaces_within_bounds(&[snapshot.clone(), bad]),
        "a configuration out of bounds"
    );
    assert!(
        !interfaces_within_bounds(&[snapshot.clone(), good, snapshot]),
        "an interface twice"
    );
}
