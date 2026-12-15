//! BEP 44 mutable items: where one is stored and what its signature covers.

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use sha1::{Digest, Sha1};

/// BEP 44's limit on the bencoded value.
pub const MAX_VALUE: usize = 1000;
/// BEP 44's limit on the salt.
pub const MAX_SALT: usize = 64;

/// sha1(public key || salt): the DHT id a salted mutable item is stored under.
pub fn target(public_key: &[u8; 32], salt: &[u8]) -> [u8; 20] {
    let mut h = Sha1::new();
    h.update(public_key);
    h.update(salt);
    h.finalize().into()
}

/// The bytes a mutable item's signature covers: the salt (when there is one), seq and the bencoded value,
/// written as bencoded key/value pairs without the surrounding dict.
pub fn signed_buffer(salt: &[u8], seq: i64, value: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(value.len() + salt.len() + 32);
    if !salt.is_empty() {
        out.extend_from_slice(format!("4:salt{}:", salt.len()).as_bytes());
        out.extend_from_slice(salt);
    }
    out.extend_from_slice(format!("3:seqi{seq}e1:v").as_bytes());
    out.extend_from_slice(value);
    out
}

/// Sign `value` (already bencoded) for seq under the key's salted target.
pub fn sign(key: &SigningKey, salt: &[u8], seq: i64, value: &[u8]) -> [u8; 64] {
    key.sign(&signed_buffer(salt, seq, value)).to_bytes()
}

/// True when sig is the public key's signature over (salt, seq, value). Strict verification refuses
/// malleable and small-order forms, which an honest signer never produces.
pub fn verify(public_key: &[u8; 32], salt: &[u8], seq: i64, value: &[u8], sig: &[u8]) -> bool {
    let (Ok(vk), Ok(sig)) = (
        VerifyingKey::from_bytes(public_key),
        <[u8; 64]>::try_from(sig).map(|b| Signature::from_bytes(&b)),
    ) else {
        return false;
    };
    seq >= 0
        && salt.len() <= MAX_SALT
        && value.len() <= MAX_VALUE
        && vk
            .verify_strict(&signed_buffer(salt, seq, value), &sig)
            .is_ok()
}
