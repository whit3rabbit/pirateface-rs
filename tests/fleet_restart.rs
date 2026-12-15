//! A Smart Seeding cycle after a restart: held torrents join the session before any fetch (upstream
//! #405), and the manifest is saved after each fetch, so a restart mid-cycle keeps what earlier fetches
//! placed (upstream #401).

#![cfg(feature = "torrent")]
#![allow(clippy::unwrap_used)] // panics are the failure signal in tests

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pirateface::fleet::{
    Engine, FetchError, Fetched, HeldFile, Live, Msg, Plan, PlanFile, PlanModel, Sink, Store,
    apply_once,
};

/// Records each call in order. `fetch` also records what the manifest on disk held at that moment.
struct Recorder {
    dir: PathBuf,
    calls: Mutex<Vec<String>>,
    /// `seed_held` reports this failure each time it is called.
    seed_fails: Option<String>,
}

impl Engine for Recorder {
    async fn fetch(
        &self,
        model: &PlanModel,
        files: &[PlanFile],
        _held: &[HeldFile],
    ) -> Result<Fetched, FetchError> {
        let mut on_disk = Store::new(&self.dir);
        on_disk.load().unwrap();
        let saved: Vec<String> = on_disk.entries.iter().map(|e| e.path.clone()).collect();
        self.calls.lock().unwrap().push(format!(
            "fetch {} (manifest: {})",
            model.repo_id,
            saved.join(",")
        ));
        let name = model.repo_id.replace('/', "-");
        for f in files {
            let p = self.dir.join(&name).join(&f.path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, vec![1u8; f.size_bytes as usize]).unwrap();
        }
        Ok(Fetched {
            torrent_name: name,
            placed: files.to_vec(),
        })
    }

    async fn release(&self, _infohash: &str) -> pirateface::Result<()> {
        Ok(())
    }

    async fn seed_held(&self, held: &[HeldFile]) -> Vec<String> {
        let mut hashes: Vec<&str> = held.iter().map(|e| e.infohash.as_str()).collect();
        hashes.dedup();
        self.calls
            .lock()
            .unwrap()
            .push(format!("seed {}", hashes.join(",")));
        self.seed_fails.iter().cloned().collect()
    }

    fn live(&self, _entries: &[HeldFile], _plan: Option<&Plan>) -> Live {
        Live::default()
    }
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

/// A manifest with one complete held file on disk, as a restarted node finds it.
fn restarted(dir: &Path) -> Store {
    let p = dir.join("o-held").join("w");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, [1u8; 10]).unwrap();
    let mut held = Store::new(dir);
    held.entries.push(HeldFile {
        path: "w".into(),
        file_root: "root-w".into(),
        infohash: "h0".into(),
        repo_id: "o/held".into(),
        torrent_name: "o-held".into(),
        size_bytes: 10,
        partial: false,
    });
    held.save().unwrap();
    held
}

fn sink() -> (Sink, Arc<Mutex<Vec<String>>>) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let l = lines.clone();
    let sink: Sink = Arc::new(move |m| {
        if let Msg::Out(s) | Msg::Err(s) = m {
            l.lock().unwrap().push(s);
        }
    });
    (sink, lines)
}

#[tokio::test]
async fn held_torrents_are_seeded_before_any_fetch_and_each_fetch_is_saved() {
    let dir = tempfile::tempdir().unwrap();
    let mut held = restarted(dir.path());
    let engine = Recorder {
        dir: dir.path().to_path_buf(),
        calls: Mutex::new(Vec::new()),
        seed_fails: None,
    };
    let plan = Plan {
        budget_bytes: 100,
        allocated_bytes: 60,
        models: vec![
            model("o/held", "h0", vec![file("w", 10)]),
            model("o/a", "h1", vec![file("x", 20)]),
            model("o/b", "h2", vec![file("y", 30)]),
        ],
        evict: Vec::new(),
    };
    let (sink, _) = sink();
    apply_once(&engine, 100, &plan, &mut held, &sink)
        .await
        .unwrap();
    assert_eq!(
        *engine.calls.lock().unwrap(),
        vec![
            "seed h0",
            "fetch o/a (manifest: w)",
            "fetch o/b (manifest: w,x)",
            "seed h0,h1,h2",
        ]
    );
}

#[tokio::test]
async fn a_held_torrent_that_cannot_start_is_reported_once_a_cycle() {
    let dir = tempfile::tempdir().unwrap();
    let mut held = restarted(dir.path());
    let engine = Recorder {
        dir: dir.path().to_path_buf(),
        calls: Mutex::new(Vec::new()),
        seed_fails: Some("o/held: no .torrent".into()),
    };
    let plan = Plan {
        budget_bytes: 100,
        allocated_bytes: 10,
        models: vec![model("o/held", "h0", vec![file("w", 10)])],
        evict: Vec::new(),
    };
    let (sink, lines) = sink();
    apply_once(&engine, 100, &plan, &mut held, &sink)
        .await
        .unwrap();
    assert_eq!(
        *lines.lock().unwrap(),
        vec![
            "[pirateface] smart-seed: o/held: no .torrent; its held files are kept, asking again later"
        ]
    );
}
