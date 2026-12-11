//! Port OS endpoint install and message vocabulary (live contract 2026-11-21).
//!
//! Commands arrive from the device gateway as [`Frame`]s. Everything a device
//! says goes to `POST /messages` as an [`Uplink`] whose payload is the plugin's
//! own strict report type: Port OS refuses unknown fields with 400.
//!
//! A route declares the capability interfaces it answers as
//! [`RouteInterface`]s; [`reminders`] holds the reminders-provider messages.
//!
//! Plugin-specific values (the plugin id, the report namespace, the report
//! payload, the device identity a plugin authenticates with and each
//! interface's configuration) belong to each device and are passed in by the
//! caller.

use serde::{Deserialize, Serialize};

mod install;
mod interface;
pub mod reminders;
mod routes;
pub use install::{DeviceIdentity, InstallRequest, InstallResult};
pub use interface::{
    ASSISTANT_SESSION, CONNECTIVITY, InterfaceConfiguration, REMINDERS_PROVIDER, RouteInterface, SNAPSHOT, SPEAKER,
    interfaces_within_bounds,
};
pub use routes::{RoutePage, RouteRecord};

/// The report name every device plugin accepts.
pub const REPORT_STATE: &str = "report-state";
/// Capability interface namespaces carry this prefix in command frames.
pub const CAPABILITY_PREFIX: &str = "port1/systems/zero/capability-interfaces/";
/// The message envelope version on both directions.
pub const VERSION: &str = "1.0";
/// Snapshot replies carry at most 4 MiB of JPEG.
pub const MAX_SNAPSHOT_BYTES: usize = 4 * 1024 * 1024;
/// The REST scopes an endpoint needs: pairing, route read-back and reports.
pub const ENDPOINT_SCOPES: [&str; 3] = ["message:send", "endpoint:write", "endpoint:read"];

/// One gateway command: one WebSocket text message.
#[derive(Deserialize)]
pub struct Frame {
    pub header: FrameHeader,
    #[serde(default)]
    pub body: serde_json::Value,
    pub context: FrameContext,
}

#[derive(Deserialize)]
pub struct FrameHeader {
    pub namespace: String,
    pub name: String,
    pub version: String,
    /// The command id. Replies carry it as `context.correlationToken`.
    pub id: String,
}

impl FrameHeader {
    /// The capability interface name, such as `snapshot`, when the namespace is canonical.
    #[must_use]
    pub fn interface(&self) -> Option<&str> {
        self.namespace.strip_prefix(CAPABILITY_PREFIX)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameContext {
    /// The plugin route id the command addresses: the device's `deviceId`.
    pub device_id: String,
    #[serde(default)]
    pub sent_at: Option<String>,
}

/// One `POST /messages` body addressed to a plugin route.
#[derive(Serialize)]
pub struct Uplink<'a, T> {
    header: UplinkHeader<'a>,
    target: Target<'a>,
    payload: T,
}

#[derive(Serialize)]
struct UplinkHeader<'a> {
    namespace: &'a str,
    name: &'a str,
    version: &'static str,
}

#[derive(Serialize)]
struct Target<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    value: &'a str,
}

impl<'a, T> Uplink<'a, T> {
    /// A message named `name` in the plugin's report `namespace` for the
    /// route whose value is the device's `deviceId`.
    #[must_use]
    pub fn new(namespace: &'a str, name: &'a str, route: &'a str, payload: T) -> Self {
        Self {
            header: UplinkHeader {
                namespace,
                name,
                version: VERSION,
            },
            target: Target {
                kind: "ROUTE",
                value: route,
            },
            payload,
        }
    }

    /// A [`REPORT_STATE`] message for the paired route.
    #[must_use]
    pub fn report_state(namespace: &'a str, route: &'a str, payload: T) -> Self {
        Self::new(namespace, REPORT_STATE, route, payload)
    }

    #[must_use]
    pub fn payload(&self) -> &T {
        &self.payload
    }
}

/// The `snapshot` capability's `GetSnapshot` body.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetSnapshot {
    /// The host republishes or inlines the bytes as the caller asked; a
    /// device always replies with inline base64.
    #[serde(default)]
    pub response_format: Option<SnapshotFormat>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum SnapshotFormat {
    Url,
    Base64,
}

/// The `snapshot` reply a device reports.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SnapshotReply {
    pub width: u32,
    pub height: u32,
    /// Base64 of a JPEG of at most [`MAX_SNAPSHOT_BYTES`].
    pub data: String,
}

#[cfg(test)]
mod tests;
