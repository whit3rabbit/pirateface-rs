//! One Smart Seeding cycle (`apply_once`) against a fake engine: what is fetched, evicted, recorded and
//! printed, and that nothing outside the Smart Seeding directory is ever removed. Plus the loop's pacing.

#![cfg(feature = "torrent")]
#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pirateface::fleet::runner::{BACKOFF_CAP, BACKOFF_START, POLL, jittered};
use pirateface::fleet::{
    Backoff, Engine, FetchError, Fetched, HeldFile, Live, Msg, Plan, PlanFile, PlanModel, Sink,
    Store, apply_once,
};

struct Fake {
    dir: PathBuf,
    /// Repos whose fetch stalls after the first file (the second is left partly written).
    stall: Vec<String>,
    released: Mutex<Vec<String>>,
    /// `release` fails: the session may still be serving the torrent.
    stuck: bool,
}

fn place(dir: &Path, name: &str, path: &str, len: usize) {
    let p = dir.join(name).join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, vec![1u8; len]).unwrap();
}

impl Engine for Fake {
    async fn fetch(
        &self,
        model: &PlanModel,
        files: &[PlanFile],
        _held: &[HeldFile],
    ) -> Result<Fetched, FetchError> {
        let name = format!("t-{}", model.repo_id.replace('/', "-"));
        if self.stall.contains(&model.repo_id) {
            place(
                &self.dir,
                &name,
                &files[0].path,
                files[0].size_bytes as usize,
            );
            place(&self.dir, &name, &files[1].path, 2);
            return Err(FetchError {
                message: format!(
                    "{}: stalled for 60s; 1 of 2 files are on disk",
                    model.repo_id
                ),
                torrent_name: Some(name),
                placed: vec![files[0].clone()],
                partials: vec![(files[1].clone(), 2)],
            });
        }
        for f in files {
            place(&self.dir, &name, &f.path, f.size_bytes as usize);
        }
        Ok(Fetched {
            torrent_name: name,
            placed: files.to_vec(),
        })
    }

    async fn release(&self, infohash: &str) -> pirateface::Result<()> {
        if self.stuck {
            return Err(pirateface::Error::Unavailable(
                "swarm: delete failed".into(),
            ));
        }
        self.released.lock().unwrap().push(infohash.into());
        Ok(())
    }

    async fn seed_held(&self, _held: &[HeldFile]) -> Vec<String> {
        Vec::new()
    }

    fn live(&self, _entries: &[HeldFile], _plan: Option<&Plan>) -> Live {
        Live::default()
    }
}

fn fake(dir: &Path, stall: &[&str]) -> Fake {
    Fake {
        dir: dir.to_path_buf(),
        stall: stall.iter().map(|s| s.to_string()).collect(),
        released: Mutex::new(Vec::new()),
        stuck: false,
    }
}

fn capture() -> (Sink, Arc<Mutex<Vec<String>>>) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let l = lines.clone();
    let sink: Sink = Arc::new(move |m| {
        if let Msg::Out(s) | Msg::Err(s) = m {
            l.lock().unwrap().push(s);
        }
    });
    (sink, lines)
}

fn file(path: &str, size: i64) -> PlanFile {
    PlanFile {
        path: path.into(),
        file_root: format!("root-{path}"),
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
        budget_bytes: 100,
        allocated_bytes: 100,
        models,
        evict: evict.iter().map(|s| s.to_string()).collect(),
    }
}

fn saved(dir: &Path) -> Vec<HeldFile> {
    let mut s = Store::new(dir);
    s.load().unwrap();
    s.entries
}

#[tokio::test]
async fn fetches_records_and_saves() {
    let dir = tempfile::tempdir().unwrap();
    let engine = fake(dir.path(), &[]);
    let (sink, lines) = capture();
    let mut held = Store::new(dir.path());
    let p = plan(
        vec![
            model("o/a", "h1", vec![file("x", 30), file("y", 30)]),
            model("o/b", "h2", vec![file("z", 50)]),
        ],
        &[],
    );
    apply_once(&engine, 100, &p, &mut held, &sink)
        .await
        .unwrap();
    let entries = saved(dir.path());
    assert_eq!(entries, held.entries);
    let got: Vec<_> = entries
        .iter()
        .map(|e| (e.path.as_str(), e.torrent_name.as_str()))
        .collect();
    assert_eq!(got, vec![("x", "t-o-a"), ("y", "t-o-a")]);
    assert_eq!(
        *lines.lock().unwrap(),
        vec![
            "[pirateface] smart-seed: skipped o/b z: needs 50 bytes and only 40 are left in the budget"
        ]
    );
    assert_eq!(
        held.held_roots(),
        vec!["root-x".to_string(), "root-y".to_string()]
    );
}

