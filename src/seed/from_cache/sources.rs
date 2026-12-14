//! Content-addressed model files on this machine: the Hugging Face cache (blobs named by sha256), the
//! Ollama store (manifest-referenced blobs, rehashed), and an optional ComfyUI models folder (hashed).
//! Links are never followed out of these stores except the Hugging Face blob layout itself.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use crate::config::{Env, env_path, process_env};
use crate::util::hash::sha256_file;
use crate::util::paths::folder_repo;
use crate::util::patterns::WEIGHT;

static SHA256: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9a-fA-F]{64}$").expect("static regex"));

pub fn is_sha256(s: &str) -> bool {
    SHA256.is_match(s)
}

/// repo -> commit -> snapshot folder.
pub type Snapshots = BTreeMap<String, BTreeMap<String, PathBuf>>;
/// sha256 -> a real file with that content.
pub type Blobs = HashMap<String, PathBuf>;

/// sha256 of files, each hashed once per run.
#[derive(Default)]
pub struct Hasher(HashMap<PathBuf, Option<String>>);

impl Hasher {
    pub fn sha(&mut self, path: &Path) -> Option<String> {
        self.0
            .entry(path.to_path_buf())
            .or_insert_with(|| sha256_file(path).ok())
            .clone()
    }
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    v.sort();
    v
}

fn plain_file(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_file())
}

/// Snapshots and blobs of the Hugging Face cache. A blob's own name is its key: since huggingface_hub
/// 1.32 a blob can be a link into a shared store named by another hash.
pub fn huggingface(root: &Path) -> (Snapshots, Blobs) {
    let (mut snaps, mut blobs) = (Snapshots::new(), Blobs::new());
    for repo_dir in entries(root) {
        let Some(n) = repo_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
        else {
            continue;
        };
        if !n.starts_with("models--") {
            continue;
        }
        let repo = folder_repo(&n);
        for blob in entries(&repo_dir.join("blobs")) {
            let name = blob
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();
            if is_sha256(&name)
                && blob.is_file()
                && let Ok(real) = std::fs::canonicalize(&blob)
            {
                blobs.entry(name).or_insert(real);
            }
        }
        for snap in entries(&repo_dir.join("snapshots")) {
            let commit = snap
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            snaps
                .entry(repo.clone())
                .or_default()
                .entry(commit)
                .or_insert(snap);
        }
    }
    (snaps, blobs)
}

/// OLLAMA_MODELS, else the first of the usual places that looks like a store.
pub fn ollama_root() -> PathBuf {
    ollama_root_in(&process_env)
}

pub(super) fn ollama_root_in(env: Env) -> PathBuf {
    if let Some(p) = env_path(env, "OLLAMA_MODELS") {
        return match (p.strip_prefix("~"), dirs::home_dir()) {
            (Ok(rest), Some(home)) => home.join(rest),
            _ => p,
        };
    }
    let mut candidates = vec![dirs::home_dir().unwrap_or_default().join(".ollama/models")];
    if cfg!(target_os = "linux") {
        candidates.insert(0, PathBuf::from("/usr/share/ollama/.ollama/models"));
    }
    let store = candidates
        .iter()
        .find(|p| p.join("blobs").is_dir() && p.join("manifests").is_dir());
    store
        .or_else(|| candidates.iter().find(|p| p.is_dir()))
        .unwrap_or(&candidates[0])
        .clone()
}

fn manifest_digests(dir: &Path, out: &mut std::collections::HashSet<String>) {
    for p in entries(dir) {
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.is_dir() {
            manifest_digests(&p, out);
        } else if meta.is_file() && meta.len() <= 1 << 20 {
            let Ok(v) = std::fs::read(&p).map(|b| serde_json::from_slice::<serde_json::Value>(&b))
            else {
                continue;
            };
            for layer in v
                .ok()
                .and_then(|v| v["layers"].as_array().cloned())
                .unwrap_or_default()
            {
                if let Some(d) = layer["digest"].as_str() {
                    let d = d.strip_prefix("sha256:").unwrap_or(d).to_lowercase();
                    if is_sha256(&d) {
                        out.insert(d);
                    }
                }
            }
        }
    }
}

