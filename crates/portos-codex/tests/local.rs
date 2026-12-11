//! Supervisor lifecycle through in-process generations with isolated private homes.
use portos_codex::{LocalGeneration, LocalHome, LocalLauncher, ProcessError, Supervisor, SupervisorConfig};
use portos_jsonrpc::{Codex, Error as RpcError, LocalFuture, LocalProgress, LocalTransport, Message};
use serde_json::{Value, json};
use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
enum Startup {
    Ready,
    Refuse(RpcError),
    Stall,
}

#[derive(Debug, PartialEq, Eq)]
enum Receipt {
    Launch(usize),
    Shutdown(usize),
    Retired(usize),
}

type Receipts = Arc<Mutex<Vec<Receipt>>>;

struct Launcher {
    first: Startup,
    next: AtomicUsize,
    receipts: Receipts,
}

impl LocalLauncher for Launcher {
    fn launch(&self, config: &SupervisorConfig, home: LocalHome) -> Box<dyn LocalGeneration> {
        let number = self.next.fetch_add(1, Ordering::Relaxed);
        assert_eq!(
            config.config_overrides,
            [(String::from("fixture.option"), String::from(r#""space ; $literal""#))]
        );
        assert_eq!(home.path(), config.codex_home);
        assert_eq!(home.cwd(), home.path().join("work"));
        let launch = record(&self.receipts, Receipt::Launch(number));
        Box::new(Generation {
            _home: home,
            number,
            launch,
            startup: if number == 0 { self.first } else { Startup::Ready },
            receipts: self.receipts.clone(),
        })
    }
}

struct Generation {
    _home: LocalHome,
    number: usize,
    launch: std::result::Result<(), RpcError>,
    startup: Startup,
    receipts: Receipts,
}

impl LocalGeneration for Generation {
    fn ready(&mut self) -> LocalFuture<'_, Box<dyn LocalTransport>> {
        Box::pin(async {
            self.launch?;
            match self.startup {
                Startup::Ready => Ok(Box::new(Peer {
                    number: self.number,
                    queued: None,
                    requests: Vec::new(),
                }) as Box<dyn LocalTransport>),
                Startup::Refuse(error) => Err(error),
                Startup::Stall => std::future::pending().await,
            }
        })
    }

    fn shutdown(&mut self) -> LocalFuture<'_, ()> {
        Box::pin(async {
            tokio::task::yield_now().await;
            record(&self.receipts, Receipt::Shutdown(self.number))
        })
    }
}

impl Drop for Generation {
    fn drop(&mut self) {
        let _ = record(&self.receipts, Receipt::Retired(self.number));
    }
}

fn record(receipts: &Receipts, receipt: Receipt) -> std::result::Result<(), RpcError> {
    receipts.lock().map_err(|_| RpcError::Disconnected)?.push(receipt);
    Ok(())
}

struct Peer {
    number: usize,
    queued: Option<Message>,
    requests: Vec<String>,
}

impl LocalTransport for Peer {
    fn step<'a>(&'a mut self, outgoing: Option<&'a Value>) -> LocalFuture<'a, LocalProgress> {
        Box::pin(async move {
            let Some(request) = outgoing else {
                return match self.queued.take() {
                    Some(message) => Ok(LocalProgress::Received(message)),
                    None => std::future::pending().await,
                };
            };
            let method = request["method"].as_str().ok_or(RpcError::Malformed)?;
            self.requests.push(method.into());
            let message = match method {
                "inspect" => json!({"id":request["id"], "result":{
                    "generation":self.number, "requests":self.requests
                }}),
                "hold" => json!({"method":"holding","params":{"generation":self.number}}),
                "disconnect" => return Err(RpcError::Disconnected),
                _ => return Err(RpcError::Malformed),
            };
            assert!(
                self.queued
                    .replace(portos_jsonrpc::decode_value::<Codex>(message)?)
                    .is_none()
            );
            Ok(LocalProgress::Sent)
        })
    }
}

/// A private parent whose path has a space in it.
struct Fixture {
    root: PathBuf,
    _dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Result<Self> {
        let dir = tempfile::Builder::new()
            .prefix("portos codex typed generation-")
            .tempdir()?;
        Ok(Self {
            root: dir.path().canonicalize()?,
            _dir: dir,
        })
    }

