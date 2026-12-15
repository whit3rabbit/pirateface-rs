//! Smart Seeding budget accounting and eviction choice (`fleet::decide`), the Python `apply.decide` rules.

#![cfg(feature = "torrent")]
#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use std::path::Path;

use pirateface::fleet::{HeldFile, Plan, PlanFile, PlanModel, decide};

fn file(path: &str, size: i64) -> PlanFile {
    PlanFile {
        path: path.into(),
        file_root: String::new(),
        size_bytes: size,
        seeders: 0,
        leechers: 0,
    }
}

fn model(repo: &str, infohash: &str, files: Vec<PlanFile>) -> PlanModel {
    PlanModel {
        repo_id: repo.into(),
        infohash: infohash.into(),
        reason: String::new(),
        files,
    }
}

fn plan(models: Vec<PlanModel>, evict: &[&str]) -> Plan {
    Plan {
        budget_bytes: 0,
        allocated_bytes: 0,
        models,
        evict: evict.iter().map(|s| s.to_string()).collect(),
    }
}

/// A held file of `size` bytes, written to disk so it counts against the budget.
fn held(dir: &Path, infohash: &str, repo: &str, path: &str, size: i64) -> HeldFile {
    let name = format!("t-{infohash}");
    let p = dir.join(&name).join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, vec![0u8; size as usize]).unwrap();
    HeldFile {
        path: path.into(),
        file_root: format!("root-{infohash}-{path}"),
        infohash: infohash.into(),
        repo_id: repo.into(),
        torrent_name: name,
        size_bytes: size,
        partial: false,
    }
}

#[test]
fn packs_files_in_plan_order_within_budget() {
    let dir = tempfile::tempdir().unwrap();
    let p = plan(
        vec![
            model("a/one", "h1", vec![file("x", 40), file("y", 40)]),
            model("a/two", "h2", vec![file("z", 30), file("w", 10)]),
        ],
        &[],
    );
    let d = decide(&p, &[], 100, dir.path());
    assert_eq!(d.jobs.len(), 2);
    assert_eq!(d.jobs[0].files, vec![file("x", 40), file("y", 40)]);
    // z does not fit (80 + 30 > 100) but the smaller w after it still does.
    assert_eq!(d.jobs[1].files, vec![file("w", 10)]);
    assert_eq!(d.skipped.len(), 1);
    assert_eq!(d.skipped[0].path, "z");
    assert_eq!(
        d.skipped[0].reason,
        "needs 30 bytes and only 20 are left in the budget"
    );
    assert!(d.evictions.is_empty());
}

#[test]
fn held_files_count_and_are_not_fetched_again() {
    let dir = tempfile::tempdir().unwrap();
    let h = held(dir.path(), "h1", "a/one", "x", 60);
    let p = plan(
        vec![model("a/one", "h1", vec![file("x", 60), file("y", 50)])],
        &[],
    );
    let d = decide(&p, std::slice::from_ref(&h), 100, dir.path());
    assert!(d.jobs.is_empty());
    assert_eq!(
        d.skipped[0].reason,
        "needs 50 bytes and only 40 are left in the budget"
    );
}

#[test]
fn files_gone_from_disk_count_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = held(dir.path(), "h1", "a/one", "x", 60);
    h.path = "missing".into();
    let p = plan(vec![model("a/two", "h2", vec![file("y", 100)])], &[]);
    let d = decide(&p, &[h], 100, dir.path());
    assert_eq!(d.jobs.len(), 1);
}

#[test]
fn partials_are_fetched_again_and_count_their_bytes_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = held(dir.path(), "h1", "a/one", "x", 30);
    h.partial = true;
    h.size_bytes = 5; // recorded earlier; 30 bytes are on disk now
    let p = plan(vec![model("a/one", "h1", vec![file("x", 60)])], &[]);
    let d = decide(&p, std::slice::from_ref(&h), 80, dir.path());
    assert!(d.jobs.is_empty(), "30 on disk + 60 needed is over 80");
    let d = decide(&p, &[h], 90, dir.path());
    assert_eq!(d.jobs[0].files, vec![file("x", 60)]);
}

