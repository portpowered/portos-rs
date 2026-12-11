//! The capability interfaces a route declares: one `{name, version,
//! configuration?}` per interface it answers, `name` being the canonical
//! namespace. They travel in the route declaration, never in a state report.
//!
//! An interface's configuration is the device's own type: each plugin
//! contract decides which interfaces it configures and how, so
//! [`RouteInterface`] is generic over it and [`interfaces_within_bounds`]
//! asks each configuration for its own bounds.

use super::{CAPABILITY_PREFIX, VERSION};
use serde::Serialize;

/// The snapshot interface (`get-snapshot`).
pub const SNAPSHOT: &str = "snapshot";
/// The speaker interface (`set-volume`, `adjust-volume`, `set-mute`).
pub const SPEAKER: &str = "speaker";
/// The assistant-session interface (`start-session`, `end-session`).
pub const ASSISTANT_SESSION: &str = "assistant-session";
/// The reminders-provider interface ([`super::reminders`]).
pub const REMINDERS_PROVIDER: &str = "reminders-provider";
/// The connectivity interface: declared, with no messages.
pub const CONNECTIVITY: &str = "connectivity";

/// One interface the route answers, with its configuration `C` if it has one.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RouteInterface<C> {
    pub name: String,
    pub version: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub configuration: Option<C>,
}

impl<C> RouteInterface<C> {
    /// `interface` (its short name, such as [`SNAPSHOT`]) at version 1.0.
    #[must_use]
    pub fn new(interface: &str, configuration: Option<C>) -> Self {
        Self {
            name: format!("{CAPABILITY_PREFIX}{interface}"),
            version: VERSION,
            configuration,
        }
    }
}

/// An interface configuration that knows the bounds Port OS holds it to.
pub trait InterfaceConfiguration {
    /// Whether Port OS would accept this configuration.
    fn within_bounds(&self) -> bool;
}

/// Each interface once, each configuration inside its own bounds.
#[must_use]
pub fn interfaces_within_bounds<C: InterfaceConfiguration>(interfaces: &[RouteInterface<C>]) -> bool {
    let mut names: Vec<_> = interfaces.iter().map(|interface| &interface.name).collect();
    names.sort_unstable();
    names.dedup();
    names.len() == interfaces.len()
        && interfaces.iter().all(|interface| {
            interface
                .configuration
                .as_ref()
                .is_none_or(InterfaceConfiguration::within_bounds)
        })
}
