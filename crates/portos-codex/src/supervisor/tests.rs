use super::*;
use portos_jsonrpc::{LocalFuture, LocalProgress, LocalTransport};
use portos_types::{Now, PausedClock};
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::task::{Context, Waker};
use std::time::UNIX_EPOCH;

struct PendingStart;

impl LocalLauncher for PendingStart {
    fn launch(&self, _: &SupervisorConfig, home: LocalHome) -> Box<dyn LocalGeneration> {
        Box::new(PendingGeneration { _home: home })
    }
}

struct PendingGeneration {
    _home: LocalHome,
}

impl LocalGeneration for PendingGeneration {
    fn ready(&mut self) -> LocalFuture<'_, Box<dyn LocalTransport>> {
        Box::pin(std::future::pending())
    }

    fn shutdown(&mut self) -> LocalFuture<'_, ()> {
        Box::pin(std::future::ready(Ok(())))
    }
}

/// A generation whose transport is ready at once and accepts every frame.
struct ReadyStart(Arc<AtomicUsize>);

impl LocalLauncher for ReadyStart {
    fn launch(&self, _: &SupervisorConfig, _: LocalHome) -> Box<dyn LocalGeneration> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::new(ReadyGeneration)
    }
}

struct ReadyGeneration;

impl LocalGeneration for ReadyGeneration {
    fn ready(&mut self) -> LocalFuture<'_, Box<dyn LocalTransport>> {
        Box::pin(std::future::ready(Ok(Box::new(Sink) as Box<dyn LocalTransport>)))
    }

    fn shutdown(&mut self) -> LocalFuture<'_, ()> {
        Box::pin(std::future::ready(Ok(())))
    }
}

struct Sink;

impl LocalTransport for Sink {
    fn step<'a>(&'a mut self, outgoing: Option<&'a serde_json::Value>) -> LocalFuture<'a, LocalProgress> {
        match outgoing {
            Some(_) => Box::pin(std::future::ready(Ok(LocalProgress::Sent))),
            None => Box::pin(std::future::pending()),
        }
    }
}

/// A shared clock the test advances.
struct TestClock(Mutex<PausedClock>);

impl TestClock {
    fn advance(&self, by: Duration) {
        if let Ok(mut clock) = self.0.lock() {
            clock.advance(by);
        }
    }
}

impl Clock for TestClock {
    fn now(&self) -> Now {
        self.0
            .lock()
            .map_or_else(|poisoned| poisoned.get_ref().now(), |clock| clock.now())
    }
}

