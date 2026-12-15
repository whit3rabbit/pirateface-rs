//! Hash candidates, find duplicates, and replace them with hardlinks.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::candidates::{Entry, Kind, Stamp, hash_candidates};
use super::{Dup, Group, GroupFile};
use crate::error::Error;
use crate::origin::{os_error, os_error2};
use crate::util::hash::sha256_file;

/// Per-repo blobs by content digest, in first-seen order (the report lists groups in this order).
pub(crate) type ByDigest = Vec<(String, Vec<GroupFile>)>;

/// Digest -> shared store path, per-repo blobs by digest, and every hashed blob's listing-time stamp.
pub(crate) type Hashed = (HashMap<String, PathBuf>, ByDigest, HashMap<PathBuf, Stamp>);

/// Hash the candidates. The stamp is the one taken when the blob was listed, before it was read, so a
/// blob that changes while or after it is hashed no longer matches it at apply time.
pub(crate) fn hash_entries(entries: &[Entry], errors: &mut Vec<String>) -> Hashed {
    let mut shared = HashMap::new();
    let mut stamps = HashMap::new();
    let mut by_digest: ByDigest = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    // Hardlinked blobs (a store blob and the per-repo names linked to it) are one inode: read it once.
    // Keyed by the whole listing stamp, so only names that listed as the same unchanged file share it.
    let mut read: HashMap<Stamp, String> = HashMap::new();
    for e in hash_candidates(entries) {
        let memo = read.get(&e.stamp()).cloned();
        let digest = match memo.map_or_else(|| sha256_file(&e.path), Ok) {
            Ok(d) => {
                read.insert(e.stamp(), d.clone());
                d
            }
            Err(err) => {
                let msg = match &err {
                    Error::Io { path, source } => os_error(source, path),
                    other => other.to_string(),
                };
                let who = e.repo.as_deref().unwrap_or("shared store");
                errors.push(format!("{who}: {msg}"));
                continue;
            }
        };
        stamps.insert(e.path.clone(), e.stamp());
        if e.kind == Kind::Shared {
            shared.insert(digest, e.path.clone());
            continue;
        }
        let file = GroupFile {
            repo: e.repo.clone().unwrap_or_default(),
            blob: e.path.clone(),
            size: e.size,
            nlink: e.nlink,
        };
        match index.get(&digest) {
            Some(&i) => by_digest[i].1.push(file),
            None => {
                index.insert(digest.clone(), by_digest.len());
                by_digest.push((digest, vec![file]));
            }
        }
    }
    (shared, by_digest, stamps)
}

/// Same inode on the same device. Any stat failure is "not the same".
pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.ino() == y.ino() && x.dev() == y.dev(),
        _ => false,
    }
}

/// Shared-store duplicates (per-repo blobs whose content is in the store) and per-repo groups (same
/// content in several per-repo blobs, not in the store; keep file first). Blobs already hardlinked to
/// their target are left out of both.
pub(crate) fn find_duplicates(
    by_digest: &ByDigest,
    shared: &HashMap<String, PathBuf>,
) -> (Vec<Dup>, Vec<Group>) {
    let mut dups = Vec::new();
    for (digest, files) in by_digest {
        let Some(target) = shared.get(digest) else {
            continue;
        };
        for f in files {
            if same_file(target, &f.blob) {
                continue;
            }
            dups.push(Dup {
                repo: f.repo.clone(),
                blob: f.blob.clone(),
                size: f.size,
                sha256: digest.clone(),
                nlink: f.nlink,
            });
        }
    }
    let mut groups = Vec::new();
    for (digest, files) in by_digest {
        if shared.contains_key(digest) || files.len() < 2 {
            continue;
        }
        let mut files = files.clone();
        files.sort_by(|a, b| {
            (a.repo.as_str(), a.blob.as_os_str()).cmp(&(b.repo.as_str(), b.blob.as_os_str()))
        });
        let keep = files.remove(0);
        let rest: Vec<GroupFile> = files
            .into_iter()
            .filter(|f| !same_file(&keep.blob, &f.blob))
            .collect();
        if !rest.is_empty() {
            let mut all = vec![keep];
            all.extend(rest);
            groups.push(Group {
                sha256: digest.clone(),
                files: all,
            });
        }
    }
    (dups, groups)
}

/// Replace `blob` with a hardlink to `target`: both must still be what the scan hashed (`stamps`), the
/// blob must still have no other link, and the temp name beside it must be free. Link to the temp name,
/// check the blob did not change meanwhile, then rename over it. Each refusal goes through `skip`.
pub(crate) fn link_to(
    target: &Path,
    blob: &Path,
    stamps: &HashMap<PathBuf, Stamp>,
    skip: &mut dyn FnMut(String),
) -> bool {
    if same_file(target, blob) {
        return true;
    }
    let mut fail = |why: String| {
        skip(format!("skip {}: {why}", blob.display()));
        false
    };
    let (Some(want_target), Some(want_blob)) = (stamps.get(target), stamps.get(blob)) else {
        return fail("not hashed by this scan".into());
    };
    match fs::metadata(target) {
        Ok(m) if Stamp::of(&m) == *want_target => {}
        Ok(_) => return fail(format!("{} changed since the scan", target.display())),
        Err(e) => return fail(os_error(&e, target)),
    }
    // symlink_metadata: a blob swapped for a symlink since the scan is not the file that was hashed.
    let before = match fs::symlink_metadata(blob) {
        Ok(m) => m,
        Err(e) => return fail(os_error(&e, blob)),
    };
    if !before.file_type().is_file() || Stamp::of(&before) != *want_blob {
        return fail("changed since the scan".into());
    }
    if before.nlink() > 1 {
        return fail("another hardlink now keeps it (pinned)".into());
    }
    let mut tmp_name = blob.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(".dedupe-tmp");
    let tmp = blob.with_file_name(tmp_name);
    // Never remove a file this run did not create: a leftover temp name is reported, not deleted.
    if fs::symlink_metadata(&tmp).is_ok() {
        return fail(format!(
            "{} is in the way; remove it and run again",
            tmp.display()
        ));
    }
    if let Err(e) = fs::hard_link(target, &tmp) {
        return fail(os_error2(&e, target, &tmp));
    }
    // The temp name is the target's inode: checking it, not the target path, covers a target swapped
    // between the check above and the link.
    let checked = (fs::symlink_metadata(blob), fs::symlink_metadata(&tmp));
    let ok = match checked {
        (Ok(after), Ok(linked)) => {
            Stamp::of(&after) == Stamp::of(&before)
                && after.nlink() <= 1
                && Stamp::of(&linked) == *want_target
        }
        _ => false,
    };
    if !ok {
        let _ = fs::remove_file(&tmp);
        return fail("file changed during dedupe".into());
    }
    if let Err(e) = fs::rename(&tmp, blob) {
        let _ = fs::remove_file(&tmp);
        return fail(os_error2(&e, &tmp, blob));
    }
    if !same_file(target, blob) {
        return fail("replacement did not take effect".into());
    }
    true
}
