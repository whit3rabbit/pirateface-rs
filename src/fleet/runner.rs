//! `pf smart-seed`: the loop. Polls the Smart Seeding plan on a jittered cadence, applies each plan
//! inside the Smart Seeding directory, and seeds what it holds. The first plan fetch is one-shot (a
//! missing or failing endpoint ends the command with a clean error), while a running node backs off on
//! failures, keeps every file it holds and deletes nothing when a fetch fails.

use std::collections::HashSet;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::Client;

use super::apply::decide;
use super::engine::{Engine, LiveEngine, tag};
use super::heartbeat::{self, payload};
use super::plan::{self, Plan};
use super::store::{self, HeldFile, Store};
use super::{Msg, Sink, gb};
use crate::api::SiteClient;
use crate::config::Config;
use crate::error::{Error, Result};

/// The plan is asked again about every 45 minutes, +/- 25% jitter.
pub const POLL: Duration = Duration::from_secs(45 * 60);
pub const JITTER: f64 = 0.25;
/// The first pause after a failed fetch or apply; it doubles up to the cap.
pub const BACKOFF_START: Duration = Duration::from_secs(60);
pub const BACKOFF_CAP: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Bytes pledged.
    pub budget: u64,
    /// The Smart Seeding directory; default `fleet` under the cache directory.
    pub dir: Option<PathBuf>,
    /// Download cap, bytes/s.
    pub max_down: Option<u32>,
    /// Upload cap, bytes/s.
    pub max_up: Option<u32>,
}

/// `--dir` when given, else a dedicated `fleet` subdirectory of the CLI's cache directory.
pub fn fleet_dir(config: &Config, dir: Option<&Path>) -> PathBuf {
    dir.map_or_else(|| config.cache_dir.join("fleet"), Path::to_path_buf)
}

/// The pause after consecutive failures: 60 s, doubling to 30 min, back to 60 s after a success.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backoff(Duration);

impl Default for Backoff {
    fn default() -> Self {
        Backoff(BACKOFF_START)
    }
}

impl Backoff {
    /// The pause for this failure; the next one waits twice as long, up to the cap.
    pub fn fail(&mut self) -> Duration {
        let now = self.0;
        self.0 = (now * 2).min(BACKOFF_CAP);
        now
    }

    pub fn reset(&mut self) {
        self.0 = BACKOFF_START;
    }
}

/// The pause before the next plan, for `unit` uniform in [0, 1].
pub fn jittered(unit: f64) -> Duration {
    POLL.mul_f64(1.0 - JITTER + 2.0 * JITTER * unit.clamp(0.0, 1.0))
}

/// A uniform draw in [0, 1) from the standard library's per-process random hash keys: jitter only
/// spreads nodes apart, it needs no cryptographic quality (and no new dependency).
fn unit_random() -> f64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    h.write_u128(nanos);
    (h.finish() >> 11) as f64 / (1u64 << 53) as f64
}

fn out(sink: &Sink, line: String) {
    sink(Msg::Out(line));
}

/// One plan applied: prune entries whose files are gone, evict only what frees space for named
/// higher-priority files, seed what is held, fetch the missing files, record what was placed, and save
/// the manifest after each fetch.
pub async fn apply_once<E: Engine>(
    engine: &E,
    budget: u64,
    plan: &Plan,
    held: &mut Store,
    sink: &Sink,
) -> Result<()> {
    let dir = held.fleet_dir.clone();
    held.entries.retain(|e| store::on_disk(&dir, e));
    let decision = decide(plan, &held.entries, budget, &dir);
    for entry in &decision.evictions {
        evict(engine, entry, held, sink).await?;
    }
    // Held torrents join the session before any fetch: after a restart the node seeds what it holds
    // at once, not only after a cycle of fetches that can last hours (upstream #405).
    let mut told = HashSet::new();
    seed_held(engine, held, sink, &mut told).await;
    for job in &decision.jobs {
        fetch(engine, &job.model, &job.files, held, sink).await;
        // A fetch can take hours: a restart must not lose what earlier ones placed (upstream #401).
        held.save()?;
    }
    for s in &decision.skipped {
        out(
            sink,
            tag(format!("skipped {} {}: {}", s.repo_id, s.path, s.reason)),
        );
    }
    // Again for torrents a failed fetch dropped from the session; a failure is reported once a cycle.
    seed_held(engine, held, sink, &mut told).await;
    held.save()
}

