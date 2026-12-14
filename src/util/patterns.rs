//! Shared patterns for repo ids, commits, digests and model file shapes.

use std::sync::LazyLock;

use regex::Regex;

fn re(s: &str) -> Regex {
    Regex::new(s).expect("static regex")
}

/// author/model as the site names it: alnum start, 1-96 chars per part.
pub static REPO_STRICT: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,95}/[A-Za-z0-9][A-Za-z0-9._-]{0,95}$"));
/// 40-character commit ids, any case.
pub static COMMIT_ANY: LazyLock<Regex> = LazyLock::new(|| re(r"^[0-9a-fA-F]{40}$"));
/// Lowercase sha1 or sha256 digests.
pub static DIGEST: LazyLock<Regex> = LazyLock::new(|| re(r"^(?:[0-9a-f]{40}|[0-9a-f]{64})$"));
/// Weight files, as the site keys a quant.
pub static WEIGHT: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\.(safetensors|gguf|onnx|bin|pt|pth|ckpt|mlx|npz)$"));
/// Sharded GGUF: -00001-of-00003.gguf
pub static SHARD: LazyLock<Regex> = LazyLock::new(|| re(r"-\d{5}-of-(\d{5})\.gguf$"));
/// GGUF extras that are not quants.
pub static EXTRA: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)(?:^|/)(?:mmproj|imatrix|mtp|dspark)[-_.]"));

/// True for a repo id this client sends to the site.
pub fn is_repo(s: &str) -> bool {
    REPO_STRICT.is_match(s)
}

/// A 40-hex commit id, lowercased, or None. Commits from Hugging Face, the site or a ref file become
/// folder names in the hub cache, so anything else (`..`, `/abs`, newlines) is refused before use.
pub fn commit_id(s: &str) -> Option<String> {
    COMMIT_ANY.is_match(s).then(|| s.to_ascii_lowercase())
}

/// True for 40 or 64 hex characters (any case).
pub fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repos() {
        assert!(is_repo("Qwen/Qwen3-0.6B"));
        assert!(!is_repo("Qwen/../x"));
        assert!(!is_repo("-a/b"));
        assert!(!is_repo("a/b/c"));
        assert!(!is_repo(&format!("a/{}", "b".repeat(97))));
    }

    #[test]
    fn commits() {
        let c = "A".repeat(40);
        assert_eq!(commit_id(&c), Some("a".repeat(40)));
        assert_eq!(commit_id("../../etc"), None);
        assert_eq!(commit_id(&format!("/{}", "a".repeat(39))), None);
        assert_eq!(commit_id(&format!("{}\n", "a".repeat(40))), None);
    }

    #[test]
    fn shapes() {
        assert!(WEIGHT.is_match("x/model.SafeTensors"));
        assert!(SHARD.is_match("m-00001-of-00002.gguf"));
        assert!(EXTRA.is_match("mmproj-f16.gguf"));
        assert!(DIGEST.is_match(&"a".repeat(64)) && !DIGEST.is_match(&"A".repeat(64)));
    }
}
