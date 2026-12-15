//! Links from pf's seed folders to model files: symlinks, or hard links where symlinks need rights.
//! Local files are only linked, never changed, and every link pf made can be cleared again.

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::util::paths::unsafe_path;

fn link_err(msg: String) -> Error {
    Error::Refused(msg)
}

pub(super) fn is_link(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
}

/// Symlink `dest` to `target`, or hard-link where symlinks need rights (Windows without Developer
/// Mode). A real file already at `dest` is kept: it is the file itself, or one a client downloaded.
pub fn link(target: &Path, dest: &Path) -> Result<()> {
    link_made(target, dest).map(|_| ())
}

#[cfg(test)]
thread_local! {
    /// Tests: act as if symlinks need rights we lack, so `link` falls back to a hard link.
    pub(super) static NO_SYMLINKS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Where the hard links made under `root` are listed: beside it, never inside the torrent's files.
pub(super) fn hardlink_list(root: &Path) -> Option<PathBuf> {
    let name = root.file_name()?.to_string_lossy();
    Some(root.parent()?.join(format!(".{name}.pf-hardlinks")))
}

/// `link` for `root/rel`, recording a hard link so `clear_links(root)` removes it too: a hard link
/// looks like a real file, and a client that rewrote it would rewrite the model file itself.
pub fn link_under(root: &Path, rel: &str, target: &Path) -> Result<()> {
    if !link_made(target, &root.join(rel))? {
        return Ok(());
    }
    let Some(list) = hardlink_list(root) else {
        return Ok(());
    };
    let mut text = std::fs::read_to_string(&list).unwrap_or_default();
    text.push_str(rel);
    text.push('\n');
    crate::util::atomic::write_bytes(&list, text.as_bytes(), None)
}

/// Remove the hard links `link_under` recorded under `root`. Only listed names that are still plain
/// files go; the model file keeps its own name.
fn clear_hardlinks(root: &Path) {
    let Some(list) = hardlink_list(root) else {
        return;
    };
    let Ok(text) = std::fs::read_to_string(&list) else {
        return;
    };
    for rel in text.lines().filter(|r| !r.is_empty()) {
        // The list sits in pf's own folder, but a name that leads out of `root` is never followed.
        if unsafe_path(rel, true).is_some() {
            continue;
        }
        let p = root.join(rel);
        if std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_file()) {
            let _ = std::fs::remove_file(&p);
        }
    }
    let _ = std::fs::remove_file(&list);
}

/// `link`, saying whether it made a hard link.
fn link_made(target: &Path, dest: &Path) -> Result<bool> {
    if dest.exists() && !is_link(dest) {
        return Ok(false);
    }
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(|e| Error::io(dir, e))?;
    }
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(target, dest);
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(target, dest);
    #[cfg(test)]
    let made = match made {
        Ok(()) if NO_SYMLINKS.with(std::cell::Cell::get) => {
            let _ = std::fs::remove_file(dest);
            Err(std::io::Error::other("symlinks off for this test"))
        }
        other => other,
    };
    match made {
        Ok(()) => Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(link_err(format!("{} already exists; remove it and rerun", dest.display()))),
        Err(_) => std::fs::hard_link(target, dest).map(|()| true).map_err(|e| {
            link_err(format!(
                "could not link {} ({e}). On Windows, turn on Developer Mode (Settings > System > For developers), or use an --out folder on the same drive as the model",
                dest.display()
            ))
        }),
    }
}

/// Remove links an earlier run left under `dest` (hard links `link_under` recorded too), and the
/// folders that empties. Real files stay, and a linked folder is never walked: the link is removed,
/// what it points to is untouched.
pub fn clear_links(dest: &Path) {
    if is_link(dest) {
        return;
    }
    clear_hardlinks(dest);
    if !dest.is_dir() {
        return;
    }
    fn walk(d: &Path, dirs: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(d) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            match e.file_type() {
                // Every link goes, folder links too (Python keeps those): a kept folder link would
                // let the next `link()` write through it, outside the seed folder. Only the link is
                // removed, never what it points to; Windows removes a folder link with remove_dir.
                Ok(t) if t.is_symlink() => {
                    let _ = std::fs::remove_file(&p).or_else(|_| std::fs::remove_dir(&p));
                }
                Ok(t) if t.is_dir() => {
                    walk(&p, dirs);
                    dirs.push(p);
                }
                _ => {}
            }
        }
    }
    let mut dirs = Vec::new();
    walk(dest, &mut dirs);
    for d in dirs {
        let _ = std::fs::remove_dir(d); // only empty folders go
    }
}
