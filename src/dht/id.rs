//! Node ids, transaction ids and XOR distance.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Unpredictable bytes without a new dependency: std's per-process SipHash keys come from the OS.
/// Node and transaction ids need to be hard to guess (so an off-path host can't answer for a node we
/// asked), not secret; nothing signed or keyed depends on them.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut out = [0u8; N];
    for chunk in out.chunks_mut(8) {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
        h.write_u128(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
        );
        let bytes = h.finish().to_le_bytes();
        chunk.copy_from_slice(&bytes[..chunk.len()]);
    }
    out
}

/// XOR distance between two ids; compares bytewise like a 160-bit integer.
pub fn distance(a: &[u8; 20], b: &[u8; 20]) -> [u8; 20] {
    let mut d = [0u8; 20];
    for (i, x) in d.iter_mut().enumerate() {
        *x = a[i] ^ b[i];
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_differs() {
        assert_ne!(random_bytes::<20>(), random_bytes::<20>());
    }

    #[test]
    fn xor() {
        let a = [0xffu8; 20];
        let mut b = [0xffu8; 20];
        b[19] = 0xfe;
        let d = distance(&a, &b);
        assert_eq!(d[19], 1);
        assert!(d[..19].iter().all(|x| *x == 0));
    }
}
