//! Pure Port OS device vocabulary shared by every Port OS client.
//!
//! No transport, storage or execution policy lives here: only the values that
//! cross the wire between a device and Port OS, the [`secret::Secret`] wrapper
//! that keeps credentials out of `Debug` output, the [`clock::Clock`] seam, and
//! the [`reducer::Reducer`] contract that Port OS's pure reducers share.
pub mod clock;
pub mod endpoint;
pub mod reducer;
pub mod secret;

pub use clock::{Clock, Now, PausedClock, SystemClock};
pub use reducer::{Broken, Reducer};
pub use secret::Secret;
