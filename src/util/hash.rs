//! File fingerprints: sha256 (LFS files, Pirate Face listings) and git blob sha1 (small HF files).

use std::fs::File;
use std::io::Read;
use std::path::Path;

use sha1::Sha1;
use sha2::{Digest, Sha256};

use crate::error::{IoContext, Result};

/// What a file must hash to. Hugging Face etags are one of these two shapes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fingerprint {
    Sha256(String),
    /// Git blob id: `sha1("blob <size>\0" + content)`.
    GitSha1(String),
}

impl Fingerprint {
    /// Parse an etag-like value (`W/"..."` and quotes stripped), lowercased. None if it is no digest.
    pub fn from_etag(etag: &str) -> Option<Self> {
        let hex = etag
            .trim()
            .trim_start_matches("W/")
            .trim_matches('"')
            .to_ascii_lowercase();
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        match hex.len() {
            64 => Some(Fingerprint::Sha256(hex)),
            40 => Some(Fingerprint::GitSha1(hex)),
            _ => None,
        }
    }

    pub fn hex(&self) -> &str {
        match self {
            Fingerprint::Sha256(h) | Fingerprint::GitSha1(h) => h,
        }
    }

    /// A streaming hasher for this fingerprint over a file of `size` bytes.
    pub fn hasher(&self, size: u64) -> Hasher {
        match self {
            Fingerprint::Sha256(_) => Hasher::Sha256(Sha256::new()),
            Fingerprint::GitSha1(_) => {
                let mut h = Sha1::new();
                h.update(format!("blob {size}\0").as_bytes());
                Hasher::Sha1(h)
            }
        }
    }
}

pub enum Hasher {
    Sha256(Sha256),
    Sha1(Sha1),
}

impl Hasher {
    pub fn update(&mut self, data: &[u8]) {
        match self {
            Hasher::Sha256(h) => h.update(data),
            Hasher::Sha1(h) => h.update(data),
        }
    }

    pub fn hex(self) -> String {
        match self {
            Hasher::Sha256(h) => hex::encode(h.finalize()),
            Hasher::Sha1(h) => hex::encode(h.finalize()),
        }
    }
}

/// sha256 hexdigest of a file, read in 1 MiB chunks.
pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = File::open(path).at(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).at(path)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// Check a file on disk against a fingerprint.
pub fn verify_file(path: &Path, fp: &Fingerprint) -> Result<bool> {
    let size = std::fs::metadata(path).at(path)?.len();
    let mut h = fp.hasher(size);
    let mut f = File::open(path).at(path)?;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).at(path)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.hex() == fp.hex())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etag_shapes() {
        let sha = "a".repeat(64);
        assert_eq!(
            Fingerprint::from_etag(&format!("W/\"{sha}\"")),
            Some(Fingerprint::Sha256(sha))
        );
        assert!(matches!(
            Fingerprint::from_etag(&"B".repeat(40)),
            Some(Fingerprint::GitSha1(_))
        ));
        assert_eq!(Fingerprint::from_etag("abc"), None);
        assert_eq!(Fingerprint::from_etag(&"z".repeat(64)), None);
    }

    #[test]
    fn git_blob_sha1_matches_git() {
        // `printf hello | git hash-object --stdin`
        let fp = Fingerprint::GitSha1("b6fc4c620b67d95f953a5c1c1230aaab5db5a1b0".into());
        let mut h = fp.hasher(5);
        h.update(b"hello");
        assert_eq!(h.hex(), fp.hex());
    }
}
