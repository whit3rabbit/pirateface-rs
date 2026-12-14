//! `pf dedupe` on a fake Hugging Face cache in a temp folder. The expected reports are what the Python
//! client prints for the same tree.

#![cfg(unix)]
#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use pirateface::dedupe;
use sha2::{Digest, Sha256};

fn write(path: &Path, data: &[u8]) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
    path.to_path_buf()
}

fn ino(p: &Path) -> u64 {
    fs::metadata(p).unwrap().ino()
}

struct Tree {
    _dir: tempfile::TempDir,
    root: PathBuf,
    sx: String,
}

/// Shared store holding X; X copied into 15 repos (org--c's copy also linked from a seed folder);
/// Z in three repos with no store copy (org--c's pinned, org--d's already a hardlink of org--a's);
/// plus sidecars, a snapshot symlink, a non-hash store name and a unique-sized blob.
fn tree() -> Tree {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("hub");
    let seeds = dir.path().join("seeds");
    fs::create_dir_all(&seeds).unwrap();
    let x = vec![b'x'; 3000];
    let z = vec![b'z'; 5000];
    let sx = hex::encode(Sha256::digest(&x));
    write(&root.join("blobs/ab").join("a".repeat(64)), &x);
    write(&root.join("blobs/cd").join("c".repeat(40)), &[b'y'; 2000]);
    write(&root.join("blobs/ef/not-a-hash"), &x);
    write(&root.join(".locks/models--org--a/x.lock"), b"");
    write(&root.join(format!("models--org--a/blobs/{sx}")), &x);
    write(
        &root.join(format!("models--org--a/blobs/{sx}.incomplete")),
        &x,
    );
    let snap = root.join("models--org--a/snapshots/rev");
    fs::create_dir_all(&snap).unwrap();
    std::os::unix::fs::symlink(format!("../../blobs/{sx}"), snap.join("model.bin")).unwrap();
    write(&root.join(format!("models--org--b/blobs/{sx}")), &x);
    let c = write(&root.join(format!("models--org--c/blobs/{sx}")), &x);
    fs::hard_link(&c, seeds.join("pin")).unwrap();
    for i in 0..12 {
        write(&root.join(format!("models--org--r{i:02}/blobs/{sx}")), &x);
    }
    let z1 = write(&root.join("models--org--a/blobs/zz1"), &z);
    write(&root.join("models--org--b/blobs/zz2"), &z);
    let z3 = write(&root.join("models--org--c/blobs/zz3"), &z);
    fs::hard_link(&z3, seeds.join("pinz")).unwrap();
    fs::create_dir_all(root.join("models--org--d/blobs")).unwrap();
    fs::hard_link(&z1, root.join("models--org--d/blobs/zz4")).unwrap();
    write(&root.join("models--org--a/blobs/u1"), &[b'u'; 777]);
    Tree {
        _dir: dir,
        root,
        sx,
    }
}

#[test]
fn dry_run_report_matches_python() {
    let t = tree();
    let scan = dedupe::scan(&t.root).unwrap();
    let sx = &t.sx;
    let short = &sx[..16];
    let mut want = vec![
        format!("cache: {}", t.root.display()),
        "shared store: 2 blob(s), 5,000 bytes".into(),
        "per-repo blobs (pre-v1.32 layout): 20 files, 65,777 bytes".into(),
        "duplicates of shared blobs: 15 file(s), 42,000 bytes reclaimable".into(),
    ];
    let repos = [
        "a", "b", "c", "r00", "r01", "r02", "r03", "r04", "r05", "r06",
    ];
    for r in repos {
        let pin = if r == "c" { "  (pinned)" } else { "" };
        want.push(format!(
            "         3,000 B  models--org--{r}/{sx}  sha256={short}\u{2026}{pin}"
        ));
    }
    want.extend([
        "  \u{2026} 5 more".to_string(),
        "  pinned by other hardlinks: 1 file(s), 3,000 bytes \u{2014} left as-is, 0 bytes reclaimable".into(),
        "cross-repo / per-repo duplicates in 1 group(s) (not shared-store overlap): ~5,000 bytes reclaimable".into(),
        "         5,000 B  sha256=bc9d580ae18748b2\u{2026}  in 3 per-repo blob(s)".into(),
        "  pinned by other hardlinks: 1 file(s), 5,000 bytes \u{2014} left as-is, 0 bytes reclaimable".into(),
        "tip: pf seed --from-cache seeds cached models straight from the cache with 0 extra disk".into(),
        "dry run: pass --apply to hardlink duplicates onto the shared store (and the first copy in each cross-repo / per-repo group)".into(),
    ]);
    assert_eq!(dedupe::report_lines(&scan, false), want);
    // With --apply the dry-run hint is not printed.
    assert_eq!(dedupe::report_lines(&scan, true), want[..want.len() - 1]);
}

