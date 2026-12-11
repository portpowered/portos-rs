//! `ChildLauncher` against a real child process: this test's own executable,
//! which serves the fake app server when started as `<exe> app-server`.
use portos_codex::{
    ChildLauncher, ClientInfo, ProcessError, Supervisor, SupervisorConfig, ThreadStart,
    client::{self, refuse_requests},
    fake::FakeAppServer,
};
use portos_jsonrpc::Limits;
use std::{error::Error, path::Path, time::Duration};
use tokio::io::AsyncWriteExt;

type Outcome = Result<(), Box<dyn Error>>;

/// Lines that are not JSON objects, written before the fake serves.
const NOISE: &str = "WARN codex: starting\n\n[1, 2]\n\"text\"\n";

fn main() -> Outcome {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    if std::env::args().nth(1).as_deref() == Some("app-server") {
        return runtime.block_on(serve());
    }
    runtime.block_on(launcher_spawns_app_server_with_home_and_cwd())?;
    runtime.block_on(supervisor_initializes_restarts_and_reaps_children())?;
    Ok(())
}

/// The fake: it records its `CODEX_HOME`, working directory and arguments,
/// then serves stdio. A `signed-out` file in the home starts it signed out.
async fn serve() -> Outcome {
    let home = std::env::var_os("CODEX_HOME").ok_or("no CODEX_HOME")?;
    let home = Path::new(&home);
    let args: Vec<String> = std::env::args().skip(1).collect();
    let seen = format!("{}\n{}\n", std::env::current_dir()?.display(), args.join(" "));
    std::fs::write(home.join("launched"), seen)?;
    let server = if home.join("signed-out").exists() {
        FakeAppServer::signed_out()
    } else {
        FakeAppServer::new()
    };
    // A real app server may log to stdout; the client skips such lines.
    let mut stdout = tokio::io::stdout();
    stdout.write_all(NOISE.as_bytes()).await?;
    stdout.flush().await?;
    server.serve(tokio::io::stdin(), stdout).await?;
    Ok(())
}

fn client_info() -> ClientInfo {
    ClientInfo::new("portos_test", "Port OS test", "0.1.0")
}

fn check(condition: bool, what: &str) -> Outcome {
    if condition { Ok(()) } else { Err(what.into()) }
}

async fn launcher_spawns_app_server_with_home_and_cwd() -> Outcome {
    let root = tempfile::tempdir()?;
    let (home, cwd) = (root.path().join("home"), root.path().join("cwd"));
    std::fs::create_dir(&home)?;
    std::fs::create_dir(&cwd)?;
    std::fs::write(home.join("signed-out"), "")?;
    let launcher = ChildLauncher::new(std::env::current_exe()?, client_info());
    let mut child = launcher.spawn(&home, &cwd, &[("a".into(), "1".into())])?;
    let mut io = child.take_io(Limits::default())?;
    check(child.take_io(Limits::default()).is_err(), "pipes taken twice")?;
    client::initialize(&mut io, launcher.client()).await?;
    check(io.skipped_lines() == 4, "non-JSON lines skipped")?;
    check(!client::signed_in(&mut io).await?, "signed in")?;
    let login = client::start_device_login(&mut io).await?;
    check(login.code.expose() == "FAKE-CODE", "device code")?;
    let thread = client::start_thread(&mut io, &ThreadStart::ephemeral()).await?;
    let answer = client::run_turn(
        &mut io,
        &thread.thread.id,
        "ask",
        Duration::from_secs(60),
        refuse_requests,
    )
    .await?;
    check(answer == "You said: ask (refused -32601)", "turn answer")?;
    let record = std::fs::read_to_string(home.join("launched"))?;
    let canonical = record
        .lines()
        .next()
        .map(Path::new)
        .map(Path::canonicalize)
        .transpose()?;
    check(canonical.as_deref() == Some(cwd.canonicalize()?.as_path()), "child cwd")?;
    check(record.ends_with("app-server -c a=1\n"), "child args")?;
    child.shutdown(Duration::from_secs(30)).await?;
    check(child.id().is_none(), "child not reaped")?;
    Ok(())
}

async fn supervisor_initializes_restarts_and_reaps_children() -> Outcome {
    let root = tempfile::tempdir()?;
    let cwd = root.path().join("cwd");
    std::fs::create_dir(&cwd)?;
    let config = SupervisorConfig::new(root.path().join("home"));
    let launcher = ChildLauncher::new(std::env::current_exe()?, client_info()).cwd(&cwd);
    let mut owner = Supervisor::new_child(config, launcher)?;
    check(matches!(owner.io(), Err(ProcessError::Unavailable)), "io before start")?;
    owner.start().await?;
    check(owner.pid().is_some(), "no pid")?;
    let io = owner.io()?;
    check(client::signed_in(io).await?, "signed out")?;
    let thread = client::start_thread(io, &ThreadStart::ephemeral()).await?;
    check(thread.thread.id == "thread-1", "first thread")?;
    owner.restart().await?;
    check(owner.pid().is_some(), "no restarted child")?;
    // A fresh generation: its thread ids start again.
    let thread = client::start_thread(owner.io()?, &ThreadStart::ephemeral()).await?;
    check(thread.thread.id == "thread-1", "restarted thread")?;
    check(owner.home().join("launched").is_file(), "child home")?;
    owner.shutdown().await?;
    check(owner.pid().is_none(), "child not reaped")?;
    check(
        matches!(owner.io(), Err(ProcessError::Unavailable)),
        "io after shutdown",
    )?;
    Ok(())
}
