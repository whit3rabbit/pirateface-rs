//! Where verified files go: the Hugging Face hub cache (`models--a--b/{blobs,snapshots,refs}`, the layout
//! huggingface_hub and `hf download` use) or a plain `--local-dir` folder with HF's own metadata files.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{Error, IoContext, Result};
use crate::util::atomic::{set_mode, write_bytes};
use crate::util::paths::{repo_folder, unsafe_here};
use crate::util::patterns::{COMMIT_ANY, commit_id};

/// One repo's folder in the hub cache.
#[derive(Debug, Clone)]
pub struct RepoCache {
    pub dir: PathBuf,
}

impl RepoCache {
    pub fn new(hub_cache: &Path, repo: &str) -> Self {
        RepoCache {
            dir: hub_cache.join(format!("models--{}", repo_folder(repo))),
        }
    }

    pub fn blob(&self, etag: &str) -> PathBuf {
        self.dir.join("blobs").join(etag)
    }

    /// `<hub>/.locks/models--a--b/<etag>.lock`: the file huggingface_hub locks while it writes a blob, so
    /// pf, another pf and huggingface_hub never share one `.incomplete` file.
    pub fn blob_lock_path(&self, etag: &str) -> PathBuf {
        let hub = self.dir.parent().unwrap_or(Path::new("."));
        let folder = self.dir.file_name().unwrap_or_default();
        hub.join(".locks").join(folder).join(format!("{etag}.lock"))
    }

    /// Open (creating) the blob's lock file; the caller takes the lock.
    pub fn open_blob_lock(&self, etag: &str) -> Result<fs::File> {
        let path = self.blob_lock_path(etag);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).at(parent)?;
        }
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .at(&path)
    }

    pub fn snapshot_dir(&self, commit: &str) -> PathBuf {
        self.dir.join("snapshots").join(commit)
    }

    pub fn snapshot_file(&self, commit: &str, path: &str) -> PathBuf {
        path.split('/')
            .fold(self.snapshot_dir(commit), |p, part| p.join(part))
    }

    /// Record which commit a branch or tag named. Commits need no ref.
    pub fn write_ref(&self, revision: &str, commit: &str) -> Result<()> {
        if revision == commit {
            return Ok(());
        }
        if let Some(why) = unsafe_here(revision) {
            return Err(Error::Invalid(format!("revision {why}")));
        }
        let path = revision
            .split('/')
            .fold(self.dir.join("refs"), |p, part| p.join(part));
        write_bytes(&path, commit.as_bytes(), None)
    }

    /// The commit a ref points at, as an earlier download recorded it (for offline use).
    pub fn read_ref(&self, revision: &str) -> Option<String> {
        unsafe_here(revision).is_none().then_some(())?;
        let path = revision
            .split('/')
            .fold(self.dir.join("refs"), |p, part| p.join(part));
        // The ref file is outside our control (other tools write it too) and names a snapshot folder.
        fs::read_to_string(path)
            .ok()
            .and_then(|s| commit_id(s.trim()))
    }

    /// Point `snapshots/<commit>/<path>` at `blobs/<etag>`: a relative symlink, or a copy where symlinks
    /// are unavailable (Windows without developer mode), as huggingface_hub does.
    pub fn link(&self, commit: &str, path: &str, etag: &str) -> Result<PathBuf> {
        let dest = self.snapshot_file(commit, path);
        let parent = dest
            .parent()
            .ok_or_else(|| Error::Invalid(format!("{path}: no parent")))?;
        fs::create_dir_all(parent).at(parent)?;
        let depth = path.split('/').count();
        let rel: PathBuf = std::iter::repeat_n("..", depth + 1)
            .collect::<PathBuf>()
            .join("blobs")
            .join(etag);
        if fs::symlink_metadata(&dest).is_ok() {
            fs::remove_file(&dest).at(&dest)?;
        }
        if symlink(&rel, &dest).is_err() {
            crate::util::atomic::copy_with(&self.blob(etag), &dest, |_| {})?;
        }
        Ok(dest)
    }
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_file(target, link)
}

#[cfg(not(any(unix, windows)))]
fn symlink(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other("no symlinks"))
}