#[tokio::test]
async fn evicts_named_files_inside_only_to_make_room() {
    let dir = tempfile::tempdir().unwrap();
    let engine = fake(dir.path(), &[]);
    let (sink, lines) = capture();
    let mut held = Store::new(dir.path());
    // Hold two old files, one of them named for eviction.
    let old = plan(
        vec![model("o/old", "h0", vec![file("k", 40), file("e", 40)])],
        &[],
    );
    apply_once(&engine, 100, &old, &mut held, &sink)
        .await
        .unwrap();
    assert_eq!(held.entries.len(), 2);
    lines.lock().unwrap().clear();
    let next = plan(vec![model("o/new", "h1", vec![file("n", 50)])], &["h0/e"]);
    apply_once(&engine, 100, &next, &mut held, &sink)
        .await
        .unwrap();
    assert!(dir.path().join("t-o-old/k").exists());
    assert!(!dir.path().join("t-o-old/e").exists());
    assert!(dir.path().join("t-o-new/n").exists());
    assert_eq!(
        *lines.lock().unwrap(),
        vec!["[pirateface] smart-seed: evicted o/old e (0.00 GB)"]
    );
    assert_eq!(*engine.released.lock().unwrap(), vec!["h0".to_string()]);
    let paths: Vec<_> = saved(dir.path()).into_iter().map(|e| e.path).collect();
    assert_eq!(paths, vec!["k", "n"]);
}

/// A torrent the engine could not take out of the session keeps its file: deleting it would leave the
/// session serving a file that is gone.
#[tokio::test]
async fn a_failed_release_keeps_the_file_and_its_entry() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = fake(dir.path(), &[]);
    let (sink, _lines) = capture();
    let mut held = Store::new(dir.path());
    let old = plan(
        vec![model("o/old", "h0", vec![file("k", 40), file("e", 40)])],
        &[],
    );
    apply_once(&engine, 100, &old, &mut held, &sink)
        .await
        .unwrap();
    engine.stuck = true;
    let next = plan(vec![model("o/new", "h1", vec![file("n", 50)])], &["h0/e"]);
    assert!(
        apply_once(&engine, 100, &next, &mut held, &sink)
            .await
            .is_err()
    );
    assert!(dir.path().join("t-o-old/e").exists());
    let paths: Vec<_> = held.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, ["k", "e"]);
}

#[tokio::test]
async fn a_tampered_manifest_cannot_delete_outside_the_directory() {
    let root = tempfile::tempdir().unwrap();
    let fleet = root.path().join("fleet");
    std::fs::create_dir_all(&fleet).unwrap();
    let victim = root.path().join("victim.bin");
    std::fs::write(&victim, vec![0u8; 80]).unwrap();
    // Only the symlink case (Unix) adds a second entry.
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut bad = vec![HeldFile {
        path: "victim.bin".into(),
        file_root: "r".into(),
        infohash: "h9".into(),
        repo_id: "o/x".into(),
        torrent_name: "..".into(),
        size_bytes: 80,
        partial: false,
    }];
    #[cfg(unix)]
    {
        std::fs::create_dir_all(fleet.join("t")).unwrap();
        std::os::unix::fs::symlink(&victim, fleet.join("t/link.bin")).unwrap();
        bad.push(HeldFile {
            path: "link.bin".into(),
            torrent_name: "t".into(),
            ..bad[0].clone()
        });
    }
    let mut held = Store::new(&fleet);
    held.entries = bad;
    held.save().unwrap();
    held.load().unwrap();
    let engine = fake(&fleet, &[]);
    let (sink, lines) = capture();
    let p = plan(
        vec![model("o/new", "h1", vec![file("n", 90)])],
        &["h9", "r"],
    );
    apply_once(&engine, 100, &p, &mut held, &sink)
        .await
        .unwrap();
    assert!(victim.exists());
    assert_eq!(std::fs::metadata(&victim).unwrap().len(), 80);
    // Neither entry resolves inside, so both were pruned, counted nothing, and the new file fits.
    assert!(
        lines.lock().unwrap().is_empty(),
        "{:?}",
        lines.lock().unwrap()
    );
    let paths: Vec<_> = saved(&fleet).into_iter().map(|e| e.path).collect();
    assert_eq!(paths, vec!["n"]);
}

