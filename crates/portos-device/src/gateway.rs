//! The device gateway link: one WebSocket per paired auth link, held open
//! with keepalives and reconnected by close-code policy, carrying command
//! frames down; replies and state go up through `POST /messages`.
//!
//! TODO: upstream messages and acks over the socket itself. Frames already
//! arrive on one reader and the sink is owned by `receive`, so an upstream
//! queue can join that loop without changing [`Device`] or [`CommandHandler`].
mod close;
mod outbox;
mod tls;

use crate::{
    Attempts,
    commands::{CommandHandler, Receipts, Routes},
    new_request_id,
};
use close::Close;
use futures_util::{SinkExt, Stream, StreamExt, stream::FuturesUnordered};
pub use outbox::{Delivery, MAX_REFUSAL, Outbox};
use portos_auth::{AuthError, EndpointTokenSource};
use reqwest::{Client, Url};
use std::{fmt::Write as _, future::Future, pin::Pin, time::Duration};
use tokio::{
    net::TcpStream,
    sync::{mpsc, watch},
    time::{Instant, MissedTickBehavior, interval_at, timeout},
};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async_tls_with_config,
    tungstenite::{
        Message,
        client::IntoClientRequest,
        http::{HeaderValue, header::AUTHORIZATION},
        protocol::WebSocketConfig,
    },
};

/// Every gateway upgrade and message post is bounded by this.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// A command's reply must be posted within this of its arrival.
pub const REPLY_WINDOW: Duration = Duration::from_secs(10);
/// The device sends the text frame `ping` this often; the gateway answers `pong`.
pub const KEEPALIVE: Duration = Duration::from_secs(45);
const MAX_COMMAND: usize = 64 * 1024;
const QUEUED_COMMANDS: usize = 32;
const IN_FLIGHT_REPLIES: usize = 16;
/// The gateway URL template ends with this marker for the percent-encoded auth link.
pub const PATH_MARKER: &str = "{authLinkId}";
/// Gateway close codes (live gateway README).
pub const CLOSE_CYCLE: u16 = 4000;
pub const CLOSE_UNAUTHORIZED: u16 = 4401;
pub const CLOSE_FORBIDDEN: u16 = 4403;
pub const CLOSE_REPLACED: u16 = 4409;
pub const CLOSE_RETRY: u16 = 4503;
/// Consecutive 4401 closes, each after a fresh token, before giving up.
const REFUSALS: u32 = 3;
/// A 4403 stops once a refreshed retry was already refused.
const FORBIDDEN_REFUSALS: u32 = 2;
const PING: &str = "ping";
const PONG: &str = "pong";

/// A boxed unit of uplink work: a command's reply, or a report the device raises.
pub type Job<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

/// Uplink work a device raises itself while it is served.
pub type Jobs<'a> = Pin<Box<dyn Stream<Item = Job<'a>> + Send + 'a>>;

/// The device side of one served link, beside its routes' command handlers.
pub trait Device: Send + Sync {
    /// Runs inside each live connection, for example to report state: Port
    /// OS marks the device by its socket. Returning ends that connection
    /// locally, and the link reconnects.
    fn connected<'a>(&'a self, outbox: &'a Outbox<'a>) -> Job<'a>;

    /// Work the device raises itself for as long as the link is served, run
    /// beside command replies and bounded with them.
    fn jobs<'a>(&'a self, _outbox: &'a Outbox<'a>) -> Jobs<'a> {
        Box::pin(futures_util::stream::pending())
    }
}

/// Whether the link is up, for a device's own status display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkState {
    Connecting,
    Connected,
}

/// Why a served link stopped for good.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// The gateway refused or replaced this device; pairing again may help.
    Unavailable,
    /// The grant needs relinking before the link can open.
    Relink,
}

/// A gateway upgrade that did not open, as fixed categories only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failure {
    pub reason: &'static str,
    pub http_status: Option<u16>,
    /// Consecutive failures so far.
    pub attempt: u32,
    /// Whether the link tries again.
    pub retry: bool,
}

