//! T3 against the loopback Port OS Device plugin: the pairing data it takes,
//! and the generic messages it admits on `POST /messages`.
use super::{
    endpoint::{SCOPES, linked},
    registration::EPOCH,
    *,
};
use crate::EndpointTokenSource;
use mock::{MessageFault, PORTOS_DEVICE_PLUGIN};
use serde_json::{Value, json};

const DEVICE: &str = "5e1ec7ed-0000-4000-8000-00000000ec40";
const NOW: &str = "2027-01-15T08:00:00.000Z";
const PREFIX: &str = "port1/systems/zero/capability-interfaces/";

/// A linked owner's REST bearer, carrying the auth-link claim.
async fn rest_bearer(mock: &Mock, home: &std::path::Path) -> String {
    let owner = linked(mock, home, &SCOPES).await;
    let rest = drive(owner.endpoint_grant(&mock.base).unwrap().access_token())
        .await
        .unwrap();
    mock.state
        .lock()
        .unwrap()
        .endpoint
        .claimed
        .insert(rest.expose().clone());
    rest.expose().clone()
}

async fn post(mock: &Mock, path: &str, bearer: &str, key: &str, body: &Value) -> u16 {
    let request = reqwest::Client::new()
        .post(format!("{}{path}", mock.base))
        .bearer_auth(bearer)
        .header("Idempotency-Key", key)
        .json(body)
        .send();
    drive(request).await.unwrap().status().as_u16()
}

fn message(interface: &str, name: &str, correlation: Option<&str>, payload: &Value) -> Value {
    let mut body = json!({
        "header":{"namespace":format!("{PREFIX}{interface}"),"name":name,"version":"1.0"},
        "target":{"type":"ROUTE","value":DEVICE},
        "payload":payload,
    });
    if let Some(token) = correlation {
        body["context"] = json!({"correlationToken":token});
    }
    body
}

fn volume(level: i64) -> Value {
    let attribute = json!({"namespace":format!("{PREFIX}speaker"),"name":"volume","version":"1.0",
        "value":{"value":level},"sampledAt":NOW});
    json!({"items":[{"associatedPluginRouteId":DEVICE,"attributes":[attribute]}]})
}

#[tokio::test(start_paused = true)]
async fn t3_pairing_takes_the_port_os_device_identity_for_an_allowed_plugin() {
    let mock = Mock::start().await;
    mock.set_epoch(EPOCH);
    mock.enable_endpoint_audience().unwrap();
    let home = tempfile::tempdir().unwrap();
    let bearer = rest_bearer(&mock, home.path()).await;
    let install = |plugin: &str, identity: Value| json!({"principalId":"~self","pluginId":plugin,"pluginAuthenticationData":identity});
    let echo_show = "port1/systems/zero/plugins/15badf8f-fe9b-4bf0-be33-2d7eb287f89f";
    for (body, why) in [
        (install(echo_show, json!({"deviceId":DEVICE})), "plugin"),
        (
            install(PORTOS_DEVICE_PLUGIN, json!({"deviceId":"synthetic-device"})),
            "uuid",
        ),
        (
            install(
                PORTOS_DEVICE_PLUGIN,
                json!({"deviceId":"00000000-0000-0000-0000-000000000000"}),
            ),
            "nil",
        ),
        (
            install(PORTOS_DEVICE_PLUGIN, json!({"deviceId":DEVICE,"deviceName":""})),
            "name",
        ),
        (
            install(PORTOS_DEVICE_PLUGIN, json!({"deviceId":DEVICE,"serial":"x"})),
            "field",
        ),
    ] {
        let status = post(&mock, "/plugin-auth-code-exchanges", &bearer, "key-0", &body).await;
        assert_eq!(status, 400, "{why}");
    }
    let paired = install(PORTOS_DEVICE_PLUGIN, json!({"deviceId":DEVICE,"model":"Echo"}));
    assert_eq!(
        post(&mock, "/plugin-auth-code-exchanges", &bearer, "key-1", &paired).await,
        200
    );
    assert_eq!(mock.state.lock().unwrap().endpoint.device_id.as_deref(), Some(DEVICE));

    // A configured plugin id replaces the default; a renewal names the auth link.
    let other = "port1/systems/zero/plugins/synthetic";
    mock.state.lock().unwrap().endpoint.plugin_ids = [other.to_owned()].into();
    let mut renewal = install(other, json!({"deviceId":DEVICE,"deviceName":"Hall"}));
    renewal["authLinkId"] = json!(mock::AUTH_LINK);
    let mut refused = renewal.clone();
    refused["pluginId"] = json!(PORTOS_DEVICE_PLUGIN);
    assert_eq!(
        post(&mock, "/plugin-auth-code-exchanges", &bearer, "key-2", &refused).await,
        400
    );
    assert_eq!(
        post(&mock, "/plugin-auth-code-exchanges", &bearer, "key-3", &renewal).await,
        200
    );
}

