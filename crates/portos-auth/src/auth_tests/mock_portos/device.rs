//! The generic Port OS Device messages as the loopback fake admits them, after
//! the live plugin's `POST /messages` decoder (2026-12-04). Every body is
//! `{header: {namespace, name, version, id?}, target: {type: ROUTE, value},
//! context?: {correlationToken}, payload}`, unknown fields refused.
//!
//! A message with `context.correlationToken` is a reply: it must answer an
//! open command (the command's `header.id`), once. Without one it is a
//! `route-discovery-report`, a `control-routes-provider/attribute-report` or an
//! `assistant-session/session-ended` event. A declared route names a profile
//! (the generic `device`, or any other non-empty id), at least one type, and
//! its interfaces by canonical id at version 1.0, at least one, each once; the
//! route then answers exactly those interfaces. Reports must name the paired
//! deviceId or a declared route, and every report item a declared route; only
//! a correlated report may list `unavailableAttributes` (403 otherwise). An
//! event, like a command ([`EndpointState::open_command`]), needs a declared route that lists
//! its interface (422 otherwise). An `error-dispatch` reply is exactly
//! `{error: {type, family, code, message, details?}}` with a non-empty code and
//! message and a consistent type/family pair, as the host decodes it (400 otherwise).
use super::EndpointState;
use base64::{Engine, engine::general_purpose::STANDARD};
use portos_types::endpoint::{CAPABILITY_PREFIX, MAX_SNAPSHOT_BYTES, VERSION};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const ROUTE_DISCOVERY: &str = "route-discovery";
pub const ROUTE_DISCOVERY_REPORT: &str = "route-discovery-report";
pub const CONTROL_ROUTES_PROVIDER: &str = "control-routes-provider";
pub const ATTRIBUTE_REPORT: &str = "attribute-report";
pub const ERROR_DISPATCH: &str = "error-dispatch";
pub const ASSISTANT_SESSION: &str = "assistant-session";
pub const SESSION_ENDED: &str = "session-ended";
const SNAPSHOT: &str = "snapshot";
const SKEW_MS: i64 = 300_000;
const MAX_SESSION_ID: usize = 128;
const MAX_ROUTES: usize = 32;
const MAX_DECLARATION: usize = 65_536;

/// One message Port OS accepted on `POST /messages`, as the device posted it.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceMessage {
    pub namespace: String,
    pub name: String,
    pub version: String,
    /// The sender's `header.id`, for logs.
    pub id: Option<String>,
    /// `target.value`: the route the message is about.
    pub route: String,
    /// `context.correlationToken`: the `header.id` of the command a reply answers.
    pub correlation_token: Option<String>,
    pub payload: Value,
}

impl DeviceMessage {
    /// The capability interface, such as `snapshot`, of a canonical namespace.
    #[must_use]
    pub fn interface(&self) -> Option<&str> {
        self.namespace.strip_prefix(CAPABILITY_PREFIX)
    }

    /// Whether this is message `name` of capability `interface`.
    #[must_use]
    pub fn is(&self, interface: &str, name: &str) -> bool {
        self.interface() == Some(interface) && self.name == name
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    header: Header,
    target: Target,
    context: Option<Context>,
    payload: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    namespace: String,
    name: String,
    version: String,
    id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    #[serde(rename = "type")]
    kind: String,
    value: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Context {
    correlation_token: Option<String>,
}

fn bounded(text: &str, max: usize) -> bool {
    (1..=max).contains(&text.chars().count())
}

/// `^[A-Za-z0-9._~-]{1,128}$`, the token the gateway issues.
fn token(text: &str) -> bool {
    bounded(text, 128)
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '~' | '-'))
}

/// `^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$`, the shape of every declared route id.
fn route_id(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(|first| first.is_ascii_alphanumeric())
        && text.len() <= 128
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'))
}

