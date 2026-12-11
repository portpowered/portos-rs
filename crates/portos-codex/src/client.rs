//! Typed app-server calls over caller-driven IO.
//!
//! Each call admits its request, then drives the [`RpcIo`] until its reply
//! (and, for turns and realtime calls, the notifications that finish it)
//! arrive. Messages a call does not consume, including server requests, go to
//! the caller's `aside` handler with the IO, so it can answer requests at once
//! or queue messages for later. Nothing runs in the background.
use crate::protocol::{
    AccountRead, AccountReadResult, ClientInfo, LoginParams, LoginResult, RealtimeStart, ThreadId, ThreadStartResult,
    initialize_params,
};
use portos_jsonrpc::{Codex, Error, Message, RpcIo};
use portos_types::Secret;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::fmt;
use tokio::io::{AsyncRead, AsyncWrite};

/// The Codex dialect's IO over any byte stream.
pub type CodexRpc<R, W> = RpcIo<R, W, Codex>;

/// A call failed before it produced a typed result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientError {
    /// Admission, transport, deadline or the app server's error reply.
    Rpc(Error),
    /// The reply did not have the expected shape.
    Unexpected,
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Codex client: {self:?}")
    }
}
impl std::error::Error for ClientError {}
impl From<Error> for ClientError {
    fn from(value: Error) -> Self {
        Self::Rpc(value)
    }
}

/// Text the app server reported, such as a failed turn's message. It is left
/// out of `Debug` and `Display`; read it with [`Detail::text`].
#[derive(Clone, PartialEq, Eq)]
pub struct Detail(String);

impl Detail {
    #[must_use]
    pub fn text(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Detail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Detail({} bytes)", self.0.len())
    }
}

/// Why a turn produced no answer. Only [`TurnError::NotSent`] and
/// [`TurnError::Refused`] mean the turn certainly did not run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnError {
    /// `turn/start` was never admitted to the transport.
    NotSent(Error),
    /// The app server answered `turn/start` with an error.
    Refused(Error),
    /// The connection failed after `turn/start` may have reached the app
    /// server: the agent may or may not have acted.
    OutcomeUnknown(Error),
    /// The turn ran and failed, with the app server's message when it gave one.
    Failed(Option<Detail>),
    /// The turn was interrupted before it finished.
    Interrupted,
}

impl fmt::Display for TurnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Codex turn: {self:?}")
    }
}
impl std::error::Error for TurnError {}

/// Why a realtime call did not start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallError {
    /// `thread/realtime/start` failed or was refused.
    Rpc(Error),
    /// The app server reported a realtime error before the SDP answer.
    Failed(Detail),
    /// The call closed before the SDP answer, with the server's reason.
    Closed(Option<Detail>),
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Codex call: {self:?}")
    }
}
impl std::error::Error for CallError {}

/// A `ChatGPT` device-code sign-in in progress; `account/login/completed`
/// follows as [`crate::EventKind::LoginCompleted`].
pub struct DeviceLogin {
    pub login_id: String,
    /// Where the user enters the code.
    pub url: String,
    pub code: Secret<String>,
}

/// An `aside` handler that drops every message a call does not consume.
pub fn ignore<R, W>(_: &mut CodexRpc<R, W>, _: Message) {}

async fn call<R, W, T>(io: &mut CodexRpc<R, W>, method: &str, params: &impl Serialize) -> Result<T, ClientError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    T: DeserializeOwned,
{
    let id = io.begin_request(method, params)?;
    let reply = io.wait_reply(&id).await?;
    serde_json::from_value(reply).map_err(|_| ClientError::Unexpected)
}

/// `initialize` with `experimentalApi`, then the `initialized` notification.
///
/// # Errors
/// The app server refused, or the transport failed.
pub async fn initialize<R, W>(io: &mut CodexRpc<R, W>, client: &ClientInfo) -> Result<(), ClientError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let id = io.begin_request("initialize", &initialize_params(client))?;
    io.wait_reply(&id).await?;
    io.notify("initialized")?;
    io.flush().await?;
    Ok(())
}

