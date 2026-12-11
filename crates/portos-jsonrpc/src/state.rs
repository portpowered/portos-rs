//! Bounded request state. The IO owner supplies monotonic elapsed time.
use crate::{
    Dialect, Message, RequestId, encode,
    message::{ErrorBody, ErrorReply, Notification, Reply, Request},
};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt,
    marker::PhantomData,
    time::Duration,
};

/// Diagnostics carry only classifications and numeric error codes, never payloads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidLimits,
    Malformed,
    LineTooLong,
    PendingFull,
    EventsFull,
    Disconnected,
    Deadline,
    UnknownRequest,
    IdExhausted,
    Remote(i64),
    RemoteTransient(i64),
    /// The caller abandoned the operation.
    Cancelled,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "JSON-RPC: {self:?}")
    }
}
impl std::error::Error for Error {}

/// The peer's error reply: its code, message and optional data. `Debug`
/// shows only the code, class and sizes; read the text from the fields.
#[derive(Clone, PartialEq)]
pub struct RemoteError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
    /// The dialect classed this error as transient.
    pub retryable: bool,
}

impl RemoteError {
    /// The payload-free classification: [`Error::Remote`] or [`Error::RemoteTransient`].
    #[must_use]
    pub fn error(&self) -> Error {
        if self.retryable {
            Error::RemoteTransient(self.code)
        } else {
            Error::Remote(self.code)
        }
    }
}

impl fmt::Debug for RemoteError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RemoteError")
            .field("code", &self.code)
            .field("retryable", &self.retryable)
            .field("message_bytes", &self.message.len())
            .field("data", &self.data.is_some())
            .finish()
    }
}

/// A failed reply: its classification, and the peer's error body when the
/// peer answered with one (then `error` is [`Error::Remote`] or
/// [`Error::RemoteTransient`] with the same code).
#[derive(Clone, Debug, PartialEq)]
pub struct ReplyError {
    pub error: Error,
    pub remote: Option<RemoteError>,
}

impl From<Error> for ReplyError {
    fn from(error: Error) -> Self {
        Self { error, remote: None }
    }
}

impl From<RemoteError> for ReplyError {
    fn from(remote: RemoteError) -> Self {
        Self {
            error: remote.error(),
            remote: Some(remote),
        }
    }
}

impl From<ReplyError> for Error {
    fn from(value: ReplyError) -> Self {
        value.error
    }
}

impl fmt::Display for ReplyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.remote {
            Some(remote) => write!(formatter, "JSON-RPC: error {}: {}", remote.code, remote.message),
            None => self.error.fmt(formatter),
        }
    }
}
impl std::error::Error for ReplyError {}

/// Independent bounds for frames, admitted client calls, and unsolicited events.
#[derive(Clone, Copy)]
pub struct Limits {
    pub line_bytes: usize,
    pub pending_requests: usize,
    pub notifications: usize,
    pub request_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            line_bytes: 1_048_576,
            pending_requests: 128,
            notifications: 256,
            request_timeout: Duration::from_secs(10),
        }
    }
}

struct Pending {
    deadline: Duration,
    result: Option<Result<Value, ReplyError>>,
}

/// One process generation; completed replies occupy admission until consumed.
/// Cancellation removes admission; late or unknown replies are ignored.
/// A new generation must use a new state and fresh initialization, with no replay.
pub struct RpcState<D> {
    limits: Limits,
    next_id: i64,
    pending: BTreeMap<RequestId, Pending>,
    server_requests: BTreeSet<RequestId>,
    events: VecDeque<Message>,
    terminal: Option<Error>,
    dialect: PhantomData<D>,
}

impl<D: Dialect> RpcState<D> {
    /// # Errors
    /// All limits and the request timeout must be nonzero.
    pub fn new(limits: Limits) -> Result<Self, Error> {
        if limits.line_bytes == 0
            || limits.pending_requests == 0
            || limits.notifications == 0
            || limits.request_timeout.is_zero()
        {
            return Err(Error::InvalidLimits);
        }
        Ok(Self {
            limits,
            next_id: 0,
            pending: BTreeMap::new(),
            server_requests: BTreeSet::new(),
            events: VecDeque::new(),
            terminal: None,
            dialect: PhantomData,
        })
    }

