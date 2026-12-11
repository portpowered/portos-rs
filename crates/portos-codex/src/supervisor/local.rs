//! An in-process app server's lifecycle plugs into the ordinary supervisor.
use super::{ProcessError, SupervisorConfig, home::ReservedHome};
use portos_jsonrpc::{LocalFuture, LocalTransport};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

/// Keeps the private home reserved until the generation has shut down.
pub struct LocalHome(pub(super) Arc<ReservedHome>);

impl LocalHome {
    /// Reserve the same private home the supervisor will use, without starting a generation.
    ///
    /// # Errors
    /// The configured home is unsafe or another owner holds the lease.
    pub fn reserve(config: &SupervisorConfig) -> Result<Self, ProcessError> {
        config.prepare().map(Arc::new).map(Self)
    }

    /// The reserved, mode-specific Codex home.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0.path
    }

    /// The isolated working directory inside that home.
    #[must_use]
    pub fn cwd(&self) -> PathBuf {
        self.0.cwd()
    }
}

/// Creates a managed generation before waiting for its initialization.
pub trait LocalLauncher: Send {
    fn launch(&self, config: &SupervisorConfig, home: LocalHome) -> Box<dyn LocalGeneration>;
}

/// Owns startup and teardown even if the caller cancels its readiness wait.
/// `ready` yields a transport the generation has already initialized.
pub trait LocalGeneration: Send {
    fn ready(&mut self) -> LocalFuture<'_, Box<dyn LocalTransport>>;
    fn shutdown(&mut self) -> LocalFuture<'_, ()>;
}