fn private_parent() -> tempfile::TempDir {
    let parent = tempfile::Builder::new().prefix("portos-codex-").tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(parent.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    parent
}

#[tokio::test]
async fn cancelled_embedded_start_keeps_the_home_until_shutdown_then_reopens() -> Result<(), Box<dyn std::error::Error>>
{
    let parent = private_parent();
    let config = || SupervisorConfig::new(parent.path().join("home"));
    let mut owner = Supervisor::new_local(config(), PendingStart)?;
    {
        let mut starting = std::pin::pin!(owner.start());
        assert!(
            starting
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
    }
    assert!(matches!(owner.io(), Err(ProcessError::Unavailable)));
    assert!(matches!(
        Supervisor::new_local(config(), PendingStart),
        Err(ProcessError::PrivateHome)
    ));
    owner.shutdown().await?;
    drop(owner);
    drop(Supervisor::new_local(config(), PendingStart)?);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_never_ready_generation_times_out_and_is_shut_down() {
    let parent = private_parent();
    let mut owner = Supervisor::new_local(SupervisorConfig::new(parent.path().join("home")), PendingStart).unwrap();
    assert_eq!(owner.start().await, Err(ProcessError::Rpc(Error::Deadline)));
    assert!(matches!(owner.io(), Err(ProcessError::Unavailable)));
    assert_eq!(owner.start().await, Err(ProcessError::Unavailable));
}

#[tokio::test]
async fn restarts_follow_the_injected_clock() {
    let parent = private_parent();
    let clock = Arc::new(TestClock(Mutex::new(PausedClock::new(UNIX_EPOCH))));
    let launches = Arc::new(AtomicUsize::new(0));
    let mut config = SupervisorConfig::new(parent.path().join("home"));
    config.restart_limit = 2;
    let window = config.restart_window;
    let mut owner = Supervisor::new_local(config, ReadyStart(launches.clone()))
        .unwrap()
        .with_clock(clock.clone());
    owner.start().await.unwrap();
    owner.io().unwrap().notify("initialized").unwrap();
    owner.restart().await.unwrap();
    owner.restart().await.unwrap();
    assert_eq!(owner.restart().await, Err(ProcessError::Unavailable));
    assert!(matches!(owner.io(), Err(ProcessError::Unavailable)));
    clock.advance(window.saturating_sub(Duration::from_millis(1)));
    assert_eq!(owner.restart().await, Err(ProcessError::Unavailable));
    clock.advance(Duration::from_millis(1));
    owner.restart().await.unwrap();
    owner.io().unwrap().flush().await.unwrap();
    assert_eq!(launches.load(Ordering::SeqCst), 4);
    owner.shutdown().await.unwrap();
}

#[test]
fn restart_budget_expires_at_window_boundary() -> Result<(), ProcessError> {
    let window = Duration::from_secs(60);
    let mut budget = RestartBudget::default();
    let start = Duration::from_secs(5);
    budget.admit(start, 2, window)?;
    budget.admit(start, 2, window)?;
    assert_eq!(budget.admit(start, 2, window), Err(ProcessError::Unavailable));
    budget.admit(start + window, 2, window)?;
    budget.admit(start + window, 2, window)?;
    assert_eq!(budget.admit(start + window, 2, window), Err(ProcessError::Unavailable));
    assert_eq!(
        RestartBudget::default().admit(start, 0, window),
        Err(ProcessError::Unavailable)
    );
    Ok(())
}

#[test]
fn invalid_bounds_are_refused_before_the_home_is_touched() {
    let parent = private_parent();
    let home = parent.path().join("home");
    let mut config = SupervisorConfig::new(home.clone());
    config.restart_window = Duration::ZERO;
    assert!(matches!(
        Supervisor::new_local(config, PendingStart),
        Err(ProcessError::InvalidConfig)
    ));
    let mut config = SupervisorConfig::new(home.clone());
    config.max_line_bytes = 0;
    assert!(matches!(
        Supervisor::new_local(config, PendingStart),
        Err(ProcessError::Rpc(Error::InvalidLimits))
    ));
    assert!(!home.exists());
}

#[test]
fn child_command_runs_app_server_in_the_home_with_overrides() {
    let launcher = ChildLauncher::new("codex", ClientInfo::new("portos_test", "Port OS test", "0.1.0"))
        .env("SSL_CERT_FILE", "/synthetic/ca.pem");
    let overrides = [("a".to_owned(), "1".to_owned())];
    let home = std::path::Path::new("/synthetic/home");
    let cwd = std::path::Path::new("/synthetic/cwd");
    let command = launcher.command(home, cwd, &overrides);
    let command = command.as_std();
    assert_eq!(command.get_program(), "codex");
    assert_eq!(command.get_args().collect::<Vec<_>>(), ["app-server", "-c", "a=1"]);
    let env = |key: &str| {
        command
            .get_envs()
            .find(|(name, _)| *name == key)
            .and_then(|(_, value)| value)
    };
    assert_eq!(env("CODEX_HOME"), Some(home.as_os_str()));
    assert_eq!(env("SSL_CERT_FILE"), Some(std::ffi::OsStr::new("/synthetic/ca.pem")));
    assert_eq!(command.get_current_dir(), Some(cwd));
    assert_eq!(launcher.cwd_or("/default".into()), std::path::PathBuf::from("/default"));
    assert_eq!(
        launcher.cwd("/mine").cwd_or("/default".into()),
        std::path::PathBuf::from("/mine")
    );
}

#[tokio::test]
async fn a_missing_program_is_a_spawn_error_and_keeps_the_home() {
    let parent = private_parent();
    let config = SupervisorConfig::new(parent.path().join("home"));
    let launcher = ChildLauncher::new(parent.path().join("no-codex"), ClientInfo::new("t", "T", "0"));
    let mut owner = Supervisor::new_child(config, launcher).unwrap();
    let error = match owner.start().await {
        Err(ProcessError::Spawn(error)) => error,
        other => unreachable!("not a spawn error: {other:?}"),
    };
    // The OS's own error: its kind, code and text.
    assert_eq!(error.kind, io::ErrorKind::NotFound);
    let os = io::Error::from_raw_os_error(error.os_code.unwrap());
    assert_eq!(os.kind(), io::ErrorKind::NotFound);
    assert_eq!(error.text(), os.to_string());
    let shown = ProcessError::Spawn(error).to_string();
    assert_eq!(shown, format!("Codex process: could not start: {os}"));
    assert!(!shown.contains("no-codex"), "the path leaked: {shown}");
    assert_eq!(owner.pid(), None);
    assert!(owner.home().join("work").is_dir());
}

#[test]
fn a_spawn_error_without_an_os_code_reads_as_its_kind() {
    let error = SpawnError::from(&io::Error::other("custom"));
    assert_eq!((error.kind, error.os_code), (io::ErrorKind::Other, None));
    assert_eq!(error.text(), io::ErrorKind::Other.to_string());
}