#[test]
fn evicts_only_named_entries_and_only_when_needed() {
    let dir = tempfile::tempdir().unwrap();
    let keep = held(dir.path(), "h1", "a/one", "x", 50);
    let named = held(dir.path(), "h2", "a/two", "y", 40);
    let entries = vec![keep.clone(), named.clone()];
    // Room for 10 more: a 10-byte file evicts nothing even though h2 is named.
    let p = plan(vec![model("a/new", "h3", vec![file("n", 10)])], &["h2"]);
    let d = decide(&p, &entries, 100, dir.path());
    assert!(d.evictions.is_empty());
    assert_eq!(d.jobs.len(), 1);
    // A 45-byte file needs h2's 40 bytes.
    let p = plan(vec![model("a/new", "h3", vec![file("n", 45)])], &["h2"]);
    let d = decide(&p, &entries, 100, dir.path());
    assert_eq!(d.evictions, vec![named.clone()]);
    // A 95-byte file would need the unnamed h1 too: skipped, and nothing is evicted for it.
    let p = plan(vec![model("a/new", "h3", vec![file("n", 95)])], &["h2"]);
    let d = decide(&p, &entries, 100, dir.path());
    assert!(d.evictions.is_empty());
    assert!(d.jobs.is_empty());
    assert_eq!(
        d.skipped[0].reason,
        "needs 95 bytes and only 10 are left in the budget"
    );
}

#[test]
fn evict_names_match_by_root_infohash_or_infohash_slash_path() {
    let dir = tempfile::tempdir().unwrap();
    let a = held(dir.path(), "h1", "a/one", "x", 30);
    let b = held(dir.path(), "h2", "a/two", "y", 30);
    let c = held(dir.path(), "h3", "a/three", "z", 30);
    let entries = vec![a.clone(), b.clone(), c.clone()];
    let names = [a.file_root.as_str(), "h2", "h3/z"];
    let p = plan(vec![model("a/new", "h4", vec![file("n", 100)])], &names);
    let d = decide(&p, &entries, 100, dir.path());
    assert_eq!(d.evictions.len(), 3);
}

#[test]
fn least_priority_candidates_go_first() {
    let dir = tempfile::tempdir().unwrap();
    let top = held(dir.path(), "h1", "a/top", "x", 30);
    let last = held(dir.path(), "h2", "a/last", "y", 30);
    let superseded = held(dir.path(), "h9", "a/old", "z", 30);
    let entries = vec![top.clone(), last.clone(), superseded.clone()];
    // The new model ranks first: complete files rank-equal or above the one being fetched are never
    // evicted (upstream #397), so only a higher-priority fetch can take held files down.
    let p = plan(
        vec![
            model("a/new", "h3", vec![file("n", 50)]),
            model("a/top", "h1", vec![file("x", 30)]),
            model("a/last", "h2", vec![file("y", 30)]),
        ],
        &["h1", "h2", "h9"],
    );
    let d = decide(&p, &entries, 100, dir.path());
    // 90 held, 50 needed: two evictions free enough. The superseded file goes first, then the
    // last-ranked held model's; the most-wanted held file survives.
    assert_eq!(d.evictions, vec![superseded, last]);
    assert_eq!(d.jobs.len(), 1);
    assert_eq!(d.jobs[0].model.repo_id, "a/new");
}

#[test]
fn ranks_also_match_by_repo_id() {
    let dir = tempfile::tempdir().unwrap();
    // Held under an older infohash of a repo the plan still ranks first.
    let old_top = held(dir.path(), "h0", "a/top", "x", 50);
    let other = held(dir.path(), "h8", "a/other", "y", 50);
    let p = plan(
        vec![
            model("a/top", "h1", vec![]),
            model("a/new", "h3", vec![file("n", 50)]),
        ],
        &["h0", "h8"],
    );
    let d = decide(&p, &[old_top, other.clone()], 100, dir.path());
    assert_eq!(d.evictions, vec![other]);
}

#[test]
fn evicting_a_grown_partial_frees_what_it_was_counted_as() {
    // A partial recorded at 10 bytes that now has 50 on disk counts 50 against the budget, so evicting
    // it must free 50, not 10.
    let dir = tempfile::tempdir().unwrap();
    let mut partial = held(dir.path(), "hp", "a/old", "p.bin", 50);
    partial.partial = true;
    partial.size_bytes = 10;
    let kept = held(dir.path(), "hk", "a/kept", "k.bin", 40);
    let p = plan(vec![model("a/new", "hn", vec![file("n", 50)])], &["hp"]);
    let d = decide(&p, &[partial.clone(), kept], 100, dir.path());
    assert_eq!(d.evictions, vec![partial]);
    assert_eq!(d.jobs.len(), 1);
    assert!(d.skipped.is_empty(), "{:?}", d.skipped);
}
