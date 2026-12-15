//! A lower-priority fetch must not evict a completed higher-priority holding (upstream #397). Ports the
//! Python client's tests/fleet_priority.py: every case goes through `decide` with hand-built records.

#![cfg(feature = "torrent")]
#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use std::path::Path;

use pirateface::fleet::{HeldFile, Plan, PlanFile, PlanModel, decide};

fn file(path: &str, root: &str, size: i64) -> PlanFile {
    PlanFile {
        path: path.into(),
        file_root: root.into(),
        size_bytes: size,
        seeders: 0,
        leechers: 0,
    }
}

fn model(name: &str) -> PlanModel {
    PlanModel {
        repo_id: name.into(),
        infohash: name.into(),
        reason: String::new(),
        files: vec![file("weights", name, 10)],
    }
}

fn held_entry(name: &str, size: i64, partial: bool) -> HeldFile {
    HeldFile {
        path: "weights".into(),
        file_root: name.into(),
        infohash: name.into(),
        repo_id: name.into(),
        torrent_name: name.into(),
        size_bytes: size,
        partial,
    }
}

/// A complete 10-byte held file named `name`, on disk.
fn held(root: &Path, name: &str) -> HeldFile {
    std::fs::create_dir_all(root.join(name)).unwrap();
    std::fs::write(root.join(name).join("weights"), [b'x'; 10]).unwrap();
    held_entry(name, 10, false)
}

fn plan(budget: i64, models: Vec<PlanModel>, evict: &[&str]) -> Plan {
    Plan {
        budget_bytes: budget,
        allocated_bytes: 0,
        models,
        evict: evict.iter().map(|s| (*s).to_owned()).collect(),
    }
}

fn job_repos(d: &pirateface::fleet::Decision) -> Vec<&str> {
    d.jobs.iter().map(|j| j.model.repo_id.as_str()).collect()
}

#[test]
fn lower_priority_fetch_preserves_higher_priority_holding() {
    let dir = tempfile::tempdir().unwrap();
    let first = held(dir.path(), "first");
    let p = plan(10, vec![model("first"), model("second")], &["first"]);
    let d = decide(&p, &[first], 10, dir.path());
    assert!(d.evictions.is_empty());
    assert!(d.jobs.is_empty());
    assert_eq!(d.skipped.len(), 1);
}

#[test]
fn higher_priority_fetch_can_evict_lower_priority_holding() {
    let dir = tempfile::tempdir().unwrap();
    let second = held(dir.path(), "second");
    let p = plan(10, vec![model("first"), model("second")], &["second"]);
    let d = decide(&p, std::slice::from_ref(&second), 10, dir.path());
    assert_eq!(d.evictions, vec![second]);
    assert_eq!(job_repos(&d), ["first"]);
}

#[test]
fn a_model_keeps_its_other_completed_files() {
    let dir = tempfile::tempdir().unwrap();
    let first = held(dir.path(), "first");
    let mut m = model("first");
    m.files = vec![file("extra", "extra", 10)];
    let d = decide(&plan(10, vec![m], &["first"]), &[first], 10, dir.path());
    assert!(d.evictions.is_empty());
    assert!(d.jobs.is_empty());
}

#[test]
fn unlisted_holding_remains_evictable() {
    let dir = tempfile::tempdir().unwrap();
    let old = held(dir.path(), "old");
    let d = decide(
        &plan(10, vec![model("first")], &["old"]),
        std::slice::from_ref(&old),
        10,
        dir.path(),
    );
    assert_eq!(d.evictions, vec![old]);
    assert_eq!(job_repos(&d), ["first"]);
}

#[test]
fn an_incomplete_file_can_still_be_replaced() {
    let dir = tempfile::tempdir().unwrap();
    held(dir.path(), "first");
    std::fs::write(dir.path().join("first").join("weights"), [b'x'; 5]).unwrap();
    let partial = held_entry("first", 5, true);
    let d = decide(
        &plan(10, vec![model("first")], &["first"]),
        std::slice::from_ref(&partial),
        10,
        dir.path(),
    );
    assert_eq!(d.evictions, vec![partial]);
    assert_eq!(job_repos(&d), ["first"]);
}

#[test]
fn oversized_download_does_not_evict_anything() {
    let dir = tempfile::tempdir().unwrap();
    let old = held(dir.path(), "old");
    let d = decide(
        &plan(5, vec![model("first")], &["old"]),
        &[old],
        5,
        dir.path(),
    );
    assert!(d.evictions.is_empty());
    assert!(d.jobs.is_empty());
}
