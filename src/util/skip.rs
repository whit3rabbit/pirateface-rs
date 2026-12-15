//! The paths pf leaves out of a .torrent. One rule for every way a torrent is built: `pf seed`/`pf
//! submit` stage with it, and `pf work` drops the same paths from a leased job before hashing (upstream
//! #413), so a rescue torrent and a submitted one of the same commit describe the same files.

use std::sync::LazyLock;

use regex::Regex;

/// Hidden paths (.git, .cache, .env), keys and partial downloads stay out of the torrent. Wider than the
/// Python client's list: SSH keys of every type, PKCS#12 bundles, and credential and token files (exact
/// names, so tokenizer.json stays) would otherwise land in a public torrent.
static SKIP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(^|/)(\.|__pycache__/|id_(rsa|dsa|ecdsa|ed25519)|(credentials\.json|token)$)",
        r"|\.(pem|key|p12|pfx|incomplete|lock|part)$"
    ))
    .expect("static regex")
});

/// True when `rel` (a `/`-separated path relative to the folder root) is left out of the torrent.
pub fn is_skipped_path(rel: &str) -> bool {
    SKIP.is_match(rel)
}

/// True when the directory `rel` is left out of the torrent: its whole tree goes with it.
pub fn is_skipped_dir(rel: &str) -> bool {
    SKIP.is_match(&format!("{rel}/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_hidden_keys_and_partials_keeps_model_files() {
        for p in [
            ".gitattributes",
            "sub/.cache/x",
            "id_ed25519",
            "a/token",
            "m.safetensors.incomplete",
            "x.part",
        ] {
            assert!(is_skipped_path(p), "{p}");
        }
        for p in ["model.safetensors", "tokenizer.json", "a/config.json"] {
            assert!(!is_skipped_path(p), "{p}");
        }
        assert!(is_skipped_dir("__pycache__"));
        assert!(is_skipped_dir("a/.git"));
        assert!(!is_skipped_dir("onnx"));
    }
}