/// Paths under `.cache/huggingface` (or `.cache` itself) collide with `--local-dir` metadata and
/// staging files, so a repo file must not use them there.
pub fn is_local_reserved(path: &str) -> bool {
    let mut parts = path.split('/');
    parts
        .next()
        .is_some_and(|a| a.eq_ignore_ascii_case(".cache"))
        && parts
            .next()
            .is_none_or(|b| b.eq_ignore_ascii_case("huggingface"))
}

/// Where one download puts its files.
#[derive(Debug, Clone)]
pub enum Placement {
    Cache(RepoCache),
    Local(PathBuf),
}

impl Placement {
    /// The final path of a file, if it is already there and complete for this commit/etag.
    pub fn existing(
        &self,
        commit: &str,
        path: &str,
        etag: &str,
        size: Option<u64>,
    ) -> Option<PathBuf> {
        let (final_path, ok) = match self {
            Placement::Cache(c) => {
                let p = c.snapshot_file(commit, path);
                let blob_ok =
                    fs::metadata(c.blob(etag)).is_ok_and(|m| size.is_none_or(|s| m.len() == s));
                (p.clone(), blob_ok && fs::metadata(&p).is_ok())
            }
            Placement::Local(dir) => {
                let p = local_file(dir, path);
                let meta = fs::read_to_string(metadata_file(dir, path)).unwrap_or_default();
                let mut lines = meta.lines();
                let same = lines.next() == Some(commit) && lines.next() == Some(etag);
                (
                    p.clone(),
                    same && fs::metadata(&p).is_ok_and(|m| size.is_none_or(|s| m.len() == s)),
                )
            }
        };
        ok.then_some(final_path)
    }

    /// Link `path` to a blob another path (or another tool) already placed: same content, same etag.
    /// A blob is only ever renamed into place after it was verified, so its size is the check here,
    /// as in `existing`.
    pub fn reuse_blob(
        &self,
        commit: &str,
        path: &str,
        etag: &str,
        size: Option<u64>,
    ) -> Result<Option<PathBuf>> {
        let Placement::Cache(c) = self else {
            return Ok(None);
        };
        if !COMMIT_ANY.is_match(commit) {
            return Err(Error::Unsafe(format!("{commit:?} is not a commit id")));
        }
        let blob_ok = fs::metadata(c.blob(etag))
            .is_ok_and(|m| m.is_file() && size.is_none_or(|s| m.len() == s));
        if !blob_ok {
            return Ok(None);
        }
        c.link(commit, path, etag).map(Some)
    }

    /// Where an in-progress download of this file is written (resumable across runs).
    pub fn incomplete(&self, path: &str, etag: &str) -> PathBuf {
        match self {
            Placement::Cache(c) => c.dir.join("blobs").join(format!("{etag}.incomplete")),
            Placement::Local(dir) => {
                let mut p = metadata_file(dir, path);
                p.set_extension("incomplete");
                p
            }
        }
    }

    /// Per-file lock path for `Placement::Local`.
    pub fn local_lock_path(dir: &Path, path: &str) -> PathBuf {
        let mut p = metadata_file(dir, path);
        p.set_extension("lock");
        p
    }

    /// Open (creating) the lock file for a `--local-dir` target path.
    pub fn open_local_lock(dir: &Path, path: &str) -> Result<fs::File> {
        let lock_path = Self::local_lock_path(dir, path);
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent).at(parent)?;
        }
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .at(&lock_path)
    }

    /// Move a verified file into place and return its final path.
    pub fn commit(&self, verified: &Path, commit: &str, path: &str, etag: &str) -> Result<PathBuf> {
        // Last check before anything is removed or linked: the commit is a folder name (and a line in
        // local-dir metadata). Plans already refuse other commits; this keeps a future caller honest.
        if !COMMIT_ANY.is_match(commit) {
            return Err(Error::Unsafe(format!("{commit:?} is not a commit id")));
        }
        set_mode(verified, 0o644)?;
        match self {
            Placement::Cache(c) => {
                let blob = c.blob(etag);
                fs::create_dir_all(c.dir.join("blobs")).at(&c.dir)?;
                fs::rename(verified, &blob).at(&blob)?;
                c.link(commit, path, etag)
            }
            Placement::Local(dir) => {
                if is_local_reserved(path) {
                    return Err(Error::Unsafe(format!(
                        "{path}: collides with local-dir metadata"
                    )));
                }
                let dest = local_file(dir, path);
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent).at(parent)?;
                }
                fs::rename(verified, &dest).at(&dest)?;
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(0.0);
                write_bytes(
                    &metadata_file(dir, path),
                    format!("{commit}\n{etag}\n{now}\n").as_bytes(),
                    None,
                )?;
                let ignore = dir.join(".cache").join("huggingface").join(".gitignore");
                if !ignore.exists() {
                    write_bytes(&ignore, b"*", None)?;
                }
                Ok(dest)
            }
        }
    }

    /// The folder a whole-repo download reports.
    pub fn root(&self, commit: &str) -> PathBuf {
        match self {
            Placement::Cache(c) => c.snapshot_dir(commit),
            Placement::Local(dir) => dir.clone(),
        }
    }
}

