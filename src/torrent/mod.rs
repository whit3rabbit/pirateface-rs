//! Torrent metainfo and magnet handling.

pub mod hybrid;
pub mod magnet;
pub mod meta;

pub use magnet::{Magnet, Target};
pub use meta::{TorrentFile, TorrentMeta};
