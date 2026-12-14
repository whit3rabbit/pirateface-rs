//! The Smart Seeding manifest (`state.json`) and the containment checks every delete goes through.

#![cfg(feature = "torrent")]
#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use std::path::Path;

use pirateface::fleet::store::{self, MANIFEST, evictable, on_disk, remove};
use pirateface::fleet::{HeldFile, Store};

fn entry(torrent_name: &str, path: &str) -> HeldFile {
    HeldFile {
        path: path.into(),
        file_root: String::new(),
        infohash: "a".repeat(40),
        repo_id: "org/model".into(),
        torrent_name: torrent_name.into(),
        size_bytes: 3,
        partial: false,
    }
}

fn write(p: &Path) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, b"abc").unwrap();
}

#[test]
fn an_empty_directory_holds_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Store::new(dir.path());
    s.load().unwrap();
    assert!(s.entries.is_empty());
}

#[test]
fn manifest_round_trips_in_the_python_format() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Store::new(dir.path());
    s.entries = vec![entry("t", "a/b.bin")];
    s.save().unwrap();
    let text = std::fs::read_to_string(dir.path().join(MANIFEST)).unwrap();
    assert!(text.starts_with("{\n \"entries\": [\n  {\n   \""), "{text}");
    assert!(text.contains("\"partial\": false"));
    let mut back = Store::new(dir.path());
    back.load().unwrap();
    assert_eq!(back.entries, s.entries);
}

#[test]
fn python_manifest_without_partial_reads() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(MANIFEST),
        r#"{"entries": [{"path": "x", "file_root": "", "infohash": "h", "repo_id": "o/m", "torrent_name": "t", "size_bytes": 7}]}"#,
    )
    .unwrap();
    let mut s = Store::new(dir.path());
    s.load().unwrap();
    assert!(!s.entries[0].partial);
    assert_eq!(s.entries[0].size_bytes, 7);
}

#[test]
fn unreadable_manifest_refuses_to_run() {
    let dir = tempfile::tempdir().unwrap();
    for bad in [
        "not json",
        r#"{"nope": []}"#,
        r#"{"entries": [{"path": "x"}]}"#,
        r#"{"entries": [{"path": "x", "file_root": "", "infohash": "h", "repo_id": "o/m", "torrent_name": "t", "size_bytes": 7, "extra": 1}]}"#,
    ] {
        std::fs::write(dir.path().join(MANIFEST), bad).unwrap();
        let err = Store::new(dir.path()).load().unwrap_err().to_string();
        assert!(
            err.starts_with("could not read the Smart Seeding directory's manifest ("),
            "{err}"
        );
    }
}

#[test]
fn held_roots_dedupe_fall_back_to_infohash_and_skip_partials() {
    let mut s = Store::new("/nowhere");
    let mut a = entry("t", "a");
    a.file_root = "r1".into();
    let mut b = entry("t", "b");
    b.file_root = "r1".into();
    let c = entry("t", "c"); // no root: the infohash stands in
    let mut d = entry("t", "d");
    d.file_root = "r2".into();
    d.partial = true;
    s.entries = vec![a, b, c, d];
    assert_eq!(s.held_roots(), vec!["r1".to_string(), "a".repeat(40)]);
}

#[test]
fn evictable_matches_root_infohash_or_infohash_path_only() {
    let mut a = entry("t", "x");
    a.file_root = "r1".into();
    let mut b = entry("t", "y");
    b.infohash = "b".repeat(40);
    let all = vec![a.clone(), b.clone()];
    assert_eq!(evictable(&all, &["r1".into()]), vec![a.clone()]);
    assert_eq!(evictable(&all, &["b".repeat(40)]), vec![b.clone()]);
    assert_eq!(
        evictable(&all, &[format!("{}/y", "b".repeat(40))]),
        vec![b.clone()]
    );
    assert!(evictable(&all, &["y".into(), "t".into()]).is_empty());
}

#[test]
fn files_inside_are_on_disk_and_removable() {
    let dir = tempfile::tempdir().unwrap();
    let e = entry("t", "sub/f.bin");
    write(&dir.path().join("t/sub/f.bin"));
    assert!(on_disk(dir.path(), &e));
    assert_eq!(
        store::occupied_bytes(dir.path(), std::slice::from_ref(&e)),
        3
    );
    assert!(remove(dir.path(), &e).unwrap());
    assert!(!dir.path().join("t/sub/f.bin").exists());
    assert!(
        !remove(dir.path(), &e).unwrap(),
        "gone already: nothing to do"
    );
}

#[test]
fn paths_that_leave_the_directory_are_never_touched() {
    let root = tempfile::tempdir().unwrap();
    let fleet = root.path().join("fleet");
    std::fs::create_dir_all(&fleet).unwrap();
    let outside = root.path().join("outside.bin");
    write(&outside);
    let abs = outside.to_string_lossy().into_owned();
    for e in [
        entry("..", "outside.bin"),
        entry("t", "../../outside.bin"),
        entry("t/..", "../outside.bin"),
        entry("", &abs),
        entry("t", &abs),
        entry("t", "a\\..\\..\\outside.bin"),
    ] {
        assert!(!on_disk(&fleet, &e), "{e:?}");
        assert_eq!(store::occupied_bytes(&fleet, std::slice::from_ref(&e)), 0);
        assert!(!remove(&fleet, &e).unwrap(), "{e:?}");
    }
    assert!(outside.exists());
}

#[cfg(unix)]
#[test]
fn symlinks_out_of_the_directory_are_refused() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let fleet = root.path().join("fleet");
    let outside_dir = root.path().join("models");
    write(&outside_dir.join("w.bin"));
    std::fs::create_dir_all(fleet.join("t")).unwrap();
    // A file link and a folder link, both pointing at the user's own files.
    symlink(outside_dir.join("w.bin"), fleet.join("t/w.bin")).unwrap();
    symlink(&outside_dir, fleet.join("linked")).unwrap();
    for e in [entry("t", "w.bin"), entry("linked", "w.bin")] {
        assert!(!on_disk(&fleet, &e), "{e:?}");
        assert!(!remove(&fleet, &e).unwrap(), "{e:?}");
    }
    assert!(outside_dir.join("w.bin").exists());
    // A Smart Seeding directory that is itself a link is followed: it is the user's chosen folder.
    let alias = root.path().join("alias");
    symlink(&fleet, &alias).unwrap();
    write(&fleet.join("t/real.bin"));
    assert!(on_disk(&alias, &entry("t", "real.bin")));
}

#[cfg(unix)]
#[test]
fn a_link_inside_is_unlinked_not_its_target() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    write(&dir.path().join("t/real.bin"));
    symlink(dir.path().join("t/real.bin"), dir.path().join("t/link.bin")).unwrap();
    assert!(remove(dir.path(), &entry("t", "link.bin")).unwrap());
    assert!(dir.path().join("t/real.bin").exists());
    assert!(!dir.path().join("t/link.bin").exists());
}

#[test]
fn folders_are_not_files() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("t/folder")).unwrap();
    let e = entry("t", "folder");
    assert!(!on_disk(dir.path(), &e));
    assert!(!remove(dir.path(), &e).unwrap());
    assert!(dir.path().join("t/folder").is_dir());
}