async fn seed_held<E: Engine>(engine: &E, held: &Store, sink: &Sink, told: &mut HashSet<String>) {
    for why in engine.seed_held(&held.entries).await {
        if told.insert(why.clone()) {
            out(
                sink,
                tag(format!(
                    "{why}; its held files are kept, asking again later"
                )),
            );
        }
    }
}

/// Delete one held file the plan named for eviction: only files this command placed, only inside the
/// Smart Seeding directory. The torrent leaves the session first, so the engine never serves a file
/// that is gone; its other held files are seeded again at the end of the cycle. A torrent that could
/// not leave keeps the file and its entry.
async fn evict<E: Engine>(
    engine: &E,
    entry: &HeldFile,
    held: &mut Store,
    sink: &Sink,
) -> Result<()> {
    engine.release(&entry.infohash).await.map_err(|e| {
        Error::Other(format!(
            "could not stop seeding {} before evicting {} ({e})",
            entry.repo_id, entry.path
        ))
    })?;
    if let Some(i) = held.entries.iter().position(|e| e == entry) {
        held.entries.remove(i);
    }
    // Entries from before per-torrent folders: two torrents of one name (an old revision and its
    // rebuild) wrote the same folder, so another held torrent can be seeding this very file. Then only
    // this entry goes, the file stays.
    let path = store::file_path(&held.fleet_dir, entry);
    let shared = held
        .entries
        .iter()
        .any(|e| e.infohash != entry.infohash && store::file_path(&held.fleet_dir, e) == path);
    if !shared && store::remove(&held.fleet_dir, entry)? {
        out(
            sink,
            tag(format!(
                "evicted {} {} ({})",
                entry.repo_id,
                entry.path,
                gb(entry.size_bytes)
            )),
        );
    }
    Ok(())
}

/// Download one model's missing files, then record them. Files that arrived are recorded even when the
/// rest did not: whole ones as held, partly written ones as partials, so the budget counts them.
async fn fetch<E: Engine>(
    engine: &E,
    model: &plan::PlanModel,
    files: &[plan::PlanFile],
    held: &mut Store,
    sink: &Sink,
) {
    let (name, placed, partials) = match engine.fetch(model, files, &held.entries).await {
        Ok(f) => (Some(f.torrent_name), f.placed, Vec::new()),
        Err(e) => {
            out(
                sink,
                tag(format!(
                    "{}; its held files are kept, asking again later",
                    e.message
                )),
            );
            (e.torrent_name, e.placed, e.partials)
        }
    };
    let Some(name) = name else {
        return;
    };
    let record = placed
        .into_iter()
        .map(|f| (f.size_bytes, f, false))
        .chain(partials.into_iter().map(|(f, actual)| (actual, f, true)));
    for (size_bytes, file, partial) in record {
        held.entries
            .retain(|e| !(e.infohash == model.infohash && e.path == file.path));
        held.entries.push(HeldFile {
            path: file.path,
            file_root: file.file_root,
            infohash: model.infohash.clone(),
            repo_id: model.repo_id.clone(),
            torrent_name: name.clone(),
            size_bytes,
            partial,
        });
    }
}

/// What the background beat reads: the held files and the current plan, updated by the loop.
#[derive(Default)]
struct Shared {
    entries: Mutex<Vec<HeldFile>>,
    plan: Mutex<Option<Plan>>,
}

impl Shared {
    fn set_entries(&self, entries: &[HeldFile]) {
        if let Ok(mut e) = self.entries.lock() {
            *e = entries.to_vec();
        }
    }
}

