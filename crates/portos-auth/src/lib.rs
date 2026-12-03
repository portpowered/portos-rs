//! Port OS device linking. Credentials remain on the device host.
//!
//! One `AuthClient` owns a credential store; share it through `Arc` rather than
//! opening concurrent writers. Discovery and linking require explicit calls.
//! A failed refresh after server rotation requires recovery/relinking; it is
//! never retried automatically with the previous refresh credential.
//!
//! Three client modes sign in with the OAuth device-code grant:
//! [`LinkClient::Explicit`] (a pre-registered public client, one audience),
//! [`LinkClient::Automatic`] (dynamic client registration, then the REST and
//! MCP audiences together) and [`LinkClient::FirstParty`] (a built-in Port OS
//! client such as [`DESKTOP_CLIENT_ID`]: no registration, both audiences).

mod auth;
mod discovery;
mod proof;
mod refusal;
mod store;
mod wire;

/// Loopback-only authorization fixture; never enabled by a production device.
#[cfg(any(test, feature = "mock"))]
#[path = "auth_tests/mock.rs"]
pub mod mock;

pub use auth::{AuthClient, EndpointGrant, GrantBackup, GrantStatus, LinkInstructions};
pub use discovery::safe_url;
use portos_types::Secret;
pub use refusal::LinkFailure;
use std::{future::Future, path::PathBuf, pin::Pin, time::Duration};
pub use store::{CredentialStore, FileStore, GrantRecord};

/// The built-in Port OS desktop client. It uses the device-code grant only.
pub const DESKTOP_CLIENT_ID: &str = "port1/systems/zero/oauth-clients/desktop";

pub type TokenFuture<'a> = Pin<Box<dyn Future<Output = Result<Secret<String>, AuthError>> + Send + 'a>>;

/// Consumer seam for MCP: access is plain Bearer, without a `DPoP` proof.
pub trait TokenProvider: Send + Sync {
    fn access_token(&self) -> TokenFuture<'_>;
}

/// Provides only an endpoint-audience bearer for service REST and gateway.
pub trait EndpointTokenSource: Send + Sync {
    fn access_token(&self) -> TokenFuture<'_>;

    /// A newly refreshed token, for a gateway that ended the connection's
    /// token lifetime (close 4000) or refused the current one.
    fn fresh_token(&self) -> TokenFuture<'_> {
        self.access_token()
    }
}

/// The storage directory must be outside any repository and owned by this user.
pub struct AuthOptions<I = String> {
    pub resource_url: String,
    pub client_id: I,
    pub scopes: Vec<String>,
    pub storage_dir: PathBuf,
    pub request_timeout: Duration,
}

/// Select a pre-registered public client, register one on explicit link, or
/// use a first-party Port OS client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkClient {
    /// A pre-registered public client; it signs in for the resource alone.
    Explicit(String),
    /// Register a client named `name` (DCR) on explicit link; it signs in for
    /// the Port OS REST base and its `/mcp` resource together.
    Automatic { name: String },
    /// A built-in Port OS client with a fixed id, such as [`DESKTOP_CLIENT_ID`].
    /// No registration; it signs in for the REST base and `/mcp` together, so
    /// its grant serves the endpoint audience like an automatic client's.
    FirstParty(String),
}

impl LinkClient {
    /// The fixed client id of an explicit or first-party client.
    #[must_use]
    pub fn fixed_id(&self) -> Option<&str> {
        match self {
            Self::Explicit(id) | Self::FirstParty(id) => Some(id),
            Self::Automatic { .. } => None,
        }
    }

    /// Whether one sign-in approves both the REST base and the `/mcp` resource.
    #[must_use]
    pub fn two_audiences(&self) -> bool {
        matches!(self, Self::Automatic { .. } | Self::FirstParty(_))
    }
}

impl AuthOptions {
    fn explicit(self) -> AuthOptions<LinkClient> {
        AuthOptions {
            resource_url: self.resource_url,
            client_id: LinkClient::Explicit(self.client_id),
            scopes: self.scopes,
            storage_dir: self.storage_dir,
            request_timeout: self.request_timeout,
        }
    }
}

impl AuthOptions<LinkClient> {
    pub(crate) fn validate(&self) -> Result<(), AuthError> {
        let text = match &self.client_id {
            LinkClient::Explicit(id) | LinkClient::FirstParty(id) => id,
            LinkClient::Automatic { name } => name,
        };
        if !valid_text(text) || self.request_timeout.is_zero() {
            return Err(AuthError::Discovery);
        }
        Ok(())
    }
}

/// Non-blank text without control characters: the shape of every id Port OS issues.
#[must_use]
pub fn valid_text(text: &str) -> bool {
    !text.trim().is_empty() && !text.chars().any(char::is_control)
}

/// Fixed diagnostic categories deliberately omit response bodies and URLs.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum AuthError {
    #[error("OAuth discovery failed")]
    Discovery,
    #[error("Port OS registration is unavailable. Set mcp.client_id to use a registered client.")]
    RegistrationUnavailable,
    #[error("Port OS refused client registration (invalid_client_metadata).")]
    RegistrationRefused,
    #[error("OAuth transport failed; operation may be incomplete")]
    Transport,
    #[error("OAuth protocol failed")]
    Protocol,
    #[error("Link approval denied")]
    AccessDenied,
    #[error("Link code expired")]
    Expired,
    #[error("Grant requires relinking")]
    RelinkRequired,
    #[error("Grant storage failed; rotation may require recovery")]
    Storage,
}
