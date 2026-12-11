//! Private generation ownership, in process or as a child. Restarts are
//! explicit and never replay caller work.
mod child;
mod config;
mod home;
mod local;
use crate::{client, protocol::ClientInfo};
pub use child::{ChildLauncher, CodexChild};
pub use config::{ExecEnvironment, HomeMode, SupervisorConfig};
use home::ReservedHome;
pub use local::{LocalGeneration, LocalHome, LocalLauncher};
use portos_jsonrpc::{Codex, Error, RpcIo};
use portos_types::{Clock, SystemClock};
use std::{collections::VecDeque, fmt, io, sync::Arc, time::Duration};
use tokio::{
    process::{ChildStdin, ChildStdout},
    time::timeout,
};

/// Payload-free lifecycle diagnostics. Paths, overrides and stderr stay private.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessError {
    InvalidConfig,
    PrivateHome,
    Unavailable,
    /// The child could not start.
    Spawn(SpawnError),
    /// The child could not be killed or reaped in time.
    Reap,
    Rpc(Error),
}
impl fmt::Display for ProcessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn(error) => write!(f, "Codex process: could not start: {error}"),
            _ => write!(f, "Codex process: {self:?}"),
        }
    }
}

/// Why a child did not start: the OS error's kind and, when the OS reported
/// it, its code, from which [`SpawnError::text`] restores the OS's message.
/// Paths and arguments are left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpawnError {
    pub kind: io::ErrorKind,
    pub os_code: Option<i32>,
}

impl SpawnError {
    /// The OS's message for its error code, else the kind's description.
    #[must_use]
    pub fn text(&self) -> String {
        self.os_code.map_or_else(
            || self.kind.to_string(),
            |code| io::Error::from_raw_os_error(code).to_string(),
        )
    }
}

impl From<&io::Error> for SpawnError {
    fn from(error: &io::Error) -> Self {
        Self {
            kind: error.kind(),
            os_code: error.raw_os_error(),
        }
    }
}

impl fmt::Display for SpawnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text())
    }
}
impl std::error::Error for ProcessError {}
impl From<Error> for ProcessError {
    fn from(value: Error) -> Self {
        Self::Rpc(value)
    }
}
impl From<client::ClientError> for ProcessError {
    fn from(value: client::ClientError) -> Self {
        match value {
            client::ClientError::Rpc(error) => Self::Rpc(error),
            client::ClientError::Refused(remote) => Self::Rpc(remote.error()),
            client::ClientError::Unexpected => Self::Rpc(Error::Malformed),
        }
    }
}

/// The typed IO of either generation kind: a child's stdio, or an in-process
/// transport (whose stream types go unused).
pub type CodexIo = RpcIo<ChildStdout, ChildStdin, Codex>;
/// The name Echo's embedded generation knows the IO by.
pub type LocalIo = CodexIo;

enum Launcher {
    Local(Box<dyn LocalLauncher>),
    Child(Box<ChildLauncher>),
}

enum Generation {
    Local(Box<dyn LocalGeneration>),
    Child(Box<CodexChild>),
}

/// Owns one generation and its typed IO, holding the home lease through shutdown.
pub struct Supervisor {
    config: SupervisorConfig,
    io: Option<CodexIo>,
    restarts: RestartBudget,
    launched: bool,
    ready: bool,
    home: Arc<ReservedHome>,
    launcher: Launcher,
    generation: Option<Generation>,
    clock: Arc<dyn Clock + Send + Sync>,
}

impl Supervisor {
    /// Reserve the exclusive home for an in-process generation.
    /// # Errors
    /// Reject invalid bounds, unsafe paths, unavailable leases or failed auth cleanup.
    pub fn new_local(config: SupervisorConfig, launcher: impl LocalLauncher + 'static) -> Result<Self, ProcessError> {
        Self::prepare(config, Launcher::Local(Box::new(launcher)))
    }

    /// Reserve the exclusive home for `codex app-server` children, each started
    /// with that home as `CODEX_HOME` and initialized as the launcher's client.
    /// A child ignores [`SupervisorConfig::exec_environment`], which only an
    /// in-process launcher reads; pass a child its settings as config overrides.
    /// # Errors
    /// As [`Supervisor::new_local`].
    pub fn new_child(config: SupervisorConfig, launcher: ChildLauncher) -> Result<Self, ProcessError> {
        Self::prepare(config, Launcher::Child(Box::new(launcher)))
    }

    fn prepare(config: SupervisorConfig, launcher: Launcher) -> Result<Self, ProcessError> {
        portos_jsonrpc::RpcState::<Codex>::new(config.limits())?;
        if config.restart_window.is_zero() {
            return Err(ProcessError::InvalidConfig);
        }
        let home = Arc::new(config.prepare()?);
        Ok(Self {
            config,
            io: None,
            restarts: RestartBudget::default(),
            launched: false,
            ready: false,
            home,
            launcher,
            generation: None,
            clock: Arc::new(SystemClock),
        })
    }

