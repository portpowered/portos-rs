use portos_auth::{AuthError, CredentialStore, FileStore, valid_text};
use portos_types::{
    Secret,
    endpoint::{DeviceIdentity, InstallRequest},
};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use std::path::Path;
use tokio::sync::Mutex;

/// The record name of the endpoint installation in its private directory.
const RECORD: &str = "registration.json";

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct EndpointInstall {
    pub auth_link_id: String,
    /// The endpoint id route read-back found, for display and logs only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint_id: Option<String>,
    pub device_name: String,
    /// The sign-in ([`portos_auth::AuthClient::pairing`]) whose device authorization
    /// the exchange recorded the link on. `None` in a record from before it was kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pairing: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct PendingExchange {
    idempotency_key: String,
    device_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    auth_link_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pairing: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Record {
    version: u8,
    device_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    installation: Option<EndpointInstall>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pending_exchange: Option<PendingExchange>,
}

/// The private record for the endpoint installation and its pending exchange.
pub struct EndpointRegistration {
    store: FileStore,
    pub(super) record: Mutex<Record>,
}

impl EndpointRegistration {
    /// Load or allocate a stable UUID under the device's private state home.
    ///
    /// # Errors
    /// Refuses unreadable, malformed or non-durable local state.
    pub fn open(home: &Path) -> Result<Self, AuthError> {
        let store = FileStore::open(&home.join("portos-endpoint"))?;
        let (record, fresh) = if let Some(bytes) = store.load(RECORD)? {
            (
                serde_json::from_slice::<Record>(bytes.expose()).map_err(|_| AuthError::Storage)?,
                false,
            )
        } else {
            (
                Record {
                    version: 1,
                    device_id: new_request_id()?,
                    installation: None,
                    pending_exchange: None,
                },
                true,
            )
        };
        record.validate()?;
        let registration = Self {
            store,
            record: Mutex::new(record),
        };
        if fresh {
            let guard = registration.record.try_lock().map_err(|_| AuthError::Storage)?;
            registration.save(&guard)?;
        }
        Ok(registration)
    }

    pub(super) fn save(&self, record: &Record) -> Result<(), AuthError> {
        let bytes = Secret::new(serde_json::to_vec(record).map_err(|_| AuthError::Storage)?);
        self.store.save(RECORD, bytes.expose())
    }

    /// Read the currently committed install without probing Port OS.
    pub async fn installation(&self) -> Option<EndpointInstall> {
        self.record.lock().await.installation.clone()
    }

    /// Persist the exact next exchange before sending its request. A pending
    /// exchange of the same sign-in always takes precedence over a later name
    /// change. Port OS records the link on the device authorization of the
    /// sign-in that exchanged, and a new sign-in is a new device authorization,
    /// so an installation made under another sign-in (`pairing`) exchanges
    /// again, renewing its link, even when the name is unchanged.
    ///
    /// # Errors
    /// Returns a storage error before sending anything.
    pub async fn exchange(
        &self,
        desired_name: &str,
        pairing: &str,
    ) -> Result<Option<EndpointInstallExchange>, AuthError> {
        if !valid_text(pairing) {
            return Err(AuthError::Protocol);
        }
        let mut record = self.record.lock().await;
        let pending = match &record.pending_exchange {
            Some(pending) if pending.pairing.as_deref() == Some(pairing) => pending.clone(),
            stale => {
                let current = record.installation.as_ref().is_some_and(|value| {
                    value.device_name == desired_name && value.pairing.as_deref() == Some(pairing)
                });
                if stale.is_none() && current {
                    return Ok(None);
                }
                // A pending request of another sign-in would replay under that
                // sign-in's receipt; this sign-in takes a new key.
                let pending = PendingExchange {
                    idempotency_key: new_request_id()?,
                    device_name: desired_name.into(),
                    auth_link_id: record.installation.as_ref().map(|value| value.auth_link_id.clone()),
                    pairing: Some(pairing.into()),
                };
                let previous = record.pending_exchange.replace(pending.clone());
                if let Err(error) = self.save(&record) {
                    record.pending_exchange = previous;
                    return Err(error);
                }
                pending
            }
        };
        Ok(Some(EndpointInstallExchange {
            device_id: record.device_id.clone(),
            pending,
        }))
    }

    /// The per-install UUID: the pairing `deviceId` and the report route value.
    pub async fn device_id(&self) -> String {
        self.record.lock().await.device_id.clone()
    }

    /// Commit a successful exchange before route read-back.
    ///
    /// # Errors
    /// Refuses an obsolete receipt or failed persistence.
    pub async fn complete_exchange(
        &self,
        exchange: EndpointInstallExchange,
        auth_link_id: String,
    ) -> Result<(), AuthError> {
        let mut record = self.record.lock().await;
        if !valid_text(&auth_link_id)
            || record.pending_exchange.as_ref().is_none_or(|pending| {
                pending.idempotency_key != exchange.pending.idempotency_key
                    || pending
                        .auth_link_id
                        .as_ref()
                        .is_some_and(|prior| prior != &auth_link_id)
            })
        {
            return Err(AuthError::Protocol);
        }
        let endpoint_id = record
            .installation
            .as_ref()
            .and_then(|install| install.endpoint_id.clone());
        let previous = record.installation.replace(EndpointInstall {
            auth_link_id,
            endpoint_id,
            device_name: exchange.pending.device_name.clone(),
            pairing: exchange.pending.pairing.clone(),
        });
        record.pending_exchange = None;
        if let Err(error) = self.save(&record) {
            record.installation = previous;
            record.pending_exchange = Some(exchange.pending);
            return Err(error);
        }
        Ok(())
    }

    /// Save the endpoint id that `GET /routes` returned for this installation.
    /// It is never derived and never addresses a message.
    ///
    /// # Errors
    /// Refuses a blank id, an obsolete install or failed persistence.
    pub async fn remember_endpoint(&self, auth_link_id: &str, endpoint_id: String) -> Result<(), AuthError> {
        let mut record = self.record.lock().await;
        if !valid_text(&endpoint_id) {
            return Err(AuthError::Protocol);
        }
        let mut install = record
            .installation
            .clone()
            .filter(|value| value.auth_link_id == auth_link_id)
            .ok_or(AuthError::Protocol)?;
        install.endpoint_id = Some(endpoint_id);
        let previous = record.installation.replace(install);
        if let Err(error) = self.save(&record) {
            record.installation = previous;
            return Err(error);
        }
        Ok(())
    }

    /// Remove the installation while retaining the stable UUID.
    ///
    /// # Errors
    /// Reports failed local persistence.
    pub async fn unlink(&self) -> Result<(), AuthError> {
        let mut record = self.record.lock().await;
        record.installation = None;
        record.pending_exchange = None;
        self.save(&record)
    }
}

impl Record {
    fn validate(&self) -> Result<(), AuthError> {
        if self.version != 1 || !valid_id(&self.device_id) {
            return Err(AuthError::Storage);
        }
        if let Some(install) = &self.installation
            && (!valid_text(&install.auth_link_id)
                || !valid_text(&install.device_name)
                || install.endpoint_id.as_ref().is_some_and(|id| !valid_text(id))
                || install.pairing.as_ref().is_some_and(|id| !valid_text(id)))
        {
            return Err(AuthError::Storage);
        }
        if let Some(pending) = &self.pending_exchange
            && (!valid_id(&pending.idempotency_key)
                || !valid_text(&pending.device_name)
                || pending.pairing.as_ref().is_some_and(|id| !valid_text(id))
                || pending.auth_link_id.as_deref()
                    != self.installation.as_ref().map(|value| value.auth_link_id.as_str()))
        {
            return Err(AuthError::Storage);
        }
        Ok(())
    }
}

/// Exact durable exchange input and its idempotency key.
pub struct EndpointInstallExchange {
    device_id: String,
    pending: PendingExchange,
}

impl EndpointInstallExchange {
    #[must_use]
    pub fn key(&self) -> &str {
        &self.pending.idempotency_key
    }

    /// The per-install UUID the request pairs as `deviceId`.
    #[must_use]
    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    /// The name the request installs or renames the endpoint to.
    #[must_use]
    pub fn device_name(&self) -> &str {
        &self.pending.device_name
    }

    /// The installed link a rename renews; `None` for a first install.
    #[must_use]
    pub fn auth_link_id(&self) -> Option<&str> {
        self.pending.auth_link_id.as_deref()
    }

    /// The exchange body for the caller's plugin, pairing this device's
    /// identity as the plugin authentication data.
    #[must_use]
    pub fn request<'a>(&'a self, plugin_id: &'a str, model: &'a str) -> InstallRequest<'a, DeviceIdentity<'a>> {
        let identity = DeviceIdentity {
            device_id: &self.device_id,
            device_name: &self.pending.device_name,
            model,
        };
        InstallRequest::new(plugin_id, identity, self.auth_link_id())
    }
}

fn valid_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            14 => byte == b'4',
            19 => matches!(byte, b'8' | b'9' | b'a' | b'b'),
            _ => byte.is_ascii_hexdigit(),
        })
}

/// Allocate a random version 4 UUID for an install or logical request.
///
/// # Errors
/// Returns a safe storage error if OS randomness is unavailable.
pub fn new_request_id() -> Result<String, AuthError> {
    let mut bytes = [0_u8; 16];
    OsRng.try_fill_bytes(&mut bytes).map_err(|_| AuthError::Storage)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        u16::from_be_bytes([bytes[4], bytes[5]]),
        u16::from_be_bytes([bytes[6], bytes[7]]),
        u16::from_be_bytes([bytes[8], bytes[9]]),
        u64::from_be_bytes([0, 0, bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]])
    ))
}