/// The envelope of one `POST /messages` body.
pub(super) fn decode(body: &Value) -> Result<DeviceMessage, &'static str> {
    let message = Envelope::deserialize(body).map_err(|_| "envelope fields")?;
    let Envelope {
        header,
        target,
        context,
        payload,
    } = message;
    if !bounded(&header.namespace, 2048) || !bounded(&header.name, 128) || header.version != VERSION {
        return Err("header");
    }
    if header.id.as_deref().is_some_and(|id| !bounded(id, 128)) {
        return Err("header id");
    }
    if target.kind != "ROUTE" || !bounded(&target.value, 2048) {
        return Err("target");
    }
    let correlation_token = context.and_then(|context| context.correlation_token);
    if correlation_token.as_deref().is_some_and(|value| !token(value)) {
        return Err("correlationToken");
    }
    Ok(DeviceMessage {
        namespace: header.namespace,
        name: header.name,
        version: header.version,
        id: header.id,
        route: target.value,
        correlation_token,
        payload: Value::Object(payload),
    })
}

/// Why Port OS refuses a decoded message: 404 for an unknown command or route,
/// 403 for an attribute policy refusal, 422 for an interface the route does
/// not declare, 400 otherwise.
pub type Refusal = (u16, &'static str);

/// Each declared route id and the interface namespaces it lists.
pub type DeclaredRoutes = BTreeMap<String, BTreeSet<String>>;

/// Whether `route` declared the interface `namespace`: Port OS sends a command
/// and admits an event only then.
fn declares(endpoint: &EndpointState, route: &str, namespace: &str) -> Result<(), Refusal> {
    match endpoint.declared_routes.get(route) {
        None => Err((404, "the message targets an undeclared route")),
        Some(interfaces) if !interfaces.contains(namespace) => {
            Err((422, "the route does not declare the message's interface"))
        }
        Some(_) => Ok(()),
    }
}

impl EndpointState {
    /// Open one gateway command frame (`{header: {namespace, name, version,
    /// id}, body, context: {deviceId}}`) for its reply, as the host does before
    /// it sends the frame: `context.deviceId` must be a declared route that
    /// lists the command's interface. An unawaited command is checked but
    /// opens nothing.
    /// # Errors
    /// The refusal Port OS answers the caller with; no frame is sent.
    pub fn open_command(&mut self, command: &Value, awaited: bool) -> Result<(), Refusal> {
        let (Some(namespace), Some(route)) = (
            command["header"]["namespace"].as_str(),
            command["context"]["deviceId"].as_str(),
        ) else {
            return Err((400, "a command names its namespace and target route"));
        };
        declares(self, route, namespace)?;
        if let Some(id) = command["header"]["id"].as_str().filter(|_| awaited) {
            self.open_requests.insert(id.into());
        }
        Ok(())
    }
}

/// Admit one decoded message; a declaration returns the routes it declares.
pub(super) fn admit(
    message: &DeviceMessage,
    endpoint: &EndpointState,
    now_ms: i64,
) -> Result<Option<DeclaredRoutes>, Refusal> {
    let device = endpoint.device_id.as_deref().filter(|device| !device.is_empty());
    let known = |route: &str| device == Some(route) || endpoint.declared_routes.contains_key(route);
    if let Some(token) = &message.correlation_token {
        if !endpoint.open_requests.contains(token) {
            return Err((404, "correlationToken answers no open command"));
        }
        if !known(&message.route) {
            return Err((404, "the reply comes from an unknown route"));
        }
        reply(message, now_ms).map_err(|reason| (400, reason))?;
        return Ok(None);
    }
    match (message.interface(), message.name.as_str()) {
        (Some(ROUTE_DISCOVERY), ROUTE_DISCOVERY_REPORT) => {
            if device != Some(message.route.as_str()) {
                return Err((404, "a route declaration targets the paired deviceId"));
            }
            declaration(&message.payload).map(Some).map_err(|reason| (400, reason))
        }
        (Some(CONTROL_ROUTES_PROVIDER), ATTRIBUTE_REPORT) | (Some(ASSISTANT_SESSION), SESSION_ENDED) => {
            // Port OS has no route for the device until discovery lists it.
            if endpoint.route_delay > 0 {
                return Err((404, "no route for the device yet"));
            }
            if message.name == SESSION_ENDED {
                declares(endpoint, &message.route, &message.namespace)?;
                return session_ended(&message.payload, now_ms)
                    .map(|()| None)
                    .map_err(|reason| (400, reason));
            }
            if !known(&message.route) {
                return Err((404, "the message targets an undeclared route"));
            }
            let routes = attribute_report(&message.payload, now_ms).map_err(|reason| (400, reason))?;
            // Port OS takes unavailable attributes only on a correlated native-group read.
            let items = message.payload["items"].as_array().into_iter().flatten();
            if items
                .into_iter()
                .any(|item| item.get("unavailableAttributes").is_some())
            {
                return Err((403, "unavailableAttributes on an uncorrelated report"));
            }
            if routes.iter().any(|route| !endpoint.declared_routes.contains_key(route)) {
                return Err((404, "a report item names an undeclared route"));
            }
            Ok(None)
        }
        _ => Err((
            400,
            "not a route declaration, attribute report, event or correlated reply",
        )),
    }
}

/// A reply: a declared response, a correlated attribute report (a command's
/// resulting state) or an `error-dispatch`.
fn reply(message: &DeviceMessage, now_ms: i64) -> Result<(), &'static str> {
    let payload = &message.payload;
    match (message.interface(), message.name.as_str()) {
        (Some(CONTROL_ROUTES_PROVIDER), ATTRIBUTE_REPORT) => attribute_report(payload, now_ms).map(drop),
        (Some(CONTROL_ROUTES_PROVIDER), ERROR_DISPATCH) => {
            strict::<ErrorDispatch>(payload, "error-dispatch")?.validate()
        }
        (Some(SNAPSHOT), "get-snapshot-response") => {
            strict::<SnapshotResponse>(payload, "get-snapshot-response")?.validate(now_ms)
        }
        (Some(ASSISTANT_SESSION), "start-session-response") => {
            let start = strict::<StartSession>(payload, "start-session-response")?;
            (session_id(&start.session_id) && matches!(start.state.as_str(), "LISTENING" | "THINKING" | "SPEAKING"))
                .then_some(())
                .ok_or("start-session-response")
        }
        (Some(ASSISTANT_SESSION), "end-session-response") => {
            let end = strict::<EndSession>(payload, "end-session-response")?;
            matches!(end.state.as_str(), "IDLE" | "MUTED")
                .then_some(())
                .ok_or("end-session-response")
        }
        (Some(_), name) if name.ends_with("-response") => Ok(()),
        _ => Err("a reply is a declared response, an attribute report or an error-dispatch"),
    }
}

