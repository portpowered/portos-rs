//! A Port OS device endpoint: pair this device as a plugin route, hold the
//! gateway link for its auth link, route each command frame to the handler of
//! the route it addresses, and post replies and state through `/messages`.
//!
//! The crate knows the Port OS wire, not the device: a device implements
//! [`Device`] for what runs while connected and one [`CommandHandler`] per
//! route, and observes the link through [`LinkEvents`].

mod attempts;
mod commands;
mod gateway;
mod pairing;

pub use attempts::Attempts;
pub use commands::{Command, CommandHandler, Receipts, Routes};
pub use gateway::{
    CLOSE_CYCLE, CLOSE_FORBIDDEN, CLOSE_REPLACED, CLOSE_RETRY, CLOSE_UNAUTHORIZED, Delivery, Device, Ended, Failure,
    Gateway, Job, Jobs, KEEPALIVE, LinkEvents, LinkState, MAX_REFUSAL, Outbox, PATH_MARKER, REPLY_WINDOW,
    REQUEST_TIMEOUT, auth_reason,
};
pub use pairing::{
    EndpointExchange, EndpointInstall, EndpointInstallExchange, EndpointRegistration, ExchangeError, RouteScan,
    Unanswered, new_request_id,
};
