//! A `codex app-server` child process speaking JSONL over its stdio.
use super::{CodexIo, ProcessError, SpawnError};
use crate::protocol::ClientInfo;
use portos_jsonrpc::Limits;
use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};

/// Starts `<program> app-server` with its own `CODEX_HOME` and working
/// directory, piped stdio and kill-on-drop; on Windows without a console window.
/// The child inherits the caller's environment plus [`ChildLauncher::env`].
#[derive(Clone, Debug)]
pub struct ChildLauncher {
    program: PathBuf,
    client: ClientInfo,
    cwd: Option<PathBuf>,
    env: Vec<(OsString, OsString)>,
    stderr: bool,
}

impl ChildLauncher {
    /// `client` is what the supervisor's `initialize` reports.
    #[must_use]
    pub fn new(program: impl Into<PathBuf>, client: ClientInfo) -> Self {
        Self {
            program: program.into(),
            client,
            cwd: None,
            env: Vec::new(),
            stderr: false,
        }
    }

    /// Where the supervisor starts the child; by default the home's `work` directory.
    #[must_use]
    pub fn cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    /// Set one more environment variable in the child.
    #[must_use]
    pub fn env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// Pipe the child's stderr for [`CodexChild::take_stderr`]; it is discarded
    /// otherwise. A piped stderr must be drained, or the child can block.
    #[must_use]
    pub fn pipe_stderr(mut self) -> Self {
        self.stderr = true;
        self
    }

    #[must_use]
    pub fn client(&self) -> &ClientInfo {
        &self.client
    }

    pub(super) fn cwd_or(&self, default: PathBuf) -> PathBuf {
        self.cwd.clone().unwrap_or(default)
    }

    /// The command [`ChildLauncher::spawn`] runs.
    #[must_use]
    pub fn command(&self, codex_home: &Path, cwd: &Path, overrides: &[(String, String)]) -> Command {
        let mut command = Command::new(&self.program);
        command.arg("app-server");
        for (key, value) in overrides {
            command.arg("-c").arg(format!("{key}={value}"));
        }
        command.envs(self.env.iter().map(|(key, value)| (key, value)));
        command.env("CODEX_HOME", codex_home).current_dir(cwd);
        let stderr = if self.stderr { Stdio::piped() } else { Stdio::null() };
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        command
    }

    /// Spawn the app server. It is not initialized yet.
    ///
    /// # Errors
    /// [`ProcessError::Spawn`] when the program cannot start or has no stdio.
    pub fn spawn(
        &self,
        codex_home: &Path,
        cwd: &Path,
        overrides: &[(String, String)],
    ) -> Result<CodexChild, ProcessError> {
        let mut child = self
            .command(codex_home, cwd, overrides)
            .spawn()
            .map_err(|error| ProcessError::Spawn(SpawnError::from(&error)))?;
        let (Some(stdout), Some(stdin)) = (child.stdout.take(), child.stdin.take()) else {
            return Err(ProcessError::Spawn(SpawnError {
                kind: io::ErrorKind::BrokenPipe,
                os_code: None,
            }));
        };
        let stderr = child.stderr.take();
        Ok(CodexChild {
            child,
            pipes: Some((stdout, stdin)),
            stderr,
        })
    }
}

/// A running app server. Dropping it kills the process.
pub struct CodexChild {
    child: Child,
    pipes: Option<(ChildStdout, ChildStdin)>,
    stderr: Option<ChildStderr>,
}

impl CodexChild {
    /// Bounded IO over the child's stdio; available once.
    ///
    /// # Errors
    /// The pipes were already taken, or the limits are invalid.
    pub fn take_io(&mut self, limits: Limits) -> Result<CodexIo, ProcessError> {
        let (stdout, stdin) = self.pipes.take().ok_or(ProcessError::Unavailable)?;
        let mut io = CodexIo::new(stdout, stdin, limits)?;
        // The app server's stdout may carry stray log lines.
        io.skip_non_json_lines();
        Ok(io)
    }

    /// The piped stderr, when [`ChildLauncher::pipe_stderr`] asked for it.
    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.stderr.take()
    }

    /// The OS process id while the child has not been reaped.
    #[must_use]
    pub fn id(&self) -> Option<u32> {
        self.child.id()
    }

    /// Kill the child unless it already exited, and reap it within `within`.
    ///
    /// # Errors
    /// [`ProcessError::Reap`] when it could not be killed or reaped in time;
    /// the child stays owned for another attempt.
    pub async fn shutdown(&mut self, within: Duration) -> Result<(), ProcessError> {
        self.pipes.take();
        if self.child.try_wait().map_err(|_| ProcessError::Reap)?.is_none() {
            self.child.start_kill().map_err(|_| ProcessError::Reap)?;
        }
        tokio::time::timeout(within, self.child.wait())
            .await
            .map_err(|_| ProcessError::Reap)?
            .map_err(|_| ProcessError::Reap)?;
        Ok(())
    }
}