fn strict<T: DeserializeOwned>(payload: &Value, reason: &'static str) -> Result<T, &'static str> {
    T::deserialize(payload).map_err(|_| reason)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Declaration {
    routes: Vec<Route>,
}

/// A discovered route as a device declares it: Port OS assigns the ids.
// Fields serde only checks: the device's unknown fields are refused.
#[allow(dead_code)]
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Route {
    associated_plugin_route_id: String,
    plugin_profile_id: String,
    interfaces: Vec<RouteInterface>,
    ontological_types: Vec<String>,
    external_id: Option<String>,
    name: Option<Value>,
    description: Option<Value>,
    manufacturer: Option<Value>,
    model: Option<Value>,
    serial_number: Option<Value>,
    plugin_custom_metadata: Option<Value>,
    mac_addresses: Option<Value>,
    id: Option<String>,
    associated_plugin_id: Option<String>,
    associated_auth_link_id: Option<String>,
    associated_endpoint_id: Option<String>,
}

/// One interface a route lists, `name` being its canonical namespace.
// Fields serde only checks: the device's unknown fields are refused.
#[allow(dead_code)]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RouteInterface {
    name: String,
    version: String,
    configuration: Option<Value>,
}

fn declaration(payload: &Value) -> Result<DeclaredRoutes, &'static str> {
    let declared = strict::<Declaration>(payload, "a route declaration is {routes: [...]}")?;
    if !(1..=MAX_ROUTES).contains(&declared.routes.len()) {
        return Err("a route declaration carries 1 to 32 routes");
    }
    if serde_json::to_vec(&payload["routes"]).map_or(usize::MAX, |bytes| bytes.len()) > MAX_DECLARATION {
        return Err("the route declaration is too large");
    }
    let mut ids = DeclaredRoutes::new();
    for route in declared.routes {
        let assigned = [
            &route.id,
            &route.associated_plugin_id,
            &route.associated_auth_link_id,
            &route.associated_endpoint_id,
        ];
        if !route_id(&route.associated_plugin_route_id) {
            return Err("route id");
        }
        if route.plugin_profile_id.is_empty() {
            return Err("an empty pluginProfileId");
        }
        if route.ontological_types.is_empty() || route.ontological_types.iter().any(String::is_empty) {
            return Err("a route names its type");
        }
        if route.interfaces.is_empty() {
            return Err("a route lists its interfaces");
        }
        if route.interfaces.iter().any(|interface| {
            interface.version != VERSION
                || interface
                    .name
                    .strip_prefix(CAPABILITY_PREFIX)
                    .is_none_or(|name| name.is_empty() || name.contains('/'))
        }) {
            return Err("an interface is named by its canonical id at version 1.0");
        }
        if assigned
            .iter()
            .any(|value| value.as_deref().is_some_and(|value| !value.is_empty()))
        {
            return Err("a route sets a field Port OS assigns");
        }
        let listed = route.interfaces.len();
        let interfaces: BTreeSet<String> = route.interfaces.into_iter().map(|interface| interface.name).collect();
        if interfaces.len() != listed {
            return Err("a route lists an interface twice");
        }
        if ids.insert(route.associated_plugin_route_id, interfaces).is_some() {
            return Err("a route is declared twice");
        }
    }
    Ok(ids)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AttributeReport {
    items: Vec<Item>,
}

// Fields serde only checks: the device's unknown fields are refused.
#[allow(dead_code)]
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Item {
    associated_plugin_route_id: String,
    attributes: Vec<Attribute>,
    unavailable_attributes: Option<Vec<Selection>>,
    error: Option<Value>,
}

// Fields serde only checks: the device's unknown fields are refused.
#[allow(dead_code)]
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Attribute {
    namespace: String,
    name: String,
    version: String,
    value: Value,
    sampled_at: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    namespace: String,
    name: String,
    version: String,
}

/// An attribute report's item routes, once every attribute is well formed
/// and sampled within 300 s.
fn attribute_report(payload: &Value, now_ms: i64) -> Result<Vec<String>, &'static str> {
    let report = strict::<AttributeReport>(payload, "an attribute report is {items: [...]}")?;
    if report.items.is_empty() {
        return Err("an attribute report needs an item");
    }
    let named =
        |namespace: &str, name: &str, version: &str| !namespace.is_empty() && !name.is_empty() && !version.is_empty();
    let mut routes = Vec::new();
    for item in report.items {
        for attribute in &item.attributes {
            if !named(&attribute.namespace, &attribute.name, &attribute.version) {
                return Err("attribute identity");
            }
            if let Some(sampled) = &attribute.sampled_at {
                fresh(sampled, now_ms).ok_or("sampledAt outside 300 s")?;
            }
        }
        let unavailable = item.unavailable_attributes.iter().flatten();
        if unavailable
            .into_iter()
            .any(|selection| !named(&selection.namespace, &selection.name, &selection.version))
        {
            return Err("unavailable attribute identity");
        }
        routes.push(item.associated_plugin_route_id);
    }
    Ok(routes)
}

