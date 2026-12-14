//! SHA-256 whose state can be saved at a 64-byte boundary and restored in another run, so an interrupted
//! file resumes from its last piece instead of from byte 0. The saved form is the Python client's 40 bytes,
//! `struct.pack(">Q8I", bits, *words)`: the bit count, then the eight chaining words, all big-endian. Only
//! whole blocks are ever saved, so no partial-block buffer is part of the format.

use sha2::block_api::compress256;

const INITIAL: [u32; 8] = [
    0x6A09E667, 0xBB67AE85, 0x3C6EF372, 0xA54FF53A, 0x510E527F, 0x9B05688C, 0x1F83D9AB, 0x5BE0CD19,
];
/// Bytes in a saved state.
pub const STATE_BYTES: usize = 40;

#[derive(Clone)]
pub struct ResumableSha256 {
    words: [u32; 8],
    /// Bytes hashed, the buffered tail included.
    size: u64,
    buf: [u8; 64],
    buffered: usize,
}

impl Default for ResumableSha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl ResumableSha256 {
    pub fn new() -> Self {
        ResumableSha256 {
            words: INITIAL,
            size: 0,
            buf: [0; 64],
            buffered: 0,
        }
    }

    fn compress(&mut self, block: &[u8]) {
        let mut b = [0u8; 64];
        b.copy_from_slice(block);
        compress256(&mut self.words, std::slice::from_ref(&b));
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.size += data.len() as u64;
        if self.buffered > 0 {
            let take = data.len().min(64 - self.buffered);
            self.buf[self.buffered..self.buffered + take].copy_from_slice(&data[..take]);
            self.buffered += take;
            data = &data[take..];
            if self.buffered < 64 {
                return;
            }
            let block = self.buf;
            self.compress(&block);
            self.buffered = 0;
        }
        let (blocks, rest) = data.as_chunks::<64>();
        compress256(&mut self.words, blocks);
        self.buf[..rest.len()].copy_from_slice(rest);
        self.buffered = rest.len();
    }

    /// The digest of everything so far, as lowercase hex. The state is not consumed.
    pub fn hexdigest(&self) -> String {
        let mut h = self.clone();
        let bits = self.size.wrapping_mul(8);
        let mut tail = vec![0x80u8];
        let pad = (64 + 56 - (self.buffered + 1) % 64) % 64;
        tail.resize(1 + pad, 0);
        tail.extend_from_slice(&bits.to_be_bytes());
        // Only the padding: the length was already counted.
        let size = h.size;
        h.update(&tail);
        h.size = size;
        h.words.iter().map(|w| format!("{w:08x}")).collect()
    }

    /// The saved state. Only at a 64-byte boundary: a partial block is never part of the format.
    pub fn checkpoint(&self) -> Result<[u8; STATE_BYTES], String> {
        if self.buffered != 0 {
            return Err("SHA-256 checkpoint requires a 64-byte boundary".into());
        }
        let mut out = [0u8; STATE_BYTES];
        out[..8].copy_from_slice(&self.size.wrapping_mul(8).to_be_bytes());
        for (i, w) in self.words.iter().enumerate() {
            out[8 + i * 4..12 + i * 4].copy_from_slice(&w.to_be_bytes());
        }
        Ok(out)
    }

    /// A hash restored from `checkpoint()`, which must say it has seen exactly `expected_size` bytes.
    pub fn restore(state: &[u8], expected_size: u64) -> Result<Self, String> {
        if state.len() != STATE_BYTES || !expected_size.is_multiple_of(64) {
            return Err("invalid SHA-256 checkpoint".into());
        }
        let mut bits = [0u8; 8];
        bits.copy_from_slice(&state[..8]);
        if expected_size.checked_mul(8) != Some(u64::from_be_bytes(bits)) {
            return Err("SHA-256 checkpoint length does not match source offset".into());
        }
        let mut words = [0u32; 8];
        for (i, w) in words.iter_mut().enumerate() {
            let mut b = [0u8; 4];
            b.copy_from_slice(&state[8 + i * 4..12 + i * 4]);
            *w = u32::from_be_bytes(b);
        }
        Ok(ResumableSha256 {
            words,
            size: expected_size,
            buf: [0; 64],
            buffered: 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn matches_sha256_for_every_tail_length() {
        let data: Vec<u8> = (0..1000u32).map(|i| (i * 7 + 3) as u8).collect();
        for n in [0, 1, 55, 56, 63, 64, 65, 119, 120, 128, 999, 1000] {
            let mut h = ResumableSha256::new();
            // Uneven updates exercise the buffer.
            for part in data[..n].chunks(13) {
                h.update(part);
            }
            assert_eq!(
                h.hexdigest(),
                hex::encode(Sha256::digest(&data[..n])),
                "{n}"
            );
        }
    }

    #[test]
    fn checkpoint_round_trips_and_continues() {
        let data = vec![b'x'; 640 + 17];
        let mut h = ResumableSha256::new();
        h.update(&data[..640]);
        let saved = h.checkpoint().expect("boundary");
        let mut back = ResumableSha256::restore(&saved, 640).expect("restore");
        back.update(&data[640..]);
        assert_eq!(back.hexdigest(), hex::encode(Sha256::digest(&data)));
        assert!(ResumableSha256::restore(&saved, 576).is_err());
        assert!(ResumableSha256::restore(&saved[..39], 640).is_err());
        h.update(b"a");
        assert!(h.checkpoint().is_err());
    }

    #[test]
    fn layout_is_pythons_q8i() {
        // struct.pack(">Q8I", 512, *words) after one block of b"a" * 64, words from a pure-Python
        // SHA-256 compression of that block.
        let mut h = ResumableSha256::new();
        h.update(&[b'a'; 64]);
        let saved = h.checkpoint().expect("boundary");
        assert_eq!(&saved[..8], &512u64.to_be_bytes());
        assert_eq!(hex::encode(saved), PY_VECTOR);
        let fresh = ResumableSha256::new().checkpoint().expect("boundary");
        assert_eq!(&fresh[..8], &[0; 8]);
        assert_eq!(&fresh[8..12], &0x6A09E667u32.to_be_bytes());
    }

    const PY_VECTOR: &str =
        "0000000000000200df5bb81ce81e0626fb45a8944fd40f31b25e6816d6d499c1ab90492900635e66";
}
