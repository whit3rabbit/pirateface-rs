//! `pf keep`: a pointer to a model's torrent on the DHT (BEP 44 mutable item), found by its repo id
//! alone.
//!
//! The key is derived from the repo id, so anyone who knows the id can read the pointer, and anyone can
//! write it. The pointer only says where to look: the torrent client checks every piece against the
//! infohash it names. Nothing is added to a torrent client or downloaded. `resolve` asks Pirate Face
//! first for the witness record it holds for the id; `publish` does not.

pub mod key;
pub mod publish;
pub mod pyjson;
pub mod record;
pub mod resolve;
pub mod show;
pub mod witness;

/// How long `resolve` waits for the DHT.
pub const RESOLVE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
