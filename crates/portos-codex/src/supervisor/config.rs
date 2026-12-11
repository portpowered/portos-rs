use super::ProcessError;
use super::home::ReservedHome;
use portos_jsonrpc::Limits;
use portos_types::Secret;
use std::{path::PathBuf, time::Duration};

/// Credential storage policy for the dedicated app-server home.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HomeMode {
    #[default]
    Single,
    Chatgpt,
    ApiKey,
}

/// Private home and bounded request and restart policy for one Codex app server.
pub struct SupervisorConfig {
    pub codex_home: PathBuf,
    pub home_mode: HomeMode,
    /// Nominated key source to protect from the app server's sibling auth store.
    pub credential_source: Option<PathBuf>,
    /// TOML values, each passed to a child as its own `-c key=value` argument.
    pub config_overrides: Vec<(String, String)>,
    pub request_timeout: Duration,
    pub max_line_bytes: usize,
    pub max_pending_requests: usize,
    pub max_notifications: usize,
    pub restart_limit: u32,
    pub restart_window: Duration,
    /// A loopback exec-server the launcher registers as an environment, under
    /// the id the harness passes to [`crate::ThreadSettings::with_exec_environment`].
    /// `None` keeps Codex's shell and file tools without one. Only a
    /// [`super::LocalLauncher`] reads it; a child generation ignores it.
    pub exec_environment: Option<ExecEnvironment>,
}

/// Where the app server reaches an exec-server and the capability token it presents.
pub struct ExecEnvironment {
    /// A `ws://` loopback URL.
    pub url: String,
    pub bearer: Secret<String>,
}

impl SupervisorConfig {
    #[must_use]
    pub fn new(codex_home: PathBuf) -> Self {
        let limits = Limits::default();
        Self {
            codex_home,
            home_mode: HomeMode::default(),
            credential_source: None,
            config_overrides: Vec::new(),
            request_timeout: limits.request_timeout,
            max_line_bytes: limits.line_bytes,
            max_pending_requests: limits.pending_requests,
            max_notifications: limits.notifications,
            restart_limit: 2,
            restart_window: Duration::from_secs(60),
            exec_environment: None,
        }
    }

    /// The RPC bounds these settings select.
    #[must_use]
    pub fn limits(&self) -> Limits {
        Limits {
            line_bytes: self.max_line_bytes,
            pending_requests: self.max_pending_requests,
            notifications: self.max_notifications,
            request_timeout: self.request_timeout,
        }
    }

    pub(super) fn prepare(&self) -> Result<ReservedHome, ProcessError> {
        ReservedHome::prepare(&self.codex_home, self.home_mode, self.credential_source.as_deref())
    }
}
