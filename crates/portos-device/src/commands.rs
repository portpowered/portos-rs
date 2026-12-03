//! Correlate gateway command frames before they reach a route's handler.
//!
//! A frame's `header.id` is the command id and its `context.deviceId` the
//! route it addresses. One link serves any number of routes; a frame for a
//! route the link does not serve, of another version, without an id or name,
//! already past its deadline, or repeating a recent command id is dropped.

use crate::{Job, Outbox};
use portos_types::endpoint::{Frame, FrameHeader, VERSION};
use serde_json::Value;
use std::collections::HashMap;
use tokio::{sync::watch, time::Instant};

/// Command ids remembered (until their reply deadline) to drop redeliveries.
const RECENT_COMMANDS: usize = 256;

/// One accepted command for one route.
pub struct Command {
    pub header: FrameHeader,
    pub body: Value,
    /// The route id (`context.deviceId`) the frame addressed.
    pub route: String,
    /// When the frame arrived.
    pub received: Instant,
    /// When a reply no longer reaches a waiting caller.
    pub deadline: Instant,
    /// Ends (its sender drops) when the link stops serving, so work a command
    /// started can end with it.
    pub lease: watch::Receiver<()>,
}

/// Answers the commands of one route. A handler usually prepares one report
/// and posts it through the [`Outbox`] before `command.deadline`.
pub trait CommandHandler: Send + Sync {
    fn handle<'a>(&'a self, command: Command, outbox: &'a Outbox<'a>) -> Job<'a>;
}

/// The routes one link serves, by route id.
#[derive(Default)]
pub struct Routes<'a>(HashMap<String, &'a dyn CommandHandler>);

impl<'a> Routes<'a> {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Serve `route` with `handler`, replacing any earlier handler for it.
    #[must_use]
    pub fn with(mut self, route: impl Into<String>, handler: &'a dyn CommandHandler) -> Self {
        self.0.insert(route.into(), handler);
        self
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn handler(&self, route: &str) -> Option<&'a dyn CommandHandler> {
        self.0.get(route).copied()
    }
}

/// Recent command ids, each kept until its reply deadline.
#[derive(Default)]
pub struct Receipts(HashMap<String, Instant>);

impl Receipts {
    /// Accept one frame addressed to a served route, once per command id.
    pub fn accept<'a>(
        &mut self,
        routes: &Routes<'a>,
        text: &str,
        received: Instant,
        deadline: Instant,
        lease: &watch::Receiver<()>,
    ) -> Option<(&'a dyn CommandHandler, Command)> {
        let Frame { header, body, context } = serde_json::from_str(text).ok()?;
        let handler = routes.handler(&context.device_id)?;
        if header.version != VERSION
            || header.id.trim().is_empty()
            || header.name.trim().is_empty()
            || Instant::now() >= deadline
        {
            return None;
        }
        self.0.retain(|_, expires| *expires > received);
        if self.0.len() >= RECENT_COMMANDS || self.0.contains_key(&header.id) {
            return None;
        }
        self.0.insert(header.id.clone(), deadline);
        let command = Command {
            header,
            body,
            route: context.device_id,
            received,
            deadline,
            lease: lease.clone(),
        };
        Some((handler, command))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Two handlers at distinct addresses.
    #[expect(dead_code, reason = "the field only keeps the handlers apart")]
    struct Named(&'static str);

    impl CommandHandler for Named {
        fn handle<'a>(&'a self, _: Command, _: &'a Outbox<'a>) -> Job<'a> {
            Box::pin(async {})
        }
    }

    fn frame(route: &str, id: &str, version: &str) -> String {
        serde_json::json!({
            "header": {"namespace": "port1/systems/zero/capability-interfaces/speaker", "name": "set-volume",
                "version": version, "id": id},
            "body": {"volume": 3},
            "context": {"deviceId": route}
        })
        .to_string()
    }

    #[tokio::test(start_paused = true)]
    async fn frames_reach_their_route_once_within_the_deadline() {
        let (first, second) = (Named("first"), Named("second"));
        let routes = Routes::new()
            .with("synthetic-route-1", &first)
            .with("synthetic-route-2", &second);
        assert_eq!(routes.len(), 2);
        let (_sender, lease) = watch::channel(());
        let mut receipts = Receipts::default();
        let now = Instant::now();
        let deadline = now + Duration::from_secs(10);
        let accept = |receipts: &mut Receipts, text: &str| receipts.accept(&routes, text, now, deadline, &lease);

        let (handler, command) = accept(&mut receipts, &frame("synthetic-route-2", "c1", VERSION)).unwrap();
        assert!(std::ptr::addr_eq(handler, &second as &dyn CommandHandler));
        assert_eq!(
            (command.route.as_str(), command.header.id.as_str()),
            ("synthetic-route-2", "c1")
        );
        assert_eq!(command.body, serde_json::json!({"volume": 3}));
        assert_eq!(command.deadline, deadline);
        assert!(
            accept(&mut receipts, &frame("synthetic-route-1", "c1", VERSION)).is_none(),
            "a repeat"
        );
        let (handler, _) = accept(&mut receipts, &frame("synthetic-route-1", "c2", VERSION)).unwrap();
        assert!(std::ptr::addr_eq(handler, &first as &dyn CommandHandler));
        for refused in [
            frame("synthetic-other", "c3", VERSION),
            frame("synthetic-route-1", " ", VERSION),
            frame("synthetic-route-1", "c4", "2.0"),
            "not json".into(),
        ] {
            assert!(accept(&mut receipts, &refused).is_none(), "{refused}");
        }
        tokio::time::advance(Duration::from_secs(10)).await;
        assert!(
            accept(&mut receipts, &frame("synthetic-route-1", "c5", VERSION)).is_none(),
            "past deadline"
        );
    }
}