/// `account/read` without refreshing tokens.
///
/// # Errors
/// The call failed, or the account has a shape this crate does not project.
pub async fn account_read<R, W>(io: &mut CodexRpc<R, W>) -> Result<AccountReadResult, ClientError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    call(
        io,
        "account/read",
        &AccountRead {
            refresh_token: Some(false),
        },
    )
    .await
}

/// Whether the app server has a signed-in account of any kind.
///
/// # Errors
/// The call failed, or the reply is not an object.
pub async fn signed_in<R, W>(io: &mut CodexRpc<R, W>) -> Result<bool, ClientError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let reply: Value = call(
        io,
        "account/read",
        &AccountRead {
            refresh_token: Some(false),
        },
    )
    .await?;
    let reply = reply.as_object().ok_or(ClientError::Unexpected)?;
    Ok(reply.get("account").is_some_and(|account| !account.is_null()))
}

/// Start a `ChatGPT` device-code sign-in.
///
/// # Errors
/// The call failed, or the reply is not a device code.
pub async fn start_device_login<R, W>(io: &mut CodexRpc<R, W>) -> Result<DeviceLogin, ClientError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    match call(io, "account/login/start", &LoginParams::ChatgptDeviceCode {}).await? {
        LoginResult::ChatgptDeviceCode {
            login_id,
            verification_url,
            user_code,
        } => Ok(DeviceLogin {
            login_id,
            url: verification_url,
            code: user_code,
        }),
        LoginResult::ApiKey => Err(ClientError::Unexpected),
    }
}

/// `thread/start` with the given settings: [`crate::ThreadStart`] or
/// [`crate::ThreadSettings`].
///
/// # Errors
/// The call failed, or the reply carries no thread id.
pub async fn start_thread<R, W>(
    io: &mut CodexRpc<R, W>,
    settings: &impl Serialize,
) -> Result<ThreadStartResult, ClientError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    call(io, "thread/start", settings).await
}

/// Run one text turn and return its final agent message: the last completed
/// `agentMessage` item, or the streamed deltas when no item completed.
/// Wrap it in a timeout to bound a turn; a turn can run tools for long.
///
/// # Errors
/// See [`TurnError`]; once `turn/start` may have been sent, a transport
/// failure is [`TurnError::OutcomeUnknown`].
pub async fn run_turn<R, W, F>(
    io: &mut CodexRpc<R, W>,
    thread_id: &str,
    text: &str,
    mut aside: F,
) -> Result<String, TurnError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    F: FnMut(&mut CodexRpc<R, W>, Message),
{
    let params = json!({"threadId": thread_id, "input": [{"type": "text", "text": text}]});
    let id = io.begin_request("turn/start", &params).map_err(TurnError::NotSent)?;
    let reply = io.wait_reply(&id).await.map_err(|error| match error {
        Error::Remote(_) | Error::RemoteTransient(_) => TurnError::Refused(error),
        _ => TurnError::OutcomeUnknown(error),
    })?;
    let mut answer = TurnAnswer {
        thread_id,
        turn_id: reply.pointer("/turn/id").and_then(Value::as_str).map(str::to_owned),
        deltas: String::new(),
        last: None,
    };
    loop {
        let message = io.next_event().await.map_err(TurnError::OutcomeUnknown)?;
        match answer.observe(message) {
            Observed::Consumed => {}
            Observed::Finished(result) => return result,
            Observed::Other(message) => aside(io, message),
        }
    }
}

enum Observed<T> {
    Consumed,
    Finished(T),
    Other(Message),
}

struct TurnAnswer<'a> {
    thread_id: &'a str,
    turn_id: Option<String>,
    deltas: String,
    last: Option<String>,
}