    fn config(&self, home: &str) -> SupervisorConfig {
        let mut config = SupervisorConfig::new(self.root.join(home));
        config.request_timeout = REQUEST_TIMEOUT;
        config
            .config_overrides
            .push(("fixture.option".into(), r#""space ; $literal""#.into()));
        config
    }

    fn owner(&self, home: &str, first: Startup, receipts: &Receipts) -> std::result::Result<Supervisor, ProcessError> {
        Supervisor::new_local(
            self.config(home),
            Launcher {
                first,
                next: AtomicUsize::new(0),
                receipts: receipts.clone(),
            },
        )
    }
}

async fn inspect(owner: &mut Supervisor, generation: usize, requests: &[&str]) -> Result {
    let io = owner.io()?;
    let id = io.begin_request("inspect", &json!({}))?;
    assert_eq!(
        io.wait_reply(&id).await?,
        json!({"generation":generation, "requests":requests})
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn embedded_start_refusal_and_timeout_retire_before_readmission() -> Result {
    for (startup, expected) in [
        (Startup::Refuse(RpcError::Remote(-32600)), RpcError::Remote(-32600)),
        (Startup::Refuse(RpcError::Disconnected), RpcError::Disconnected),
        (Startup::Stall, RpcError::Deadline),
    ] {
        let fixture = Fixture::new()?;
        let receipts = Receipts::default();
        let mut owner = fixture.owner("home", startup, &receipts)?;
        assert!(matches!(owner.io(), Err(ProcessError::Unavailable)));
        assert_eq!(owner.start().await, Err(ProcessError::Rpc(expected)));
        assert!(matches!(owner.io(), Err(ProcessError::Unavailable)));
        assert_eq!(owner.start().await, Err(ProcessError::Unavailable));
        assert_eq!(
            *receipts.lock().unwrap(),
            [Receipt::Launch(0), Receipt::Shutdown(0), Receipt::Retired(0)]
        );
        owner.restart().await?;
        inspect(&mut owner, 1, &["inspect"]).await?;
        owner.shutdown().await?;
        owner.shutdown().await?;
        assert_eq!(
            *receipts.lock().unwrap(),
            [
                Receipt::Launch(0),
                Receipt::Shutdown(0),
                Receipt::Retired(0),
                Receipt::Launch(1),
                Receipt::Shutdown(1),
                Receipt::Retired(1),
            ]
        );
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn embedded_disconnect_restarts_without_replaying_pending_work() -> Result {
    let fixture = Fixture::new()?;
    let receipts = Receipts::default();
    let mut owner = fixture.owner("home", Startup::Ready, &receipts)?;
    owner.start().await?;
    for generation in 0..2 {
        let io = owner.io()?;
        let pending = io.begin_request("hold", &json!({}))?;
        assert!(
            matches!(io.next_event().await?, Message::Notification {method, params, ..}
            if method == "holding" && params["generation"] == generation)
        );
        let failed = io.begin_request("disconnect", &json!({}))?;
        assert_eq!(io.wait_reply(&failed).await, Err(RpcError::Disconnected));
        assert_eq!(io.wait_reply(&pending).await, Err(RpcError::Disconnected));
        assert_eq!(io.wait_reply(&pending).await, Err(RpcError::UnknownRequest));
        owner.restart().await?;
        inspect(&mut owner, generation + 1, &["inspect"]).await?;
    }
    assert_eq!(owner.restart().await, Err(ProcessError::Unavailable));
    assert!(matches!(owner.io(), Err(ProcessError::Unavailable)));
    assert_eq!(
        *receipts.lock().unwrap(),
        [
            Receipt::Launch(0),
            Receipt::Shutdown(0),
            Receipt::Retired(0),
            Receipt::Launch(1),
            Receipt::Shutdown(1),
            Receipt::Retired(1),
            Receipt::Launch(2),
            Receipt::Shutdown(2),
            Receipt::Retired(2),
        ]
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn embedded_request_deadline_expires_once_without_retiring_another_home() -> Result {
    let fixture = Fixture::new()?;
    let first_receipts = Receipts::default();
    let second_receipts = Receipts::default();
    let mut first = fixture.owner("first", Startup::Ready, &first_receipts)?;
    let mut second = fixture.owner("second", Startup::Ready, &second_receipts)?;
    let (left, right) = tokio::join!(first.start(), second.start());
    left?;
    right?;
    let io = first.io()?;
    let id = io.begin_request("hold", &json!({}))?;
    assert!(matches!(io.next_event().await?, Message::Notification {method, ..} if method == "holding"));
    tokio::time::advance(REQUEST_TIMEOUT).await;
    assert_eq!(io.wait_reply(&id).await, Err(RpcError::Deadline));
    assert_eq!(io.wait_reply(&id).await, Err(RpcError::UnknownRequest));
    first.shutdown().await?;
    assert_eq!(
        *first_receipts.lock().unwrap(),
        [Receipt::Launch(0), Receipt::Shutdown(0), Receipt::Retired(0)]
    );
    assert_eq!(*second_receipts.lock().unwrap(), [Receipt::Launch(0)]);
    inspect(&mut second, 0, &["inspect"]).await?;
    second.shutdown().await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn embedded_shutdown_reopens_home_without_mutating_auth_or_work() -> Result {
    let fixture = Fixture::new()?;
    let receipts = Receipts::default();
    let owner = || fixture.owner("home", Startup::Ready, &receipts);
    let mut active = owner()?;
    let home = fixture.config("home").codex_home;
    let auth = home.join("auth.json");
    let work = home.join("work/note");
    let marker = home.join(".echo-codex-owner");
    fs::write(&auth, b"local fixture")?;
    fs::write(&work, b"retained work")?;
    assert_private_work(home.join("work").as_path())?;
    active.start().await?;
    assert!(matches!(owner(), Err(ProcessError::PrivateHome)));
    inspect(&mut active, 0, &["inspect"]).await?;
    active.shutdown().await?;
    assert!(matches!(owner(), Err(ProcessError::PrivateHome)));
    drop(active);
    fs::write(&marker, b"retained marker")?;
    let mut reopened = owner()?;
    reopened.start().await?;
    inspect(&mut reopened, 0, &["inspect"]).await?;
    assert_eq!(fs::read(auth)?, b"local fixture");
    assert_eq!(fs::read(work)?, b"retained work");
    reopened.shutdown().await?;
    drop(reopened);
    assert_eq!(fs::read(marker)?, b"retained marker");
    Ok(())
}

#[cfg(unix)]
fn assert_private_work(work: &Path) -> Result {
    use std::os::unix::fs::PermissionsExt as _;
    assert_eq!(fs::metadata(work)?.permissions().mode() & 0o777, 0o700);
    Ok(())
}

#[cfg(not(unix))]
fn assert_private_work(work: &Path) -> Result {
    assert!(fs::metadata(work)?.is_dir());
    Ok(())
}
