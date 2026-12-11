//! The uplink: each message is one `POST /messages` with its own
//! `Idempotency-Key`, retried unchanged until answered or its deadline.
use super::{Gateway, REQUEST_TIMEOUT};
use crate::new_request_id;
use portos_auth::EndpointTokenSource;
use reqwest::StatusCode;
use std::time::Duration;
use tokio::time::{Instant, sleep_until};

const MAX_MESSAGE: usize = 8 * 1024 * 1024;
const RETRY_PAUSE: Duration = Duration::from_millis(250);

/// Posts uplink messages for one grant.
pub struct Outbox<'a> {
    pub(super) gateway: &'a Gateway,
    pub(super) tokens: &'a dyn EndpointTokenSource,
}

/// How one uplink message ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// Port OS accepted it (2xx), or it cannot be sent at all.
    Answered,
    /// Port OS answered 404: for state, no route for this device yet, so send it
    /// again once one appears; for a reply, no command is waiting for it.
    Unrouted,
    /// Port OS refused it with another non-5xx status, such as 400 for a body
    /// it does not accept: sending it unchanged again will not help.
    Refused { status: u16 },
    /// The deadline passed first.
    Expired,
}

impl Outbox<'_> {
    /// Returns false when the deadline prevents this message's delivery or next retry.
    pub async fn send(&self, body: Option<Vec<u8>>, deadline: Instant) -> bool {
        self.deliver(body, deadline).await != Delivery::Expired
    }

    /// Post one message, retrying unanswered requests and server errors until
    /// the deadline. `None`, or a body over 8 MiB, is not sent.
    pub async fn deliver(&self, body: Option<Vec<u8>>, deadline: Instant) -> Delivery {
        self.deliver_explained(body, deadline).await.0
    }

    /// [`Self::deliver`], also returning the response body of a
    /// [`Delivery::Refused`] (lossy UTF-8, at most [`MAX_REFUSAL`] bytes) so
    /// the caller can say why. Port OS error bodies may name the caller's own
    /// ids: keep only what the caller needs, never log the body whole.
    pub async fn deliver_explained(&self, body: Option<Vec<u8>>, deadline: Instant) -> (Delivery, Option<String>) {
        let Some(body) = body.filter(|bytes| bytes.len() <= MAX_MESSAGE) else {
            return (Delivery::Answered, None);
        };
        let Ok(key) = new_request_id() else {
            return (Delivery::Answered, None);
        };
        while Instant::now() < deadline {
            // `Err` retries; `Ok(None)` stops without an answer.
            let attempt = async {
                let Ok(token) = self.tokens.access_token().await else {
                    return Ok(None);
                };
                let request = self
                    .gateway
                    .http
                    .post(self.gateway.messages.clone())
                    .bearer_auth(token.expose())
                    .header("Idempotency-Key", &key)
                    .header("Content-Type", "application/json")
                    .body(body.clone());
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Ok(None);
                }
                match request.timeout(remaining.min(REQUEST_TIMEOUT)).send().await {
                    Ok(reply) if !reply.status().is_server_error() => {
                        let status = reply.status();
                        let refused = !status.is_success() && status != StatusCode::NOT_FOUND;
                        let reason = if refused { refusal(reply).await } else { None };
                        Ok(Some((status, reason)))
                    }
                    _ => Err(()),
                }
            };
            let answer = tokio::select! {
                biased;
                () = sleep_until(deadline) => return (Delivery::Expired, None),
                answer = attempt => answer,
            };
            if let Ok(status) = answer {
                return match status {
                    _ if Instant::now() >= deadline => (Delivery::Expired, None),
                    Some((StatusCode::NOT_FOUND, _)) => (Delivery::Unrouted, None),
                    Some((status, reason)) if !status.is_success() => (
                        Delivery::Refused {
                            status: status.as_u16(),
                        },
                        reason,
                    ),
                    _ => (Delivery::Answered, None),
                };
            }
            let retry = Instant::now() + RETRY_PAUSE;
            if retry >= deadline {
                return (Delivery::Expired, None);
            }
            sleep_until(retry).await;
        }
        (Delivery::Expired, None)
    }
}

/// The most of a refusal's body [`Outbox::deliver_explained`] returns.
pub const MAX_REFUSAL: usize = 4 * 1024;

/// A refusal's body, read in chunks and cut at [`MAX_REFUSAL`] bytes.
async fn refusal(mut reply: reqwest::Response) -> Option<String> {
    let mut body = Vec::new();
    while body.len() < MAX_REFUSAL {
        match reply.chunk().await {
            Ok(Some(chunk)) => body.extend_from_slice(&chunk),
            _ => break,
        }
    }
    body.truncate(MAX_REFUSAL);
    (!body.is_empty()).then(|| String::from_utf8_lossy(&body).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pairing::support::drive;
    use portos_auth::{TokenFuture, mock::Mock};
    use portos_types::Secret;

    struct Fixed;

    impl EndpointTokenSource for Fixed {
        fn access_token(&self) -> TokenFuture<'_> {
            Box::pin(async { Ok(Secret::new("synthetic-access".to_owned())) })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_message_is_neither_answered_nor_unrouted() {
        let mock = Mock::bind().await.unwrap();
        let gateway = Gateway::new("ws://127.0.0.1:9/{authLinkId}", &mock.base, true, None).unwrap();
        let outbox = gateway.outbox(&Fixed);
        for (status, delivery) in [
            (202, Delivery::Answered),
            (404, Delivery::Unrouted),
            (400, Delivery::Refused { status: 400 }),
            (409, Delivery::Refused { status: 409 }),
        ] {
            mock.fault("/messages", status, serde_json::json!({}));
            let deadline = Instant::now() + Duration::from_secs(10);
            assert_eq!(drive(outbox.deliver(Some(b"{}".to_vec()), deadline)).await, delivery);
        }
        assert_eq!(mock.count("/messages"), 4, "a refusal is not retried");
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_refusal_returns_its_body_cut_to_the_bound() {
        let mock = Mock::bind().await.unwrap();
        let gateway = Gateway::new("ws://127.0.0.1:9/{authLinkId}", &mock.base, true, None).unwrap();
        let outbox = gateway.outbox(&Fixed);
        let deadline = || Instant::now() + Duration::from_secs(10);
        let refusal = serde_json::json!({"code":"BAD_REQUEST","errors":[{"code":"UNKNOWN_INTERFACE"}]});
        mock.fault("/messages", 400, refusal.clone());
        let (delivery, body) = drive(outbox.deliver_explained(Some(b"{}".to_vec()), deadline())).await;
        assert_eq!(delivery, Delivery::Refused { status: 400 });
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body.unwrap()).unwrap(),
            refusal
        );
        mock.fault(
            "/messages",
            400,
            serde_json::json!({"message": "x".repeat(2 * MAX_REFUSAL)}),
        );
        let (_, body) = drive(outbox.deliver_explained(Some(b"{}".to_vec()), deadline())).await;
        assert_eq!(body.unwrap().len(), MAX_REFUSAL);
        for status in [202, 404] {
            mock.fault("/messages", status, serde_json::json!({"code":"ignored"}));
            let (_, body) = drive(outbox.deliver_explained(Some(b"{}".to_vec()), deadline())).await;
            assert_eq!(body, None, "{status}");
        }
    }
}
