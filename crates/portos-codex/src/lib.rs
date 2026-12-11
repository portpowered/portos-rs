//! A Codex app-server client any Port OS harness can use: Echo's bridge (an
//! in-process Codex), the desktop agent (a `codex app-server` child) and
//! Android TV.
//!
//! - [`protocol`]: selected app-server wire types, and [`ThreadSettings`] for a
//!   client-tool-only thread.
//! - [`client`]: typed calls (`initialize`, sign-in, threads, turns, realtime
//!   calls) over caller-driven [`portos_jsonrpc::RpcIo`] in the Codex dialect.
//! - [`CodexEvent`]: the notifications a harness acts on between calls.
//! - [`Supervisor`]: one private Codex home and its generations, launched in
//!   process ([`LocalLauncher`]) or as a child ([`ChildLauncher`]), with a
//!   bounded restart budget read from a [`portos_types::Clock`].
//!
//! The `fake` feature adds [`fake::FakeAppServer`], a scripted app server for tests.
pub mod client;
pub mod connections;
mod events;
#[cfg(any(test, feature = "fake"))]
pub mod fake;
pub mod protocol;
mod settings;
mod supervisor;

pub use client::{CallError, ClientError, CodexRpc, Detail, DeviceLogin, TurnError};
pub use events::{CodexEvent, EventKind, emitted_at_ms};
pub use protocol::{ClientInfo, RealtimeStart, ThreadStart};
pub use settings::{DynamicTool, ThreadSettings, direct_namespaces, external_sandbox_policy, use_external_sandbox};
pub use supervisor::{
    ChildLauncher, CodexChild, CodexIo, ExecEnvironment, HomeMode, LocalGeneration, LocalHome, LocalIo, LocalLauncher,
    ProcessError, SpawnError, Supervisor, SupervisorConfig,
};