/// Lifecycle callbacks of a served link. Arguments carry fixed reasons, codes
/// and counts only: never ids, tokens or URLs.
pub trait LinkEvents: Send + Sync {
    fn state(&self, state: LinkState);
    fn connecting(&self, _fresh_token: bool) {}
    fn connected(&self) {}
    /// The socket closed; `reconnect` is false when the link stops.
    fn closed(&self, _code: Option<u16>, _reason: &'static str, _reconnect: bool) {}
    /// An upgrade failed: its first time, a changed reason and every
    /// power-of-two repeat.
    fn failed(&self, _failure: Failure) {}
}

/// The gateway and `/messages` clients of one Port OS endpoint API.
pub struct Gateway {
    socket_prefix: String,
    messages: Url,
    http: Client,
    connector: Option<Connector>,
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Frame {
    text: tokio_tungstenite::tungstenite::Utf8Bytes,
    received: Instant,
}

impl Gateway {
    /// `template` is the gateway URL ending in [`PATH_MARKER`]; `api` is the
    /// endpoint API base whose `/messages` takes the uplink. Both must be
    /// encrypted (`wss`/`https`), or, with `loopback`, plain to literal
    /// `127.0.0.1`. `ca_pem` adds configured roots to both clients' native ones.
    #[must_use]
    pub fn new(template: &str, api: &str, loopback: bool, ca_pem: Option<&[u8]>) -> Option<Self> {
        let mut messages = Url::parse(api).ok()?;
        let gateway = template.strip_suffix(PATH_MARKER)?;
        let url = Url::parse(gateway).ok()?;
        let schemes = (messages.scheme(), url.scheme());
        let encrypted = schemes == ("https", "wss");
        let synthetic = loopback
            && schemes == ("http", "ws")
            && messages.host_str() == Some("127.0.0.1")
            && url.host_str() == Some("127.0.0.1");
        if !(encrypted || synthetic) {
            return None;
        }
        if [&url, &messages].into_iter().any(|url| {
            url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
        }) {
            return None;
        }
        messages.set_path("/messages");
        let trust = tls::Trust::configured(ca_pem, encrypted)?;
        let mut http = Client::builder()
            .use_rustls_tls()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .timeout(REQUEST_TIMEOUT);
        for root in trust.rest {
            http = http.add_root_certificate(root);
        }
        Some(Self {
            socket_prefix: gateway.into(),
            messages,
            http: http.build().ok()?,
            connector: trust.gateway,
        })
    }

    /// Post messages with `tokens`, outside a served link too.
    #[must_use]
    pub fn outbox<'a>(&'a self, tokens: &'a dyn EndpointTokenSource) -> Outbox<'a> {
        Outbox { gateway: self, tokens }
    }

    async fn handshake(
        &self,
        auth_link: &str,
        tokens: &dyn EndpointTokenSource,
        fresh: bool,
    ) -> Result<Socket, Refused> {
        let refused = |stop, reason| Refused {
            stop,
            reason,
            http_status: None,
            token: false,
        };
        let url = addressed(&self.socket_prefix, auth_link);
        let mut request = url
            .into_client_request()
            .map_err(|_| refused(Some(Ended::Unavailable), "request"))?;
        let token = if fresh {
            tokens.fresh_token().await
        } else {
            tokens.access_token().await
        }
        .map_err(|error| Refused {
            token: true,
            ..refused(token_stop(&error), auth_reason(&error))
        })?;
        let mut bearer = HeaderValue::from_str(&format!("Bearer {}", token.expose()))
            .map_err(|_| refused(Some(Ended::Unavailable), "request"))?;
        bearer.set_sensitive(true);
        request.headers_mut().insert(AUTHORIZATION, bearer);
        let config = WebSocketConfig::default()
            .max_frame_size(Some(MAX_COMMAND))
            .max_message_size(Some(MAX_COMMAND));
        let connect = connect_async_tls_with_config(request, Some(config), false, self.connector.clone());
        match timeout(REQUEST_TIMEOUT, connect).await {
            Ok(Ok((socket, _))) => Ok(socket),
            Ok(Err(tokio_tungstenite::tungstenite::Error::Http(response))) => {
                let status = response.status();
                let terminal = status.is_client_error() || status.is_redirection();
                Err(Refused {
                    stop: terminal.then_some(Ended::Unavailable),
                    reason: if terminal { "rejected" } else { "server_error" },
                    http_status: Some(status.as_u16()),
                    token: false,
                })
            }
            Ok(Err(error)) => Err(refused(None, tls::unanswered(&error))),
            Err(_) => Err(refused(None, "timeout")),
        }
    }

    /// Open one gateway upgrade for `auth_link` and close it at once: a
    /// reachability and trust check that serves nothing.
    ///
    /// # Errors
    /// The failure the upgrade met, as its first attempt.
    pub async fn check(&self, auth_link: &str, tokens: &dyn EndpointTokenSource) -> Result<(), Failure> {
        match self.handshake(auth_link, tokens, false).await {
            Ok(mut socket) => {
                let _ = socket.close(None).await;
                Ok(())
            }
            Err(refused) => Err(Failure {
                reason: refused.reason,
                http_status: refused.http_status,
                attempt: 1,
                retry: refused.stop.is_none(),
            }),
        }
    }

