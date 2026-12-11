//! Caller-driven asynchronous JSONL transport. No detached tasks or hidden queues.
use crate::{Decoder, Dialect, Error, Limits, Message, ReplyError, RequestId, RpcState};
use serde::Serialize;
use serde_json::Value;
use std::{collections::VecDeque, future::pending, pin::Pin};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::{Instant, sleep_until},
};

struct Frame {
    id: Option<RequestId>,
    output: Output,
    offset: usize,
    deadline: Instant,
}

enum Output {
    Stream(Vec<u8>),
    Local(Value),
}

enum Transport<R, W, D> {
    Stream { reader: R, writer: W, decoder: Decoder<D> },
    Local(Box<dyn LocalTransport>),
}

enum Progress {
    Read(std::io::Result<usize>),
    Write(std::io::Result<usize>),
    Flushed(std::io::Result<()>),
    Local(Result<LocalProgress, Error>),
    Timer,
}

/// One completed operation on the embedded message transport.
pub enum LocalProgress {
    Sent,
    Received(Message),
    Wake,
}

/// An asynchronous operation on the embedded transport.
pub type LocalFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, Error>> + Send + 'a>>;

/// The in-process adapter carries the same envelopes without stdio framing.
pub trait LocalTransport: Send {
    /// Drive one operation. Dropping the wait must preserve already admitted work.
    fn step<'a>(&'a mut self, outgoing: Option<&'a Value>) -> LocalFuture<'a, LocalProgress>;
}

/// A single initialized-or-uninitialized process generation's stream driver.
/// Call `progress`, `wait_reply` or `next_event` to drive both IO directions and
/// deadlines. OS pipes provide backpressure while the caller is idle.
/// Dropping a wait future preserves partial input/output and its admitted ID;
/// the caller must explicitly `cancel` that ID to abandon the request.
pub struct RpcIo<R, W, D> {
    transport: Option<Transport<R, W, D>>,
    state: RpcState<D>,
    outgoing: VecDeque<Frame>,
    limits: Limits,
    epoch: Instant,
    terminal: Option<Error>,
}

impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin, D: Dialect> RpcIo<R, W, D> {
    /// # Errors
    /// All byte, queue and timeout bounds must be nonzero.
    pub fn new(reader: R, writer: W, limits: Limits) -> Result<Self, Error> {
        let decoder = Decoder::new(limits.line_bytes)?;
        Self::from_transport(
            Transport::Stream {
                reader,
                writer,
                decoder,
            },
            limits,
        )
    }

    /// Construct RPC state for an already initialized in-process transport.
    /// # Errors
    /// All byte, queue and timeout bounds must be nonzero.
    pub fn new_local(transport: Box<dyn LocalTransport>, limits: Limits) -> Result<Self, Error> {
        Self::from_transport(Transport::Local(transport), limits)
    }

    fn from_transport(transport: Transport<R, W, D>, limits: Limits) -> Result<Self, Error> {
        Ok(Self {
            transport: Some(transport),
            state: RpcState::new(limits)?,
            outgoing: VecDeque::new(),
            limits,
            epoch: Instant::now(),
            terminal: None,
        })
    }

    /// Skip and count stdout lines that are not JSON objects (a child's stray
    /// log output) instead of closing the connection. Lines over the limit
    /// and malformed envelopes still close it. In-process transports carry
    /// no lines, so this does nothing for them.
    pub fn skip_non_json_lines(&mut self) {
        if let Some(Transport::Stream { decoder, .. }) = &mut self.transport {
            decoder.skip_non_objects();
        }
    }

    /// How many lines [`RpcIo::skip_non_json_lines`] has skipped, while the
    /// stream is open.
    #[must_use]
    pub fn skipped_lines(&self) -> u64 {
        match &self.transport {
            Some(Transport::Stream { decoder, .. }) => decoder.skipped(),
            _ => 0,
        }
    }

    /// Admit a call without blocking. IO starts on the next driver poll.
    /// # Errors
    /// Reject disconnected sessions, excess admission and oversized frames.
    pub fn begin_request(&mut self, method: &str, params: &impl Serialize) -> Result<RequestId, Error> {
        let deadline = self.admit_output()?;
        let now = self.epoch.elapsed();
        let (id, output) = if self.local() {
            let (id, value) = self.state.local_request(method, params, now)?;
            (id, Output::Local(value))
        } else {
            let (id, bytes) = self.state.request(method, params, now)?;
            (id, Output::Stream(bytes))
        };
        self.enqueue(Some(id.clone()), output, deadline);
        Ok(id)
    }

    /// Queue a method-only notification, e.g. `initialized`.
    /// # Errors
    /// Output admission uses the same finite frame count as pending calls.
    pub fn notify(&mut self, method: &str) -> Result<(), Error> {
        let deadline = self.admit_output()?;
        let output = if self.local() {
            Output::Local(serde_json::to_value(RpcState::<D>::notification(method)).map_err(|_| Error::Malformed)?)
        } else {
            Output::Stream(self.state.notify(method)?)
        };
        self.enqueue(None, output, deadline);
        Ok(())
    }

    /// Queue one response using the original server request ID.
    /// # Errors
    /// Rejected admission/serialization leaves the server request answerable.
    pub fn respond(&mut self, id: &RequestId, result: &impl Serialize) -> Result<(), Error> {
        let deadline = self.admit_output()?;
        let output = if self.local() {
            Output::Local(self.state.local_response(id, result)?)
        } else {
            Output::Stream(self.state.respond(id, result)?)
        };
        self.enqueue(None, output, deadline);
        Ok(())
    }

    /// Queue one error reply (for example -32601, method not found) using the
    /// original server request ID.
    /// # Errors
    /// Rejected admission/serialization leaves the server request answerable.
    pub fn respond_error(&mut self, id: &RequestId, code: i64, message: &str) -> Result<(), Error> {
        let deadline = self.admit_output()?;
        let output = if self.local() {
            Output::Local(self.state.local_error_response(id, code, message)?)
        } else {
            Output::Stream(self.state.respond_error(id, code, message)?)
        };
        self.enqueue(None, output, deadline);
        Ok(())
    }

    /// Release admission and discard a wholly unsent request. A partial frame
    /// must finish to preserve framing; any late response is ignored.
    pub fn cancel(&mut self, id: &RequestId) -> bool {
        self.outgoing
            .retain(|frame| frame.id.as_ref() != Some(id) || frame.offset != 0);
        self.state.cancel(id)
    }

    /// Wait for one admitted ID while servicing every inbound/outbound frame.
    /// # Errors
    /// Return the matching remote error, deadline or transport failure once.
    pub async fn wait_reply(&mut self, id: &RequestId) -> Result<Value, Error> {
        self.wait_reply_detailed(id).await.map_err(Error::from)
    }

    /// [`RpcIo::wait_reply`], keeping the peer's error code, message and data.
    /// # Errors
    /// Return the matching remote error, deadline or transport failure once.
    pub async fn wait_reply_detailed(&mut self, id: &RequestId) -> Result<Value, ReplyError> {
        loop {
            self.state.expire(self.epoch.elapsed());
            if let Some(reply) = self.state.take_reply_detailed(id)? {
                self.cancel(id);
                return reply;
            }
            // A failed pump settles all pending IDs. Read that settled reply on
            // the next iteration, preserving an already completed response.
            let _ = self.progress().await;
        }
    }

    /// Drain accepted events before reporting a terminal connection failure.
    /// # Errors
    /// Overflow is explicit; accepted notifications are never silently lost.
    pub async fn next_event(&mut self) -> Result<Message, Error> {
        loop {
            if let Some(event) = self.state.next_event() {
                return Ok(event);
            }
            self.connected()?;
            let _ = self.progress().await;
        }
    }

    /// Flush queued output while still servicing input and request deadlines.
    /// # Errors
    /// A stalled/failed write terminates this generation, including pending IDs.
    pub async fn flush(&mut self) -> Result<(), Error> {
        self.connected()?;
        while !self.outgoing.is_empty() {
            self.progress().await?;
        }
        Ok(())
    }

    /// Perform one cancellation-safe read, write, flush or deadline step.
    /// # Errors
    /// Malformed/oversized input, EOF, IO failure and queue overflow close IO.
    pub async fn progress(&mut self) -> Result<(), Error> {
        self.connected()?;
        if let Err(error) = self.expire() {
            self.close(error);
            return Err(error);
        }
        let deadline = self.next_deadline();
        let Some(transport) = &mut self.transport else {
            return Err(Error::Disconnected);
        };
        let mut bytes = [0; 4096];
        let step = tokio::select! {
            step = transport.step(&mut bytes, self.outgoing.front()) => step,
            () = wait_until(deadline) => Progress::Timer,
        };
        let result = match step {
            Progress::Read(Ok(0)) => Err(Error::Disconnected),
            Progress::Read(Ok(count)) => self.receive(&bytes[..count]),
            Progress::Local(Ok(LocalProgress::Received(message))) => self.state.receive(message, self.epoch.elapsed()),
            Progress::Local(Err(error)) => Err(error),
            Progress::Write(Ok(0) | Err(_)) | Progress::Read(Err(_)) | Progress::Flushed(Err(_)) => {
                Err(Error::Disconnected)
            }
            Progress::Write(Ok(count)) => {
                if let Some(frame) = self.outgoing.front_mut() {
                    frame.offset += count;
                }
                Ok(())
            }
            Progress::Flushed(Ok(())) | Progress::Local(Ok(LocalProgress::Sent)) => {
                self.outgoing.pop_front();
                Ok(())
            }
            Progress::Timer => self.expire(),
            Progress::Local(Ok(LocalProgress::Wake)) => Ok(()),
        };
        if let Err(error) = result {
            self.close(error);
        }
        result
    }

    /// Close both stream halves, fail pending calls and discard unsent output.
    /// Accepted events and earlier replies remain drainable; nothing is replayed.
    pub fn close(&mut self, reason: Error) {
        if self.terminal.is_none() {
            self.terminal = Some(reason);
            self.state.disconnect(reason);
            self.transport.take();
            self.outgoing.clear();
        }
    }

    fn receive(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let Some(Transport::Stream { decoder, .. }) = &mut self.transport else {
            return Err(Error::Disconnected);
        };
        for byte in bytes {
            if let Some(message) = decoder.push(*byte)? {
                self.state.receive(message, self.epoch.elapsed())?;
            }
        }
        Ok(())
    }

    fn expire(&mut self) -> Result<(), Error> {
        self.state.expire(self.epoch.elapsed());
        if self
            .outgoing
            .front()
            .is_some_and(|frame| frame.deadline <= Instant::now())
        {
            return Err(Error::Deadline);
        }
        Ok(())
    }

    fn connected(&self) -> Result<(), Error> {
        self.terminal.map_or(Ok(()), Err)
    }

    fn admit_output(&self) -> Result<Instant, Error> {
        self.connected()?;
        if self.outgoing.len() == self.limits.pending_requests {
            return Err(Error::PendingFull);
        }
        Instant::now()
            .checked_add(self.limits.request_timeout)
            .ok_or(Error::InvalidLimits)
    }

    fn local(&self) -> bool {
        matches!(self.transport, Some(Transport::Local(_)))
    }

    fn enqueue(&mut self, id: Option<RequestId>, output: Output, deadline: Instant) {
        self.outgoing.push_back(Frame {
            id,
            output,
            offset: 0,
            deadline,
        });
    }

    fn next_deadline(&self) -> Option<Instant> {
        let request = self
            .state
            .next_deadline()
            .and_then(|elapsed| self.epoch.checked_add(elapsed));
        request
            .into_iter()
            .chain(self.outgoing.front().map(|frame| frame.deadline))
            .min()
    }
}

impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin, D: Dialect> Transport<R, W, D> {
    async fn step(&mut self, buffer: &mut [u8], frame: Option<&Frame>) -> Progress {
        match self {
            Self::Stream { reader, writer, .. } => tokio::select! {
                result = reader.read(buffer) => Progress::Read(result),
                result = write_step(writer, frame) => result,
            },
            Self::Local(transport) => {
                let outgoing = frame.and_then(|frame| match &frame.output {
                    Output::Local(value) => Some(value),
                    Output::Stream(_) => None,
                });
                Progress::Local(transport.step(outgoing).await)
            }
        }
    }
}

async fn wait_until(deadline: Option<Instant>) {
    if let Some(deadline) = deadline {
        sleep_until(deadline).await;
    } else {
        pending::<()>().await;
    }
}

async fn write_step<W: AsyncWrite + Unpin>(writer: &mut W, frame: Option<&Frame>) -> Progress {
    let Some(frame) = frame else {
        return pending().await;
    };
    let Output::Stream(bytes) = &frame.output else {
        return Progress::Write(Err(std::io::Error::other("expected a stream frame")));
    };
    if frame.offset == bytes.len() {
        Progress::Flushed(writer.flush().await)
    } else {
        Progress::Write(writer.write(&bytes[frame.offset..]).await)
    }
}

#[cfg(test)]
#[path = "io_tests.rs"]
mod tests;