#[tokio::test]
async fn a_stalled_fetch_keeps_what_arrived() {
    let dir = tempfile::tempdir().unwrap();
    let engine = fake(dir.path(), &["o/slow"]);
    let (sink, lines) = capture();
    let mut held = Store::new(dir.path());
    let p = plan(
        vec![model("o/slow", "h1", vec![file("a", 10), file("b", 10)])],
        &[],
    );
    apply_once(&engine, 100, &p, &mut held, &sink)
        .await
        .unwrap();
    assert_eq!(
        *lines.lock().unwrap(),
        vec![
            "[pirateface] smart-seed: o/slow: stalled for 60s; 1 of 2 files are on disk; its held files are kept, asking again later"
        ]
    );
    let entries = saved(dir.path());
    let got: Vec<_> = entries
        .iter()
        .map(|e| (e.path.as_str(), e.partial, e.size_bytes))
        .collect();
    assert_eq!(got, vec![("a", false, 10), ("b", true, 2)]);
    // The partial is not reported as held, so the plan asks for it again.
    assert_eq!(held.held_roots(), vec!["root-a".to_string()]);
}

#[tokio::test]
async fn files_deleted_by_hand_are_pruned() {
    let dir = tempfile::tempdir().unwrap();
    let engine = fake(dir.path(), &[]);
    let (sink, _) = capture();
    let mut held = Store::new(dir.path());
    let p = plan(vec![model("o/a", "h1", vec![file("x", 10)])], &[]);
    apply_once(&engine, 100, &p, &mut held, &sink)
        .await
        .unwrap();
    std::fs::remove_file(dir.path().join("t-o-a/x")).unwrap();
    let empty = plan(vec![], &[]);
    apply_once(&engine, 100, &empty, &mut held, &sink)
        .await
        .unwrap();
    assert!(saved(dir.path()).is_empty());
}

#[test]
fn backoff_doubles_to_the_cap_and_resets() {
    let mut b = Backoff::default();
    let waits: Vec<u64> = (0..7).map(|_| b.fail().as_secs()).collect();
    assert_eq!(waits, vec![60, 120, 240, 480, 960, 1800, 1800]);
    b.reset();
    assert_eq!(b.fail(), BACKOFF_START);
    assert_eq!(BACKOFF_CAP, Duration::from_secs(1800));
}

#[test]
fn polls_every_45_minutes_give_or_take_a_quarter() {
    assert_eq!(POLL, Duration::from_secs(2700));
    assert_eq!(jittered(0.0), Duration::from_secs(2025));
    assert_eq!(jittered(0.5), Duration::from_secs(2700));
    assert_eq!(jittered(1.0), Duration::from_secs(3375));
    assert_eq!(jittered(7.0), Duration::from_secs(3375));
}

#[test]
fn default_dir_is_fleet_under_the_cache() {
    let mut c = pirateface::Config::from_env().unwrap();
    c.cache_dir = PathBuf::from("/cache/pf");
    assert_eq!(
        pirateface::fleet::fleet_dir(&c, None),
        PathBuf::from("/cache/pf/fleet")
    );
    assert_eq!(
        pirateface::fleet::fleet_dir(&c, Some(Path::new("here"))),
        PathBuf::from("here")
    );
}

/// Two torrents of one name (an old revision and its rebuild) can hold the same file. Evicting one
/// must keep the file the other still seeds.
#[tokio::test]
async fn evicting_one_torrent_keeps_a_file_another_still_holds() {
    let dir = tempfile::tempdir().unwrap();
    let engine = fake(dir.path(), &[]);
    let (sink, _lines) = capture();
    let mut held = Store::new(dir.path());
    place(dir.path(), "t-o-m", "w", 40);
    for infohash in ["h0", "h1"] {
        held.entries.push(HeldFile {
            path: "w".into(),
            file_root: format!("root-{infohash}"),
            infohash: infohash.into(),
            repo_id: "o/m".into(),
            torrent_name: "t-o-m".into(),
            size_bytes: 40,
            partial: false,
        });
    }
    let next = plan(vec![model("o/x", "h2", vec![file("n", 50)])], &["h0/w"]);
    apply_once(&engine, 100, &next, &mut held, &sink)
        .await
        .unwrap();
    assert!(dir.path().join("t-o-m/w").exists(), "h1 still seeds it");
    let hashes: Vec<_> = held.entries.iter().map(|e| e.infohash.as_str()).collect();
    assert!(
        !hashes.contains(&"h0") && hashes.contains(&"h1"),
        "{hashes:?}"
    );
}