/// Ollama blobs a manifest references, keyed by their rehashed content. A digest-named blob no
/// manifest references is not something the user is serving.
pub fn ollama(root: &Path, hasher: &mut Hasher) -> Blobs {
    let mut referenced = std::collections::HashSet::new();
    manifest_digests(&root.join("manifests"), &mut referenced);
    let mut blobs = Blobs::new();
    if referenced.is_empty() {
        eprintln!("No Ollama manifests found; skipping.");
        return blobs;
    }
    let mut unreadable = 0;
    for blob in entries(&root.join("blobs")) {
        let name = blob
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        let d = name.strip_prefix("sha256-").unwrap_or(&name);
        if !is_sha256(d) || !plain_file(&blob) || !referenced.contains(d) {
            continue;
        }
        match hasher.sha(&blob) {
            Some(h) => {
                blobs.entry(h).or_insert(blob);
            }
            None => unreadable += 1,
        }
    }
    if unreadable > 0 {
        eprintln!("Skipped {unreadable} unreadable Ollama blob(s).");
    }
    blobs
}

/// Weight files under a ComfyUI models folder, keyed by content hash (links skipped).
pub fn comfyui(root: &Path, hasher: &mut Hasher) -> Blobs {
    let mut blobs = Blobs::new();
    if !root.is_dir() {
        eprintln!("ComfyUI models folder not found: {}", root.display());
        return blobs;
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for p in entries(&dir) {
            let Ok(meta) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.is_dir() {
                stack.push(p);
            } else if meta.is_file()
                && p.file_name()
                    .is_some_and(|n| WEIGHT.is_match(&n.to_string_lossy()))
                && let Some(h) = hasher.sha(&p)
            {
                blobs.entry(h).or_insert(p);
            }
        }
    }
    blobs
}

fn size_is(p: &Path, size: u64) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() == size)
}

/// A local file holding `path`'s listed content: the blob with its digest, else a snapshot copy whose
/// cache name or content hash is the digest. Sizes are checked before anything is hashed.
pub fn source_for(
    path: &str,
    digest: Option<&str>,
    size: u64,
    blobs: &Blobs,
    snapshots: &[PathBuf],
    hasher: &mut Hasher,
) -> Option<PathBuf> {
    let digest = digest.filter(|d| is_sha256(d))?.to_lowercase();
    if let Some(b) = blobs.get(&digest) {
        if size_is(b, size) {
            return Some(b.clone());
        }
        eprintln!("Skipping {}: unreadable or wrong size", b.display());
    }
    for snap in snapshots {
        let source = snap.join(path);
        if !size_is(&source, size) {
            if source.exists() {
                eprintln!("Skipping {}: unreadable or wrong size", source.display());
            }
            continue;
        }
        let real = std::fs::canonicalize(&source).ok()?;
        // The cache names a blob by its sha256: a link to one is checked by name, not rehashed.
        let named = std::fs::read_link(&source)
            .ok()
            .and_then(|t| t.file_name().map(|n| n.to_string_lossy().to_lowercase()));
        match named.filter(|n| is_sha256(n)) {
            Some(n) if n == digest => return Some(real),
            Some(_) => continue,
            None if hasher.sha(&real).as_deref() == Some(digest.as_str()) => return Some(real),
            None => {}
        }
    }
    None
}

#[cfg(test)]
mod env_tests {
    use super::ollama_root_in;
    use crate::config::test_env;

    #[test]
    fn ollama_models_wins_and_expands_home() {
        let root = |v: &str| ollama_root_in(&test_env(&[("OLLAMA_MODELS", v)]));
        assert_eq!(root("/srv/ollama"), std::path::PathBuf::from("/srv/ollama"));
        let home = dirs::home_dir().unwrap_or_default();
        assert_eq!(root("~/models"), home.join("models"));
    }
}
