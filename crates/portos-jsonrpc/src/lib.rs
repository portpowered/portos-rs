//! Bounded JSON-RPC for Port OS clients.
//!
//! - [`Decoder`] and [`encode`] frame one envelope per LF-terminated line, never
//!   buffering more than the configured line length.
//! - [`RpcState`] admits client calls, correlates replies, bounds unsolicited
//!   events and answers server requests exactly once.
//! - [`RpcIo`] drives a stream (or an in-process [`LocalTransport`]) under the
//!   caller's control: no detached tasks or hidden queues.
//!
//! The [`Dialect`] is a type parameter: [`JsonRpc2`] requires and sends
//! `"jsonrpc": "2.0"`; [`Codex`] (the Codex app server) refuses any `jsonrpc`
//! member and sends none. Diagnostics carry only classifications and numeric
//! error codes, never payloads; a peer's error text and data are kept in a
//! [`RemoteError`] for callers that ask ([`RpcIo::wait_reply_detailed`]).
mod codec;
mod dialect;
mod io;
mod message;
mod state;

pub use codec::{Decoder, encode};
pub use dialect::{Codex, Dialect, JsonRpc2};
pub use io::{LocalFuture, LocalProgress, LocalTransport, RpcIo};
pub use message::{Message, RequestId, decode, decode_value};
pub use state::{Error, Limits, RemoteError, ReplyError, RpcState};