    /// Read restart-budget time from `clock` instead of the host's.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn Clock + Send + Sync>) -> Self {
        self.clock = clock;
        self
    }

    /// Launch once. The owner retains a cancelled startup until shutdown or restart.
    /// # Errors
    /// Launch or initialization failure.
    pub async fn start(&mut self) -> Result<(), ProcessError> {
        if self.launched {
            return Err(ProcessError::Unavailable);
        }
        self.launched = true;
        self.launch().await
    }

    /// Shut down the previous generation, then initialize a fresh one.
    /// No IDs, pending requests, notifications or tool results cross generations.
    /// # Errors
    /// Exhausted restart budget, cleanup, launch or handshake failure.
    pub async fn restart(&mut self) -> Result<(), ProcessError> {
        if !self.launched {
            return self.start().await;
        }
        self.shutdown().await?;
        let now = self.clock.now().monotonic;
        self.restarts
            .admit(now, self.config.restart_limit, self.config.restart_window)?;
        self.launch().await
    }

    async fn launch(&mut self) -> Result<(), ProcessError> {
        // The child path is boxed so an in-process owner's futures, which
        // callers hold inline, stay the size of the in-process path alone.
        let io = match &self.launcher {
            Launcher::Local(_) => self.launch_local().await,
            Launcher::Child(_) => Box::pin(self.launch_child()).await,
        };
        let io = match io {
            Ok(io) => io,
            Err(error) => {
                // The launch failure is the error to report; a child that
                // cannot be reaped stays owned for the next shutdown.
                let _ = self.shutdown().await;
                return Err(error);
            }
        };
        self.io = Some(io);
        self.ready = true;
        Ok(())
    }

    async fn launch_local(&mut self) -> Result<CodexIo, ProcessError> {
        let Launcher::Local(launcher) = &self.launcher else {
            return Err(ProcessError::Unavailable);
        };
        let home = LocalHome(self.home.clone());
        let generation = self
            .generation
            .insert(Generation::Local(launcher.launch(&self.config, home)));
        let Generation::Local(generation) = generation else {
            return Err(ProcessError::Unavailable);
        };
        let transport = timeout(self.config.request_timeout, generation.ready())
            .await
            .map_err(|_| Error::Deadline)??;
        Ok(CodexIo::new_local(transport, self.config.limits())?)
    }

    async fn launch_child(&mut self) -> Result<CodexIo, ProcessError> {
        let Launcher::Child(launcher) = &self.launcher else {
            return Err(ProcessError::Unavailable);
        };
        let cwd = launcher.cwd_or(self.home.cwd());
        let child = launcher.spawn(&self.home.path, &cwd, &self.config.config_overrides)?;
        let Generation::Child(child) = self.generation.insert(Generation::Child(Box::new(child))) else {
            return Err(ProcessError::Unavailable);
        };
        let mut io = child.take_io(self.config.limits())?;
        handshake(&mut io, launcher.client()).await?;
        Ok(io)
    }

    /// Access initialized, bounded IO. Poll it to drive requests and deadlines.
    /// A terminal IO failure requires `shutdown` or explicit `restart` before reuse.
    /// # Errors
    /// No successful handshake in the current generation.
    pub fn io(&mut self) -> Result<&mut CodexIo, ProcessError> {
        if !self.ready {
            return Err(ProcessError::Unavailable);
        }
        self.io.as_mut().ok_or(ProcessError::Unavailable)
    }

    /// The current child's process id, for a child generation not yet reaped.
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        match &self.generation {
            Some(Generation::Child(child)) => child.id(),
            _ => None,
        }
    }

    /// The reserved, mode-specific Codex home.
    #[must_use]
    pub fn home(&self) -> &std::path::Path {
        &self.home.path
    }

    /// Close typed IO and await the generation's shutdown: an in-process
    /// generation's own, or a child's kill and reap within the request timeout.
    /// # Errors
    /// Returns a failure reported by the generation owner; a child that could
    /// not be reaped stays owned for another attempt.
    pub async fn shutdown(&mut self) -> Result<(), ProcessError> {
        self.ready = false;
        self.io.take();
        match &mut self.generation {
            Some(Generation::Local(generation)) => {
                let result = generation.shutdown().await;
                self.generation.take();
                result?;
            }
            Some(Generation::Child(child)) => {
                Box::pin(child.shutdown(self.config.request_timeout)).await?;
                self.generation.take();
            }
            None => {}
        }
        Ok(())
    }
}

async fn handshake(io: &mut CodexIo, client: &ClientInfo) -> Result<(), ProcessError> {
    Ok(client::initialize(io, client).await?)
}

#[derive(Default)]
struct RestartBudget(VecDeque<Duration>);

impl RestartBudget {
    fn admit(&mut self, now: Duration, limit: u32, window: Duration) -> Result<(), ProcessError> {
        self.0.retain(|at| now.saturating_sub(*at) < window);
        if self.0.len() >= limit as usize {
            return Err(ProcessError::Unavailable);
        }
        self.0.push_back(now);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