/// A UTC RFC 3339 time within 300 s of now.
fn fresh(text: &str, now_ms: i64) -> Option<()> {
    let at = rfc3339_ms(text)?;
    ((at - now_ms).abs() <= SKEW_MS).then_some(())
}

/// An `error-dispatch` body as Port OS's host decodes it: exactly
/// `{"error": PluginDispatchError}`, with no other key inside or beside `error`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ErrorDispatch {
    error: DispatchError,
}

/// `PluginDispatchError`: `type`, `family`, `code` and `message` required,
/// `details` the one optional key.
// `details` is only checked to be an object.
#[allow(dead_code)]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DispatchError {
    #[serde(rename = "type")]
    kind: String,
    family: String,
    code: String,
    message: String,
    details: Option<Map<String, Value>>,
}

/// The families an endpoint or request failure may name.
const ENDPOINT_FAMILIES: &[&str] = &[
    "REQUEST_INVALID",
    "ENDPOINT_NOT_FOUND",
    "ENDPOINT_STATE_CONFLICT",
    "ENDPOINT_UNAVAILABLE",
];

/// The `PluginDispatchErrorFamily` values each `PluginDispatchErrorType` pairs
/// with; an unknown type pairs with none. A provider, rate-limit or access
/// failure names its own family (the host pairs `PROVIDER_SERVICE_UNAVAILABLE`
/// with `PROVIDER_UNAVAILABLE`); an endpoint or request failure names an
/// endpoint or request family.
fn dispatch_families(kind: &str) -> &'static [&'static str] {
    match kind {
        "PROVIDER_SERVICE_UNAVAILABLE" => &["PROVIDER_UNAVAILABLE"],
        "PROVIDER_TIMEOUT" => &["PROVIDER_TIMEOUT"],
        "PROVIDER_INTERNAL_ERROR" => &["PROVIDER_BAD_RESPONSE"],
        "RATE_LIMIT_EXCEEDED" => &["RATE_LIMIT"],
        "AUTHORIZATION_CREDENTIAL_INVALID" | "AUTHORIZATION_CREDENTIAL_EXPIRED" | "AUTHORIZATION_ACCESS_REVOKED" => {
            &["AUTHENTICATION"]
        }
        "INSUFFICIENT_PERMISSIONS" => &["PERMISSION"],
        "ENDPOINT_UNREACHABLE"
        | "BRIDGE_UNREACHABLE"
        | "CLOUD_CONTROL_DISABLED"
        | "ENDPOINT_BUSY"
        | "ENDPOINT_LOW_POWER"
        | "INVALID_DIRECTIVE"
        | "INVALID_VALUE"
        | "VALUE_OUT_OF_RANGE"
        | "NOT_SUPPORTED_IN_CURRENT_MODE"
        | "MAP_NOT_ACTIVE" => ENDPOINT_FAMILIES,
        _ => &[],
    }
}

