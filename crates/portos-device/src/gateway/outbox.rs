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
        let Some(body) = body.filter(|bytes| bytes.len() <= MAX_MESSAGE) else {
            return Delivery::Answered;
        };
        let Ok(key) = new_request_id() else {
            return Delivery::Answered;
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
                    Ok(reply) if !reply.status().is_server_error() => Ok(Some(reply.status())),
                    _ => Err(()),
                }
            };
            let answer = tokio::select! {
                biased;
                () = sleep_until(deadline) => return Delivery::Expired,
                answer = attempt => answer,
            };
            if let Ok(status) = answer {
                return match status {
                    _ if Instant::now() >= deadline => Delivery::Expired,
                    Some(StatusCode::NOT_FOUND) => Delivery::Unrouted,
                    Some(status) if !status.is_success() => Delivery::Refused {
                        status: status.as_u16(),
                    },
                    _ => Delivery::Answered,
                };
            }
            let retry = Instant::now() + RETRY_PAUSE;
            if retry >= deadline {
                return Delivery::Expired;
            }
            sleep_until(retry).await;
        }
        Delivery::Expired
    }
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
}