    /// Admit a request and return its ID and bounded physical line.
    /// # Errors
    /// Admission and serialization failures leave no pending request.
    pub fn request(
        &mut self,
        method: &str,
        params: &impl Serialize,
        now: Duration,
    ) -> Result<(RequestId, Vec<u8>), Error> {
        let limit = self.limits.line_bytes;
        self.pack_request(method, params, now, |request| encode(request, limit))
    }

    pub(crate) fn local_request(
        &mut self,
        method: &str,
        params: &impl Serialize,
        now: Duration,
    ) -> Result<(RequestId, Value), Error> {
        self.pack_request(method, params, now, |request| to_value(request))
    }

    fn pack_request<T: Serialize, F>(
        &mut self,
        method: &str,
        params: &T,
        now: Duration,
        pack: impl FnOnce(&Request<'_, T>) -> Result<F, Error>,
    ) -> Result<(RequestId, F), Error> {
        self.connected()?;
        if self.pending.len() == self.limits.pending_requests {
            return Err(Error::PendingFull);
        }
        let next = self.next_id.checked_add(1).ok_or(Error::IdExhausted)?;
        let deadline = now
            .checked_add(self.limits.request_timeout)
            .ok_or(Error::InvalidLimits)?;
        let id = RequestId::Number(next);
        let frame = pack(&Request {
            jsonrpc: D::VERSION,
            id: &id,
            method,
            params,
        })?;
        self.next_id = next;
        self.pending.insert(id.clone(), Pending { deadline, result: None });
        Ok((id, frame))
    }

    /// Correlate an inbound frame. Queue overflow is a fatal connection error.
    /// # Errors
    /// Return terminal connection status or malformed duplicate server IDs.
    pub fn receive(&mut self, message: Message, now: Duration) -> Result<(), Error> {
        self.connected()?;
        self.expire(now);
        match message {
            Message::Response { id, result } => self.complete(&id, Ok(result)),
            Message::Failure {
                id,
                code,
                retryable,
                message,
                data,
            } => self.complete(
                &id,
                Err(ReplyError::from(RemoteError {
                    code,
                    message,
                    data,
                    retryable,
                })),
            ),
            event => {
                if self.events.len() == self.limits.notifications {
                    return self.fail(Error::EventsFull);
                }
                if let Message::Request { id, .. } = &event {
                    if self.server_requests.len() == self.limits.pending_requests {
                        return self.fail(Error::PendingFull);
                    }
                    if !self.server_requests.insert(id.clone()) {
                        return self.fail(Error::Malformed);
                    }
                }
                self.events.push_back(event);
            }
        }
        Ok(())
    }

    fn complete(&mut self, id: &RequestId, result: Result<Value, ReplyError>) {
        if let Some(pending) = self.pending.get_mut(id)
            && pending.result.is_none()
        {
            pending.result = Some(result);
        }
    }

    /// Deadline expiration is driven by the IO owner's clock, including idle time.
    pub fn expire(&mut self, now: Duration) {
        for pending in self.pending.values_mut() {
            if pending.result.is_none() && pending.deadline <= now {
                pending.result = Some(Err(Error::Deadline.into()));
            }
        }
    }

    #[must_use]
    pub fn next_deadline(&self) -> Option<Duration> {
        self.pending
            .values()
            .filter(|pending| pending.result.is_none())
            .map(|pending| pending.deadline)
            .min()
    }

    /// Take a reply once ready. None means this admitted call is still pending.
    /// # Errors
    /// An unknown/cancelled/already-consumed ID returns `UnknownRequest`.
    pub fn take_reply(&mut self, id: &RequestId) -> Result<Option<Result<Value, Error>>, Error> {
        Ok(self.take_reply_detailed(id)?.map(|reply| reply.map_err(Error::from)))
    }

    /// [`RpcState::take_reply`], keeping the peer's error body.
    /// # Errors
    /// An unknown/cancelled/already-consumed ID returns `UnknownRequest`.
    pub fn take_reply_detailed(&mut self, id: &RequestId) -> Result<Option<Result<Value, ReplyError>>, Error> {
        let pending = self.pending.get_mut(id).ok_or(Error::UnknownRequest)?;
        let result = pending.result.take();
        if result.is_some() {
            self.pending.remove(id);
        }
        Ok(result)
    }

    /// Cancel admission without replay; the monotonic ID will never be reused.
    pub fn cancel(&mut self, id: &RequestId) -> bool {
        self.pending.remove(id).is_some()
    }

    /// Accepted events remain drainable even after a connection failure.
    pub fn next_event(&mut self) -> Option<Message> {
        self.events.pop_front()
    }

    /// Answer a server request exactly once using its original numeric/string ID.
    /// # Errors
    /// Reject unsolicited IDs, disconnected sessions and oversized results.
    pub fn respond(&mut self, id: &RequestId, result: &impl Serialize) -> Result<Vec<u8>, Error> {
        let limit = self.limits.line_bytes;
        self.pack_response(id, result, |reply| encode(reply, limit))
    }

    pub(crate) fn local_response(&mut self, id: &RequestId, result: &impl Serialize) -> Result<Value, Error> {
        self.pack_response(id, result, |reply| to_value(reply))
    }

    /// Refuse a server request exactly once with an error `code` and `message`.
    /// # Errors
    /// Reject unsolicited IDs, disconnected sessions and oversized messages.
    pub fn respond_error(&mut self, id: &RequestId, code: i64, message: &str) -> Result<Vec<u8>, Error> {
        let limit = self.limits.line_bytes;
        self.pack_reply(id, |jsonrpc| encode(&error_reply(jsonrpc, id, code, message), limit))
    }

    pub(crate) fn local_error_response(&mut self, id: &RequestId, code: i64, message: &str) -> Result<Value, Error> {
        self.pack_reply(id, |jsonrpc| to_value(&error_reply(jsonrpc, id, code, message)))
    }

    fn pack_response<T: Serialize, F>(
        &mut self,
        id: &RequestId,
        result: &T,
        pack: impl FnOnce(&Reply<'_, T>) -> Result<F, Error>,
    ) -> Result<F, Error> {
        self.pack_reply(id, |jsonrpc| pack(&Reply { jsonrpc, id, result }))
    }

    fn pack_reply<F>(
        &mut self,
        id: &RequestId,
        pack: impl FnOnce(Option<&'static str>) -> Result<F, Error>,
    ) -> Result<F, Error> {
        self.connected()?;
        if !self.server_requests.contains(id) {
            return Err(Error::UnknownRequest);
        }
        let frame = pack(D::VERSION)?;
        self.server_requests.remove(id);
        Ok(frame)
    }

    /// Notifications share the same byte bound as requests and responses.
    /// # Errors
    /// Return a terminal, serialization or line-limit error.
    pub fn notify(&self, method: &str) -> Result<Vec<u8>, Error> {
        self.connected()?;
        encode(&Self::notification(method), self.limits.line_bytes)
    }

    pub(crate) fn notification(method: &str) -> Notification<'_> {
        Notification {
            jsonrpc: D::VERSION,
            method,
        }
    }

    /// Disconnect fails every still-pending call, retaining earlier completions.
    pub fn disconnect(&mut self, reason: Error) {
        if self.terminal.is_some() {
            return;
        }
        self.terminal = Some(reason);
        self.server_requests.clear();
        for pending in self.pending.values_mut() {
            if pending.result.is_none() {
                pending.result = Some(Err(reason.into()));
            }
        }
    }

    fn connected(&self) -> Result<(), Error> {
        self.terminal.map_or(Ok(()), Err)
    }

    fn fail(&mut self, error: Error) -> Result<(), Error> {
        self.disconnect(error);
        Err(error)
    }
}

fn error_reply<'a>(jsonrpc: Option<&'static str>, id: &'a RequestId, code: i64, message: &'a str) -> ErrorReply<'a> {
    ErrorReply {
        jsonrpc,
        id,
        error: ErrorBody { code, message },
    }
}

fn to_value(value: &impl Serialize) -> Result<Value, Error> {
    serde_json::to_value(value).map_err(|_| Error::Malformed)
}

#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;
