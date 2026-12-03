use serde::{Deserialize, Serialize};

/// One `POST /plugin-auth-code-exchanges` body: install, or rename (renew) the
/// supplied installation. The plugin and the identity it authenticates with
/// come from the caller.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallRequest<'a, D> {
    principal_id: &'static str,
    plugin_id: &'a str,
    plugin_authentication_data: D,
    #[serde(skip_serializing_if = "Option::is_none")]
    auth_link_id: Option<&'a str>,
}

impl<'a, D: Serialize> InstallRequest<'a, D> {
    /// An install for the caller (`~self`) of `plugin_id`, renewing
    /// `auth_link_id` when one is supplied.
    #[must_use]
    pub fn new(plugin_id: &'a str, plugin_authentication_data: D, auth_link_id: Option<&'a str>) -> Self {
        Self {
            principal_id: "~self",
            plugin_id,
            plugin_authentication_data,
            auth_link_id,
        }
    }
}

impl<D> InstallRequest<'_, D> {
    #[must_use]
    pub fn plugin_id(&self) -> &str {
        self.plugin_id
    }

    #[must_use]
    pub fn auth_link_id(&self) -> Option<&str> {
        self.auth_link_id
    }

    #[must_use]
    pub fn plugin_authentication_data(&self) -> &D {
        &self.plugin_authentication_data
    }
}

/// The common `pluginAuthenticationData` of a device plugin: the device's
/// stable `deviceId` (its plugin route id), its display name and its model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceIdentity<'a> {
    pub device_id: &'a str,
    pub device_name: &'a str,
    pub model: &'a str,
}

/// Unknown response fields are ignored: Port OS may add to its replies.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallResult {
    pub auth_link_id: String,
    pub id: String,
    pub etag: String,
    #[serde(rename = "status")]
    _status: InstallStatus,
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum InstallStatus {
    Succeeded,
}
