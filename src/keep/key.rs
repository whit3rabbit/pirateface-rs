//! The BEP 44 key of a repo id: everyone who knows the id derives the same keypair and target.

use ed25519_dalek::SigningKey;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::dht::item;
use crate::error::{Error, Result};
use crate::util::patterns::is_repo;

/// The BEP 44 salt: a new layout gets a new salt, so old readers never misread it.
pub const SALT: &[u8] = b"pf-keep/v1";
const KEY_INFO: &[u8] = b"pirateface/keep/v1";
const HF: &str = "https://huggingface.co/";

/// author/model as the key sees it: trimmed, Hugging Face URL prefix and slashes dropped, lowercased.
pub fn normalize(repo: &str) -> Result<String> {
    let mut r = repo.trim();
    if r.len() >= HF.len() && r.is_char_boundary(HF.len()) && r[..HF.len()].eq_ignore_ascii_case(HF)
    {
        r = &r[HF.len()..];
    }
    // Python's str.lower(): full Unicode lowercasing, so the same ids pass the pattern.
    let r = r.trim_matches('/').to_lowercase();
    if !is_repo(&r) {
        return Err(Error::Invalid(format!(
            "{repo} is not a repo id (author/model)"
        )));
    }
    Ok(r)
}

fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    // HMAC takes a key of any length; this cannot fail.
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).unwrap_or_else(|_| unreachable!());
    for p in parts {
        mac.update(p);
    }
    mac.finalize().into_bytes().into()
}

/// HKDF-SHA256 (RFC 5869, no salt, one block) of the normalized repo id: the same 32 bytes for everyone.
pub fn repo_seed(repo: &str) -> [u8; 32] {
    let prk = hmac(&[0u8; 32], &[repo.as_bytes()]);
    hmac(&prk, &[KEY_INFO, &[1]])
}

/// The Ed25519 key of a normalized repo id. Signing from the seed expands it the way libtorrent's
/// expanded secret key is built (SHA-512, clamped), so signatures match the Python client's.
pub fn signing_key(repo: &str) -> SigningKey {
    SigningKey::from_bytes(&repo_seed(repo))
}

/// The DHT target, hex: sha1(public key || salt).
pub fn target(public_key: &[u8; 32]) -> String {
    hex::encode(item::target(public_key, SALT))
}