#[test]
fn apply_links_duplicates_and_leaves_pinned_files() {
    let t = tree();
    let sx = &t.sx;
    let store = t.root.join("blobs/ab").join("a".repeat(64));
    let pinned = t.root.join(format!("models--org--c/blobs/{sx}"));
    let pinned_ino = ino(&pinned);
    let scan = dedupe::scan(&t.root).unwrap();
    let mut skips = Vec::new();
    let applied = dedupe::apply(&scan, &mut |m| skips.push(m));
    assert!(skips.is_empty(), "{skips:?}");
    assert_eq!(
        dedupe::applied_lines(&scan, &applied),
        [
            "hardlinked 14/14 shared-store duplicate(s) and 1/1 cross-repo / per-repo duplicate(s); ~47,000 bytes reported reclaimable",
            "left 2 pinned file(s) as-is (other hardlinks keep their inodes alive)",
        ]
    );
    assert_eq!(
        ino(&t.root.join(format!("models--org--a/blobs/{sx}"))),
        ino(&store)
    );
    assert_eq!(
        ino(&t.root.join(format!("models--org--r11/blobs/{sx}"))),
        ino(&store)
    );
    assert_eq!(ino(&pinned), pinned_ino, "pinned blobs are never replaced");
    let z1 = t.root.join("models--org--a/blobs/zz1");
    assert_eq!(ino(&t.root.join("models--org--b/blobs/zz2")), ino(&z1));
    assert_ne!(ino(&t.root.join("models--org--c/blobs/zz3")), ino(&z1));
    // Snapshot symlinks still resolve, and no temp names are left behind.
    let snap = t.root.join("models--org--a/snapshots/rev/model.bin");
    assert_eq!(fs::read(snap).unwrap(), vec![b'x'; 3000]);
    for entry in fs::read_dir(t.root.join("models--org--b/blobs")).unwrap() {
        let name = entry.unwrap().file_name();
        assert!(!name.to_string_lossy().ends_with(".dedupe-tmp"));
    }

    // A second pass only sees the pinned files: nothing left to reclaim.
    let again = dedupe::scan(&t.root).unwrap();
    assert_eq!(again.reclaim() + again.group_reclaim(), 0);
    let applied = dedupe::apply(&again, &mut |_| {});
    assert_eq!(applied.shared, (0, 0));
    assert_eq!(applied.groups, (0, 0));
}

#[test]
fn missing_cache_and_empty_cache() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("nope");
    let e = dedupe::scan(&PathBuf::from(format!("{}/", missing.display()))).unwrap_err();
    assert_eq!(
        e.to_string(),
        format!("Hugging Face cache not found at {}", missing.display())
    );
    let scan = dedupe::scan(dir.path()).unwrap();
    assert!(scan.is_clean());
    let lines = dedupe::report_lines(&scan, false);
    assert_eq!(
        lines[1],
        "no shared blob store found (empty cache or a huggingface_hub older than v1.32)"
    );
    assert_eq!(
        lines.last().unwrap(),
        "tip: pf seed --from-cache seeds cached models straight from the cache with 0 extra disk"
    );
}

#[test]
fn only_same_sized_blobs_are_read() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let unique = write(&root.join("models--o--a/blobs/u1"), &[1; 10]);
    write(&root.join("models--o--a/blobs/w1"), &[2; 20]);
    let same_b = write(&root.join("models--o--b/blobs/w2"), &[3; 20]);
    for p in [&unique, &same_b] {
        fs::set_permissions(p, fs::Permissions::from_mode(0o000)).unwrap();
    }
    if fs::read(&same_b).is_ok() {
        return; // running as root: permissions do not stop reads, nothing to check
    }
    let scan = dedupe::scan(root).unwrap();
    // The unique-sized unreadable blob is never opened; the same-sized one is, and is reported.
    assert_eq!(
        scan.errors,
        [format!(
            "models--o--b: [Errno 13] Permission denied: '{}'",
            same_b.display()
        )]
    );
    assert!(scan.is_clean());
    let lines = dedupe::report_lines(&scan, false);
    assert!(lines.contains(&"unreadable: 1".to_string()));
}

#[test]
fn apply_skips_blobs_that_changed_after_the_scan() {
    let t = tree();
    let sx = &t.sx;
    let blob = |r: &str| t.root.join(format!("models--org--{r}/blobs/{sx}"));
    let scan = dedupe::scan(&t.root).unwrap();
    // After the scan: one blob rewritten (same size, new mtime), one gains a hardlink, and one has a
    // file sitting on its temp name.
    let changed = blob("r00");
    fs::write(&changed, vec![b'q'; 3000]).unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    fs::File::options()
        .write(true)
        .open(&changed)
        .unwrap()
        .set_modified(later)
        .unwrap();
    fs::hard_link(blob("r01"), t.root.join("pinned-later")).unwrap();
    let tmp = t
        .root
        .join(format!("models--org--r02/blobs/{sx}.dedupe-tmp"));
    write(&tmp, b"not ours");
    let (r00, r01, r02) = (ino(&changed), ino(&blob("r01")), ino(&blob("r02")));

    let mut skips = Vec::new();
    let applied = dedupe::apply(&scan, &mut |m| skips.push(m));
    assert_eq!(applied.shared, (11, 14), "{skips:?}");
    assert_eq!(skips.len(), 3, "{skips:?}");
    assert!(skips[0].ends_with("changed since the scan"), "{skips:?}");
    assert!(skips[1].ends_with("another hardlink now keeps it (pinned)"));
    assert!(skips[2].ends_with("is in the way; remove it and run again"));
    assert_eq!(ino(&changed), r00);
    assert_eq!(fs::read(&changed).unwrap(), vec![b'q'; 3000]);
    assert_eq!(ino(&blob("r01")), r01);
    assert_eq!(ino(&blob("r02")), r02);
    assert_eq!(fs::read(&tmp).unwrap(), b"not ours");
}
