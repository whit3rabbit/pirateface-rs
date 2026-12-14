//! Download Hugging Face models over BitTorrent from [Pirate Face](https://pirateface.co) seeders, checked
//! against Hugging Face's fingerprints, with Hugging Face as the fallback.
//!
//! Unofficial: a community port of the Python `pirateface_cli`, not made or supported by the Pirate
//! Face project.

// Lets the CLI module use the same `pirateface::` paths an outside crate would.
extern crate self as pirateface;

pub mod account;
pub mod api;
pub mod bencode;
#[cfg(feature = "blocking")]
pub mod blocking;
pub mod clients;
pub mod config;
pub mod dedupe;
pub mod dht;
pub mod download;
pub mod error;
#[cfg(feature = "torrent")]
pub mod fleet;
pub mod hf;
pub mod index;
pub mod keep;
pub mod net;
pub mod origin;
pub mod prompt;
pub mod restore;
pub mod seed;
#[cfg(feature = "torrent")]
pub mod swarm;
pub mod torrent;
pub mod util;
pub mod work;

pub use config::Config;
pub use error::{Error, Result};

#[cfg(feature = "cli")]
#[doc(hidden)]
pub mod cli;