impl TurnAnswer<'_> {
    fn observe(&mut self, message: Message) -> Observed<Result<String, TurnError>> {
        let Message::Notification { method, params, .. } = &message else {
            return Observed::Other(message);
        };
        let turn = params
            .get("turnId")
            .or_else(|| params.pointer("/turn/id"))
            .and_then(Value::as_str);
        let other_turn = matches!((self.turn_id.as_deref(), turn), (Some(mine), Some(theirs)) if mine != theirs);
        if params.get("threadId").and_then(Value::as_str) != Some(self.thread_id) || other_turn {
            return Observed::Other(message);
        }
        match method.as_str() {
            "item/agentMessage/delta" => {
                self.deltas
                    .push_str(params.get("delta").and_then(Value::as_str).unwrap_or_default());
            }
            "item/completed" if params.pointer("/item/type").and_then(Value::as_str) == Some("agentMessage") => {
                self.last = params.pointer("/item/text").and_then(Value::as_str).map(str::to_owned);
            }
            "turn/completed" => return Observed::Finished(self.finish(params)),
            _ => return Observed::Other(message),
        }
        Observed::Consumed
    }

    fn finish(&mut self, params: &Value) -> Result<String, TurnError> {
        match params.pointer("/turn/status").and_then(Value::as_str) {
            Some("failed") => {
                let message = params.pointer("/turn/error/message").and_then(Value::as_str);
                Err(TurnError::Failed(message.map(|text| Detail(text.to_owned()))))
            }
            Some("interrupted") => Err(TurnError::Interrupted),
            _ => Ok(self.last.take().unwrap_or_else(|| std::mem::take(&mut self.deltas))),
        }
    }
}

/// Start a realtime call with the caller's WebRTC offer and return the SDP
/// answer, which arrives as the `thread/realtime/sdp` notification.
///
/// A call does not end by itself when the peer leaves: the caller must
/// [`stop_call`] it.
///
/// # Errors
/// See [`CallError`].
pub async fn start_call<R, W, F>(
    io: &mut CodexRpc<R, W>,
    start: &RealtimeStart<'_>,
    mut aside: F,
) -> Result<String, CallError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    F: FnMut(&mut CodexRpc<R, W>, Message),
{
    let id = io
        .begin_request("thread/realtime/start", start)
        .map_err(CallError::Rpc)?;
    io.wait_reply(&id).await.map_err(CallError::Rpc)?;
    loop {
        let message = io.next_event().await.map_err(CallError::Rpc)?;
        match call_answer(start.thread_id(), message) {
            Observed::Consumed => {}
            Observed::Finished(result) => return result,
            Observed::Other(message) => aside(io, message),
        }
    }
}

fn call_answer(thread_id: &str, message: Message) -> Observed<Result<String, CallError>> {
    let Message::Notification { method, params, .. } = &message else {
        return Observed::Other(message);
    };
    if params.get("threadId").and_then(Value::as_str) != Some(thread_id) {
        return Observed::Other(message);
    }
    let text = |key: &str| {
        params
            .get(key)
            .and_then(Value::as_str)
            .map(|text| Detail(text.to_owned()))
    };
    match method.as_str() {
        "thread/realtime/sdp" => match params.get("sdp").and_then(Value::as_str) {
            Some(sdp) => Observed::Finished(Ok(sdp.to_owned())),
            None => Observed::Consumed,
        },
        "thread/realtime/error" => {
            let detail = text("message").unwrap_or_else(|| Detail(String::new()));
            Observed::Finished(Err(CallError::Failed(detail)))
        }
        "thread/realtime/closed" => Observed::Finished(Err(CallError::Closed(text("reason")))),
        _ => Observed::Other(message),
    }
}

/// `thread/realtime/stop`. `thread/realtime/closed` follows as
/// [`crate::EventKind::CallClosed`].
///
/// # Errors
/// The call failed or was refused.
pub async fn stop_call<R, W>(io: &mut CodexRpc<R, W>, thread_id: &str) -> Result<(), ClientError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let params = ThreadId {
        thread_id: thread_id.to_owned(),
    };
    let id = io.begin_request("thread/realtime/stop", &params)?;
    io.wait_reply(&id).await?;
    Ok(())
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