    /// Hold the gateway connection for `auth_link` and answer the commands
    /// of every route in `routes` until the link stops for good.
    pub async fn serve(
        &self,
        auth_link: &str,
        tokens: &dyn EndpointTokenSource,
        routes: &Routes<'_>,
        device: &dyn Device,
        events: &dyn LinkEvents,
    ) -> Ended {
        let outbox = self.outbox(tokens);
        let (intake, frames) = mpsc::channel(QUEUED_COMMANDS);
        tokio::select! {
            ended = self.hold(auth_link, tokens, &outbox, device, events, &intake) => ended,
            () = respond(frames, routes, device, &outbox) => Ended::Unavailable,
        }
    }

    async fn hold(
        &self,
        auth_link: &str,
        tokens: &dyn EndpointTokenSource,
        outbox: &Outbox<'_>,
        device: &dyn Device,
        events: &dyn LinkEvents,
        intake: &mpsc::Sender<Frame>,
    ) -> Ended {
        let mut retry = Retry::default();
        let mut failures = Attempts::default();
        loop {
            events.connecting(retry.fresh);
            match self.handshake(auth_link, tokens, retry.fresh).await {
                Ok(socket) => {
                    failures = Attempts::default();
                    events.state(LinkState::Connected);
                    events.connected();
                    let close = tokio::select! {
                        close = receive(socket, intake) => close,
                        () = device.connected(outbox) => Close::LocalReportEnded,
                    };
                    let code = close.code();
                    let ended = retry.closed(code);
                    events.closed(code, close.reason(), ended.is_none());
                    if let Some(ended) = ended {
                        return ended;
                    }
                    if code == Some(CLOSE_CYCLE) {
                        continue;
                    }
                }
                Err(refused) => {
                    let retrying = refused.stop.is_none();
                    if let Some(attempt) = failures.failed(refused.reason) {
                        events.failed(Failure {
                            reason: refused.reason,
                            http_status: refused.http_status,
                            attempt,
                            retry: retrying,
                        });
                    }
                    if let Some(ended) = refused.stop {
                        return ended;
                    }
                    // A token that never arrived is still owed fresh, if it was.
                    retry.fresh &= refused.token;
                }
            }
            events.state(LinkState::Connecting);
            tokio::time::sleep(retry.pause()).await;
        }
    }
}

/// Answer queued frames and the device's own jobs, a bounded number at once.
/// Every command shares one lease that ends when serving does.
async fn respond<'a>(
    mut frames: mpsc::Receiver<Frame>,
    routes: &'a Routes<'a>,
    device: &'a dyn Device,
    outbox: &'a Outbox<'a>,
) {
    let (_generation, lease) = watch::channel(());
    let mut jobs = device.jobs(outbox);
    let mut raising = true;
    let mut receipts = Receipts::default();
    let mut replies: FuturesUnordered<Job<'a>> = FuturesUnordered::new();
    loop {
        tokio::select! {
            _ = replies.next(), if !replies.is_empty() => {}
            job = jobs.next(), if raising && replies.len() < IN_FLIGHT_REPLIES => match job {
                Some(job) => replies.push(job),
                None => raising = false,
            },
            frame = frames.recv(), if replies.len() < IN_FLIGHT_REPLIES => {
                let Some(frame) = frame else { return };
                let deadline = frame.received + REPLY_WINDOW;
                if let Some((handler, command)) = receipts.accept(routes, &frame.text, frame.received, deadline, &lease) {
                    replies.push(CommandHandler::handle(handler, command, outbox));
                }
            }
        }
    }
}

/// Why a gateway upgrade did not open; `stop` ends the link, `None` retries.
struct Refused {
    stop: Option<Ended>,
    reason: &'static str,
    http_status: Option<u16>,
    /// The bearer token could not be had, so no upgrade was sent.
    token: bool,
}

/// What one gateway message asks of the socket.
enum Inbound {
    Next,
    /// A protocol ping was read: flush the queued pong.
    Flush,
    Ping,
    Closed(Close),
}

/// Queue command frames and send keepalives until the socket ends.
/// Preserve the source of closure even when there is no close code.
async fn receive(socket: Socket, intake: &mpsc::Sender<Frame>) -> Close {
    let (mut sink, mut stream) = socket.split();
    let mut keepalive = interval_at(Instant::now() + KEEPALIVE, KEEPALIVE);
    keepalive.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        let inbound = tokio::select! {
            message = stream.next() => inbound(message, intake),
            _ = keepalive.tick() => Inbound::Ping,
        };
        let sent = match inbound {
            Inbound::Closed(close) => {
                let _ = sink.flush().await;
                return close;
            }
            Inbound::Ping => sink.send(Message::text(PING)).await,
            Inbound::Flush => sink.flush().await,
            Inbound::Next => Ok(()),
        };
        if sent.is_err() {
            return Close::TransportEnded;
        }
    }
}