async fn beat<E: Engine>(http: &Client, api: &str, budget: u64, shared: &Shared, engine: &E) {
    let entries = shared
        .entries
        .lock()
        .map(|e| heartbeat::complete(&e))
        .unwrap_or_default();
    let plan = shared.plan.lock().ok().and_then(|p| p.clone());
    let live = engine.live(&entries, plan.as_ref());
    let body = payload(budget, &entries, &live);
    let key = crate::account::read_key();
    heartbeat::send(http, api, key.as_deref(), &body).await;
}

/// Aborts the background beat when the command ends (a library caller's runtime outlives it).
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Run Smart Seeding until the process is stopped. Returns only when it cannot start: the directory
/// or its manifest cannot be used, or the first plan is unavailable.
pub async fn run(mut config: Config, opts: Options, sink: Sink) -> Result<Infallible> {
    if let Some(d) = opts.max_down {
        config.download_rate = d;
    }
    if let Some(u) = opts.max_up {
        config.upload_rate = u;
    }
    let dir = fleet_dir(&config, opts.dir.as_deref());
    let mut held = Store::new(&dir);
    std::fs::create_dir_all(&dir)
        .map_err(|e| Error::io(&dir, e))
        .and_then(|()| held.load())
        .map_err(|e| {
            Error::Other(format!(
                "could not use the Smart Seeding directory {}: {e}",
                dir.display()
            ))
        })?;
    let budget = opts.budget;
    let config = Arc::new(config);
    let http = crate::net::site_client()?;
    let site = Arc::new(SiteClient::new(&config)?);
    let engine = Arc::new(LiveEngine::new(
        config.clone(),
        dir.clone(),
        site,
        sink.clone(),
    ));
    let shared = Arc::new(Shared::default());
    shared.set_entries(&held.entries);
    beat(&http, &config.api, budget, &shared, engine.as_ref()).await; // the first beat, before the first plan
    let _ticker = AbortOnDrop(tokio::spawn({
        let (http, api, shared, engine) = (
            http.clone(),
            config.api.clone(),
            shared.clone(),
            engine.clone(),
        );
        async move {
            loop {
                tokio::time::sleep(heartbeat::INTERVAL).await;
                beat(&http, &api, budget, &shared, engine.as_ref()).await;
            }
        }
    }));
    let mut current = plan::fetch(&http, &config.api, budget, &held.held_roots()).await?;
    if let Ok(mut p) = shared.plan.lock() {
        *p = Some(current.clone());
    }
    let budget_shown = gb(i64::try_from(budget).unwrap_or(i64::MAX));
    out(
        &sink,
        format!(
            "    smart-seed  pledged {budget_shown} in {}",
            dir.display()
        ),
    );
    out(
        &sink,
        format!(
            "    plan        {} models, {} allocated",
            current.models.len(),
            gb(current.allocated_bytes)
        ),
    );
    out(
        &sink,
        format!("    holding     {} files", held.entries.len()),
    );
    let mut backoff = Backoff::default();
    loop {
        let step = match apply_once(engine.as_ref(), budget, &current, &mut held, &sink).await {
            Ok(()) => plan::fetch(&http, &config.api, budget, &held.held_roots()).await,
            Err(e) => Err(e),
        };
        shared.set_entries(&held.entries);
        match step {
            Err(e) => {
                // An outage or a local failure (disk, manifest): every held file is kept.
                let wait = backoff.fail();
                sink(Msg::Err(tag(format!(
                    "{e}; what is held stays seeded. Asking again in {} s.",
                    wait.as_secs()
                ))));
                tokio::time::sleep(wait).await;
            }
            Ok(next) => {
                backoff.reset();
                current = next;
                if let Ok(mut p) = shared.plan.lock() {
                    *p = Some(current.clone()); // the next beat sees the new plan's in-flight files
                }
                beat(&http, &config.api, budget, &shared, engine.as_ref()).await; // a beat after every rotation
                tokio::time::sleep(jittered(unit_random())).await;
            }
        }
    }
}
