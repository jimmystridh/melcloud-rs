//! Async access to Mitsubishi Electric's classic MELCloud service.
//!
//! Reuse a [Client] across tasks. [Device] handles share state, rate limits and
//! write queues, including across repeated calls to [Client::devices].
//!
//! ```no_run
//! use melcloud::{Client, Equipment};
//!
//! # async fn read() -> Result<(), Box<dyn std::error::Error>> {
//! let client = Client::login(
//!     &std::env::var("MELCLOUD_USERNAME")?,
//!     &std::env::var("MELCLOUD_PASSWORD")?,
//! ).await?;
//! for device in client.devices().await? {
//!     let status = device.status().await?;
//!     if let Equipment::AirToAir(pump) = status.equipment {
//!         println!("{}: {:?} → {:?}", device.name(), pump.room, pump.target);
//!     }
//! }
//! # Ok(()) }
//! ```
//!
//! [Device::set] sends real commands. Use [Device::preview] for validation
//! without changing settings. [Device::units] and [Device::energy] are separate
//! reads so polling temperature never requires a working energy meter.

mod client;
mod command;
mod model;
#[cfg(test)]
mod tests;

pub use client::{Client, Device, Options};
pub use command::{Change, ZoneChange};
pub use model::*;

use std::sync::Arc;

/// Errors omit response bodies, credentials and request URLs.
#[derive(Clone, Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("MELCloud authentication failed or the session expired")]
    Authentication,
    #[error("MELCloud returned HTTP {0}")]
    Http(u16),
    #[error("MELCloud transport error: {0}")]
    Transport(#[source] Arc<reqwest::Error>),
    #[error("invalid MELCloud response: {0}")]
    Response(&'static str),
    #[error("invalid command: {0}")]
    Invalid(&'static str),
    #[error("device is no longer available")]
    Unavailable,
    #[error("write worker stopped before returning a result")]
    Interrupted,
}

impl From<reqwest::Error> for Error {
    fn from(error: reqwest::Error) -> Self {
        Self::Transport(Arc::new(error.without_url()))
    }
}

pub type Result<T> = std::result::Result<T, Error>;