/// Queue a command frame; the gateway's `pong` is never one.
fn inbound(
    message: Option<Result<Message, tokio_tungstenite::tungstenite::Error>>,
    intake: &mpsc::Sender<Frame>,
) -> Inbound {
    match message {
        Some(Ok(Message::Close(frame))) => Inbound::Closed(Close::Peer(frame.map(|frame| u16::from(frame.code)))),
        Some(Ok(Message::Ping(_))) => Inbound::Flush,
        Some(Ok(Message::Text(text))) => {
            if !keepalive_reply(&text) {
                let _ = intake.try_send(Frame {
                    text,
                    received: Instant::now(),
                });
            }
            Inbound::Next
        }
        Some(Ok(_)) => Inbound::Next,
        Some(Err(_)) | None => Inbound::Closed(Close::TransportEnded),
    }
}

fn keepalive_reply(text: &str) -> bool {
    text == PONG
}

/// Reconnect policy across gateway closes.
struct Retry {
    delay: Duration,
    refusals: u32,
    fresh: bool,
}

impl Default for Retry {
    fn default() -> Self {
        Self {
            delay: Duration::from_secs(1),
            refusals: 0,
            fresh: false,
        }
    }
}

impl Retry {
    /// Account for one close. 4000 reconnects at once (the token refreshes
    /// only when near expiry); 4401 retries with a fresh token up to three
    /// times; 4403 stops after one refreshed retry; 4503 backs off and keeps
    /// the token; 4409 gives up.
    fn closed(&mut self, close: Option<u16>) -> Option<Ended> {
        match close {
            Some(CLOSE_REPLACED) => return Some(Ended::Unavailable),
            Some(code @ (CLOSE_UNAUTHORIZED | CLOSE_FORBIDDEN)) => {
                self.refusals += 1;
                let limit = if code == CLOSE_FORBIDDEN {
                    FORBIDDEN_REFUSALS
                } else {
                    REFUSALS
                };
                if self.refusals >= limit {
                    return Some(Ended::Unavailable);
                }
                self.fresh = true;
                return None;
            }
            Some(CLOSE_RETRY) => {
                self.fresh = false;
                return None;
            }
            _ => self.fresh = false,
        }
        self.refusals = 0;
        self.delay = Duration::from_secs(1);
        None
    }

    /// The next pause: 1 s doubling to 60 s, plus up to 250 ms of jitter.
    fn pause(&mut self) -> Duration {
        let source = new_request_id().unwrap_or_default();
        let jitter = source
            .bytes()
            .fold(0_u64, |hash, byte| hash.wrapping_mul(31).wrapping_add(u64::from(byte)))
            % 251;
        let pause = self
            .delay
            .saturating_add(Duration::from_millis(jitter))
            .min(Duration::from_secs(60));
        self.delay = self.delay.saturating_mul(2).min(Duration::from_secs(60));
        pause
    }
}

/// A token the issuer never answered for is retried with the link's backoff;
/// the grant owner keeps the grant. Any other grant failure ends the link:
/// relink, or unavailable.
fn token_stop(error: &AuthError) -> Option<Ended> {
    match error {
        AuthError::Transport => None,
        AuthError::RelinkRequired => Some(Ended::Relink),
        _ => Some(Ended::Unavailable),
    }
}

/// A fixed reason for a grant or storage failure, for traces.
#[must_use]
pub fn auth_reason(error: &AuthError) -> &'static str {
    match error {
        AuthError::RelinkRequired => "relink_required",
        AuthError::Transport => "token_transport",
        AuthError::Protocol => "token_protocol",
        AuthError::Storage => "storage",
        AuthError::Discovery => "discovery",
        AuthError::RegistrationUnavailable | AuthError::RegistrationRefused => "registration",
        AuthError::AccessDenied | AuthError::Expired => "link",
    }
}

fn addressed(prefix: &str, identity: &str) -> String {
    let mut url = String::from(prefix);
    for byte in identity.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'~') {
            url.push(char::from(byte));
        } else {
            let _ = write!(url, "%{byte:02X}");
        }
    }
    url
}

#[cfg(test)]
#[path = "gateway/policy_tests.rs"]
mod tests;
