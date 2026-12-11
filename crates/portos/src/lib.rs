//! Port OS REST client for Rust.
//!
//! - [`generated`]: models, one method per operation (grouped as `client.<group>().<operation>(..)`),
//!   capability message builders and error constants, all generated from the Port OS contract.
//! - A hand-written runtime: [`Client`] with retries and `Retry-After`, [`auth`] (static
//!   token, callback, refresh-token grant, `portos-auth` with the `auth` feature), typed
//!   [`ApiError`], [`Pages`] for paginated operations, and the User-Agent
//!   `portos-rust/<version> contract/<contract version>`.
//! - Wrappers for the common tasks on [`Client`]: [`Client::query_endpoints`],
//!   [`Client::control`], [`Client::read_attribute`] and the subscription helpers.
//!
//! ```no_run
//! # async fn run() -> Result<(), portos::Error> {
//! use portos::capabilities::power;
//!
//! let client = portos::Client::with_token(std::env::var("PORTOS_ACCESS_TOKEN").unwrap_or_default())?;
//! let lamps = client.find_endpoints_by_name("Floor lamp").await?;
//! if let Some(lamp) = lamps.first() {
//!     client.control(portos::Target::endpoint(&lamp.id), &power::turn_off()).await?;
//! }
//! # Ok(())
//! # }
//! ```
pub mod auth;
mod capability;
mod client;
mod error;
pub mod generated;
mod pagination;
pub mod retry;
mod runtime;
#[cfg(test)]
mod test_support;
pub mod transport;
mod wrappers;

pub use capability::{Attribute, CapabilityMessage, UnionVariant};
pub use client::{Client, ClientBuilder, Tagged, user_agent};
pub use error::{ApiError, Error};
pub use generated::{
    API_VERSION, CONTRACT_VERSION, DEFAULT_BASE_URL, SPEC_HASH, capabilities, errors, models, operations, params,
};
pub use pagination::{Page, Pages};
pub use runtime::new_idempotency_key;
pub use wrappers::{Target, attribute_of, is_final, name_query, quoted};
