#![allow(clippy::unwrap_used)]

use super::*;

fn model(dir: &Path) {
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("model.safetensors"), b"weights").unwrap();
    std::fs::write(dir.join("sub/config.json"), b"{}").unwrap();
}

#[cfg(unix)]
#[test]
fn staging_a_folder_onto_itself_keeps_its_links() {
    let t = tempfile::tempdir().unwrap();
    let (src, dest) = (t.path().join("src"), t.path().join("dest"));
    model(&src);
    stage(&src, &dest).unwrap();
    assert!(is_link(&dest.join("model.safetensors")));
    // A rerun from the staged folder: its links lead out of it, so it is refused, but the refusal
    // must not have cleared the folder's own links first.
    assert!(stage(&dest, &dest).is_err());
    assert!(is_link(&dest.join("model.safetensors")));
    assert!(is_link(&dest.join("sub/config.json")));
}

#[test]
fn hard_links_are_cleared_like_symlinks() {
    let t = tempfile::tempdir().unwrap();
    let (src, dest) = (t.path().join("src"), t.path().join("dest"));
    model(&src);
    NO_SYMLINKS.with(|c| c.set(true));
    let staged = stage(&src, &dest);
    NO_SYMLINKS.with(|c| c.set(false));
    staged.unwrap();
    let linked = dest.join("model.safetensors");
    assert!(linked.is_file() && !is_link(&linked));
    clear_links(&dest);
    assert!(
        !linked.exists(),
        "a hard link to a model file outlived the cleanup"
    );
    assert!(!dest.join("sub/config.json").exists());
    // The model's own files are untouched.
    assert_eq!(
        std::fs::read(src.join("model.safetensors")).unwrap(),
        b"weights"
    );
    assert!(!hardlink_list(&dest).unwrap().exists());
}

#[test]
fn a_real_file_that_was_never_linked_stays() {
    let t = tempfile::tempdir().unwrap();
    let dest = t.path().join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("downloaded.bin"), b"x").unwrap();
    clear_links(&dest);
    assert!(dest.join("downloaded.bin").exists());
}

/// huggingface_hub 1.32+: a snapshot links to the repo's blob, which links on to the cache-wide store.
#[cfg(unix)]
#[test]
fn a_snapshot_whose_blob_links_to_the_shared_store_stages() {
    use std::os::unix::fs::symlink;
    let t = tempfile::tempdir().unwrap();
    let hub = t.path().join("hub");
    let repo = hub.join("models--a--b");
    let snap = repo.join("snapshots").join("c".repeat(40));
    for d in [hub.join("blobs/ab"), repo.join("blobs"), snap.clone()] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(hub.join("blobs/ab/xet"), b"weights").unwrap();
    symlink("../../blobs/ab/xet", repo.join("blobs/sha")).unwrap();
    symlink("../../blobs/sha", snap.join("model.safetensors")).unwrap();
    let (included, _) = stage(&snap, &t.path().join("dest")).unwrap();
    assert_eq!(included, ["model.safetensors"]);
    // A snapshot link straight into the shared store (no repo blob first) is still refused.
    symlink("../../../../blobs/ab/xet", snap.join("other.safetensors")).unwrap();
    assert!(stage(&snap, &t.path().join("dest2")).is_err());
}