/// A linked owner's bearer, with Port OS holding `DEVICE` as the paired deviceId.
async fn paired(mock: &Mock, home: &std::path::Path) -> String {
    mock.set_epoch(EPOCH);
    mock.enable_endpoint_audience().unwrap();
    let bearer = rest_bearer(mock, home).await;
    mock.state.lock().unwrap().endpoint.device_id = Some(DEVICE.into());
    bearer
}

fn report(level: i64, correlation: Option<&str>) -> Value {
    message(
        "control-routes-provider",
        "attribute-report",
        correlation,
        &volume(level),
    )
}

/// A report whose item lists the assistant session id as unavailable.
fn with_unavailable(mut report: Value) -> Value {
    let selection = json!({"namespace":format!("{PREFIX}assistant-session"),"name":"session-id","version":"1.0"});
    report["payload"]["items"][0]["unavailableAttributes"] = json!([selection]);
    report
}

fn failure() -> Value {
    json!({"error":{"type":"ENDPOINT_BUSY","family":"ENDPOINT_STATE_CONFLICT","code":"BUSY"}})
}

fn dispatch(correlation: Option<&str>) -> Value {
    message("control-routes-provider", "error-dispatch", correlation, &failure())
}

async fn post_all(mock: &Mock, bearer: &str, steps: &[(&str, Value, u16)]) {
    for (key, body, status) in steps {
        assert_eq!(post(mock, "/messages", bearer, key, body).await, *status, "{key}");
    }
}

#[tokio::test(start_paused = true)]
async fn t3_device_messages_report_and_raise_events_only_for_declared_routes() {
    let mock = Mock::start().await;
    let home = tempfile::tempdir().unwrap();
    let bearer = paired(&mock, home.path()).await;
    let route = json!({"associatedPluginRouteId":DEVICE,"pluginProfileId":"synthetic-profile",
        "interfaces":[],"ontologicalTypes":["CAMERA"]});
    let declaration = message(
        "route-discovery",
        "route-discovery-report",
        None,
        &json!({"routes":[route]}),
    );
    let ended = json!({"sessionId":"s-1","origin":"WAKE","reason":"USER","endedAt":NOW});
    let mut stray = report(40, None);
    stray["extra"] = json!(true);
    let unavailable = with_unavailable(report(40, None));
    let steps = [
        ("undeclared", report(40, None), 404),
        ("declare", declaration, 202),
        ("state", report(40, None), 202),
        (
            "event",
            message("assistant-session", "session-ended", None, &ended),
            202,
        ),
        ("unknown field", stray, 400),
        ("unavailable", unavailable, 403),
        ("uncorrelated error", dispatch(None), 400),
    ];
    post_all(&mock, &bearer, &steps).await;
    let accepted: Vec<_> = mock.messages().into_iter().map(|posted| posted.name).collect();
    assert_eq!(
        accepted,
        ["route-discovery-report", "attribute-report", "session-ended"]
    );
    let state = mock.state.lock().unwrap();
    assert_eq!(state.endpoint.declared_routes, [DEVICE.to_owned()].into());
    let refusals = [
        "a report item names an undeclared route",
        "envelope fields",
        "unavailableAttributes on an uncorrelated report",
        "not a route declaration, attribute report, event or correlated reply",
    ];
    assert_eq!(state.endpoint.refusals, refusals);
}

#[tokio::test(start_paused = true)]
async fn t3_device_replies_answer_each_open_command_once_by_correlation_token() {
    let mock = Mock::start().await;
    let home = tempfile::tempdir().unwrap();
    let bearer = paired(&mock, home.path()).await;
    {
        let mut state = mock.state.lock().unwrap();
        state.endpoint.open_requests.extend(["cmd-1".into(), "cmd-2".into()]);
        let faults = [MessageFault::Status(503)].into();
        state.message_faults.insert("cmd-2".into(), faults);
    }
    let steps = [
        ("reply", dispatch(Some("cmd-1")), 202),
        ("reply", dispatch(Some("cmd-1")), 202),
        ("again", dispatch(Some("cmd-1")), 404),
        ("ack", with_unavailable(report(60, Some("cmd-2"))), 503),
        ("ack", with_unavailable(report(60, Some("cmd-2"))), 202),
    ];
    post_all(&mock, &bearer, &steps).await;
    assert_eq!(mock.messages().len(), 2, "a retried key is accepted once");
    let reply = mock.reply("cmd-1").unwrap();
    assert!(reply.is("control-routes-provider", "error-dispatch"));
    assert_eq!((reply.route.as_str(), &reply.payload), (DEVICE, &failure()));
    let state = mock.state.lock().unwrap();
    assert!(state.endpoint.open_requests.is_empty());
    assert_eq!(state.endpoint.refusals, ["correlationToken answers no open command"]);
    let acks = state.requests.iter().filter(|r| r.correlation_token() == Some("cmd-2"));
    assert_eq!(acks.map(|r| r.status).collect::<Vec<_>>(), [Some(503), Some(202)]);
}