impl ErrorDispatch {
    fn validate(&self) -> Result<(), &'static str> {
        let error = &self.error;
        if error.code.is_empty() || error.message.trim().is_empty() {
            return Err("error-dispatch needs a non-empty code and message");
        }
        if !dispatch_families(&error.kind).contains(&error.family.as_str()) {
            return Err("error-dispatch type and family are not a consistent PluginDispatchError pair");
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SnapshotResponse {
    image: Image,
    time_of_sample: String,
}

// Fields serde only checks: the device's unknown fields are refused.
#[allow(dead_code)]
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Image {
    mime_type: String,
    width: Option<i64>,
    height: Option<i64>,
    data: Option<String>,
    url: Option<String>,
    byte_length: Option<i64>,
    duration_ms: Option<i64>,
    expires_at: Option<String>,
}

impl SnapshotResponse {
    /// A device always replies with an inline JPEG of at most 4 MiB.
    fn validate(&self, now_ms: i64) -> Result<(), &'static str> {
        let image = &self.image;
        if image.mime_type != "image/jpeg" || image.url.is_some() || image.byte_length.is_some_and(|length| length < 1)
        {
            return Err("snapshot must be an inline JPEG");
        }
        let data = STANDARD
            .decode(image.data.as_deref().unwrap_or_default())
            .map_err(|_| "snapshot base64")?;
        if data.is_empty() || data.len() > MAX_SNAPSHOT_BYTES || !data.starts_with(&[0xFF, 0xD8, 0xFF]) {
            return Err("snapshot must be a JPEG within 4 MiB");
        }
        let dimension = |value: Option<i64>| value.is_some_and(|value| (1..=16_384).contains(&value));
        if !dimension(image.width) || !dimension(image.height) {
            return Err("snapshot dimensions");
        }
        fresh(&self.time_of_sample, now_ms).ok_or("snapshot timeOfSample outside 300 s")
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct StartSession {
    session_id: String,
    state: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EndSession {
    state: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SessionEnded {
    session_id: String,
    origin: String,
    reason: String,
    ended_at: String,
}

fn session_id(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_SESSION_ID
}

fn session_ended(payload: &Value, now_ms: i64) -> Result<(), &'static str> {
    let ended = strict::<SessionEnded>(payload, "session-ended fields")?;
    let reasons = ["USER", "TIMEOUT", "MUTED", "COMPLETED", "REMOTE", "ERROR"];
    if !reasons.contains(&ended.reason.as_str())
        || !session_id(&ended.session_id)
        || !matches!(ended.origin.as_str(), "WAKE" | "REMOTE")
    {
        return Err("session-ended");
    }
    fresh(&ended.ended_at, now_ms).ok_or("session-ended endedAt outside 300 s")
}

/// `YYYY-MM-DDTHH:MM:SS[.frac]Z` to epoch milliseconds (UTC only).
fn rfc3339_ms(text: &str) -> Option<i64> {
    let text = text.strip_suffix('Z')?;
    let (date, time) = text.split_once('T')?;
    let mut date = date.split('-').map(str::parse::<i64>);
    let (year, month, day) = (date.next()?.ok()?, date.next()?.ok()?, date.next()?.ok()?);
    let (clock, fraction) = time.split_once('.').unwrap_or((time, "0"));
    let mut clock = clock.split(':').map(str::parse::<i64>);
    let (hour, minute, second) = (clock.next()?.ok()?, clock.next()?.ok()?, clock.next()?.ok()?);
    let mut digits = fraction.to_owned();
    while digits.len() < 3 {
        digits.push('0');
    }
    let millis = digits.get(..3)?.parse::<i64>().ok()?;
    // Days from civil, proleptic Gregorian.
    let shifted = if month <= 2 { year - 1 } else { year };
    let era = shifted.div_euclid(400);
    let year_of_era = shifted - era * 400;
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some(((days * 24 + hour) * 60 + minute) * 60_000 + second * 1000 + millis)
}

#[cfg(test)]
mod tests {
    #[test]
    fn rfc3339_reads_utc_seconds_and_fractions() {
        assert_eq!(super::rfc3339_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(super::rfc3339_ms("2027-01-15T08:00:00Z"), Some(1_800_000_000_000));
        assert_eq!(super::rfc3339_ms("2027-01-15T08:00:00.25Z"), Some(1_800_000_000_250));
        assert_eq!(super::rfc3339_ms("2027-01-15T08:00:00+01:00"), None); // lint-rules: allow-literal UTC offset fixture, not a host
    }

    #[test]
    fn route_ids_and_tokens_keep_their_shapes() {
        assert!(super::route_id("5e1ec7ed-0000-4000-8000-00000000ec40"));
        assert!(!super::route_id("-leading") && !super::route_id(&"a".repeat(129)));
        assert!(super::token("cmd.1_~-") && !super::token("has space") && !super::token(""));
    }
}
