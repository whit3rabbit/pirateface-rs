//! BEP 52 merkle trees over 16 KiB block hashes.

use sha2::{Digest, Sha256};

pub const BLOCK: usize = 16384;
pub type Hash = [u8; 32];
pub const ZERO: Hash = [0; 32];

fn pair(a: &Hash, b: &Hash) -> Hash {
    let mut h = Sha256::new();
    h.update(a);
    h.update(b);
    h.finalize().into()
}

/// Root over `layer` padded with `pad` to `width` leaves (a power of two, at least `layer.len()`).
pub fn merkle_width(layer: &[Hash], pad: Hash, width: usize) -> Hash {
    let target = width.max(layer.len()).max(1).next_power_of_two();
    let mut level: Vec<Hash> = layer.to_vec();
    level.resize(target, pad);
    while level.len() > 1 {
        level = level.chunks(2).map(|c| pair(&c[0], &c[1])).collect();
    }
    level[0]
}

/// Root over `layer` padded with `pad` to the next power of two.
pub fn merkle(layer: &[Hash], pad: Hash) -> Hash {
    merkle_width(layer, pad, layer.len().next_power_of_two())
}

/// The root of a piece made only of zero leaves: what pads a file's piece layer to a power of two.
pub fn piece_pad(per_piece: usize) -> Hash {
    let mut h = ZERO;
    let mut n = 1usize;
    while n < per_piece {
        h = pair(&h, &h);
        match n.checked_mul(2) {
            Some(next) => n = next,
            None => break,
        }
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn piece_pad_matches_a_tree_of_zero_leaves() {
        for per_piece in [1, 2, 16, 64] {
            assert_eq!(piece_pad(per_piece), merkle(&vec![ZERO; per_piece], ZERO));
        }
    }
}
