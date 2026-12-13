//! Download Hugging Face models over BitTorrent from [Pirate Face](https://pirateface.co) seeders, checked
//! against Hugging Face's fingerprints, with Hugging Face as the fallback.

// Lets the CLI module use the same `pirateface::` paths an outside crate would.
extern crate self as pirateface;

pub mod api;
pub mod bencode;
#[cfg(feature = "blocking")]
pub mod blocking;
pub mod config;
pub mod download;
pub mod error;
pub mod hf;
pub mod index;
pub mod net;
#[cfg(feature = "torrent")]
pub mod swarm;
pub mod torrent;
pub mod util;

pub use config::Config;
pub use error::{Error, Result};

#[cfg(feature = "cli")]
#[doc(hidden)]
pub mod cli;