fn local_file(dir: &Path, path: &str) -> PathBuf {
    path.split('/')
        .fold(dir.to_path_buf(), |p, part| p.join(part))
}

fn metadata_file(dir: &Path, path: &str) -> PathBuf {
    let base = dir.join(".cache").join("huggingface").join("download");
    let mut p = local_file(&base, path);
    let name = p
        .file_name()
        .map(|n| format!("{}.metadata", n.to_string_lossy()))
        .unwrap_or_default();
    p.set_file_name(name);
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_layout_matches_huggingface_hub() {
        let abc = "abc".repeat(13) + "a";
        let tmp = tempfile::tempdir().unwrap();
        let c = RepoCache::new(tmp.path(), "org/model");
        assert!(c.dir.ends_with("models--org--model"));
        let place = Placement::Cache(c.clone());
        let staged = tmp.path().join("staged");
        fs::write(&staged, b"data").unwrap();
        let out = place.commit(&staged, &abc, "sub/file.bin", "e1").unwrap();
        assert_eq!(fs::read(&out).unwrap(), b"data");
        assert!(
            place
                .existing(&abc, "sub/file.bin", "e1", Some(4))
                .is_some()
        );
        assert!(
            place
                .existing(&abc, "sub/file.bin", "e1", Some(5))
                .is_none()
        );
        #[cfg(unix)]
        assert_eq!(fs::read_link(&out).unwrap(), Path::new("../../../blobs/e1"));
        c.write_ref("main", &abc).unwrap();
        assert_eq!(c.read_ref("main").as_deref(), Some(abc.as_str()));
        assert!(c.write_ref("../x", &abc).is_err());
        // A ref another tool wrote is only trusted when it names a commit.
        c.write_ref("evil", "../../../../tmp").unwrap();
        assert_eq!(c.read_ref("evil"), None);
    }

    #[test]
    fn local_dir_writes_metadata() {
        let (c1, c2) = ("1".repeat(40), "2".repeat(40));
        let tmp = tempfile::tempdir().unwrap();
        let place = Placement::Local(tmp.path().join("out"));
        let staged = tmp.path().join("staged");
        fs::write(&staged, b"x").unwrap();
        place.commit(&staged, &c1, "a/b.txt", "e").unwrap();
        assert!(place.existing(&c1, "a/b.txt", "e", Some(1)).is_some());
        assert!(place.existing(&c2, "a/b.txt", "e", Some(1)).is_none());
        let meta = fs::read_to_string(
            tmp.path()
                .join("out/.cache/huggingface/download/a/b.txt.metadata"),
        )
        .unwrap();
        assert!(meta.starts_with(&format!("{c1}\ne\n")));
    }

    #[test]
    fn commit_refuses_non_commit_ids() {
        let tmp = tempfile::tempdir().unwrap();
        let victim = tmp.path().join("victim");
        fs::write(&victim, b"keep").unwrap();
        let place = Placement::Cache(RepoCache::new(&tmp.path().join("hub"), "org/model"));
        let staged = tmp.path().join("staged");
        fs::write(&staged, b"x").unwrap();
        for bad in [victim.to_string_lossy().into_owned(), "../../..".into()] {
            assert!(matches!(
                place.commit(&staged, &bad, "f", "e"),
                Err(Error::Unsafe(_))
            ));
        }
        assert_eq!(fs::read(&victim).unwrap(), b"keep");
    }
}
