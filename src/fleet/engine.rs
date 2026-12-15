//! Downloading a plan's files with the in-process engine (librqbit), aimed at the Smart Seeding
//! directory. Each model's torrent is added once with its file list refused or accepted exactly as a
//! listed torrent's would be, only the selected files are wanted, and the torrent stays in the session
//! so it seeds what was downloaded. Pieces are checked against the torrent's v1 piece hashes by the
//! engine before a file counts as complete.
//!
//! librqbit joins hybrid torrents by their v1 infohash: a plan entry with a 64-hex infohash is joined
//! only when the site's .torrent for the repo carries that v2 hash (and so its v1); a v2-only swarm is
//! skipped with a message, never faked.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use librqbit::api::TorrentIdOrHash;
use librqbit::{AddTorrent, AddTorrentOptions, AddTorrentResponse, ManagedTorrent};
use tokio::sync::OnceCell;

use super::heartbeat::Live;
use super::plan::{Plan, PlanFile, PlanModel};
use super::store::HeldFile;
use super::{Msg, Sink, TAG};
use crate::api::{SiteAnswer, SiteClient, TRACKERS};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::swarm::{Swarm, engine};
use crate::torrent::{Magnet, TorrentMeta};

/// One model's files placed in the Smart Seeding directory.
#[derive(Debug, Clone, PartialEq)]
pub struct Fetched {
    /// The folder the torrent writes under the Smart Seeding directory.
    pub torrent_name: String,
    pub placed: Vec<PlanFile>,
}

/// One model's files could not all be fetched this cycle. Nothing held is deleted; what did arrive
/// is carried so it is recorded (whole files as held, partly written files as partials).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FetchError {
    pub message: String,
    pub torrent_name: Option<String>,
    pub placed: Vec<PlanFile>,
    /// Files with some bytes on disk, and that on-disk size.
    pub partials: Vec<(PlanFile, i64)>,
}

impl FetchError {
    pub fn new(message: impl Into<String>) -> Self {
        FetchError {
            message: message.into(),
            ..FetchError::default()
        }
    }
}

/// What the runner needs from a BitTorrent engine. The live one is `LiveEngine`; tests use a fake.
pub trait Engine {
    /// Download `files` of `model`; `held` is the manifest, so files already held stay seeded.
    fn fetch(
        &self,
        model: &PlanModel,
        files: &[PlanFile],
        held: &[HeldFile],
    ) -> impl Future<Output = Result<Fetched, FetchError>>;
    /// Stop seeding the torrent the plan names by `infohash`; its files stay where they are. An error
    /// means the session may still serve them, so the caller must not delete any.
    fn release(&self, infohash: &str) -> impl Future<Output = Result<()>>;
    /// Seed every held torrent that is not in the session yet (after a restart or an eviction).
    /// Returns one message per torrent that could not be started.
    fn seed_held(&self, held: &[HeldFile]) -> impl Future<Output = Vec<String>>;
    /// Live per-file rates and progress for the heartbeat.
    fn live(&self, entries: &[HeldFile], plan: Option<&Plan>) -> Live;
}

#[derive(Clone)]
pub(super) struct Open {
    pub handle: Arc<ManagedTorrent>,
    pub meta: Arc<TorrentMeta>,
    /// The folder the torrent writes, relative to the Smart Seeding directory.
    pub folder: String,
}

pub struct LiveEngine {
    pub(super) config: Arc<Config>,
    pub(super) fleet_dir: PathBuf,
    site: Arc<SiteClient>,
    pub(super) sink: Sink,
    swarm: OnceCell<Swarm>,
    metas: Mutex<HashMap<String, Arc<TorrentMeta>>>,
    /// Torrents in the session, by the infohash the plan names.
    pub(super) open: Mutex<HashMap<String, Open>>,
    bannered: Mutex<HashSet<String>>,
}

fn lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl LiveEngine {
    /// The engine starts its session on first use: a node whose plan never arrives never listens.
    pub fn new(config: Arc<Config>, fleet_dir: PathBuf, site: Arc<SiteClient>, sink: Sink) -> Self {
        LiveEngine {
            config,
            fleet_dir,
            site,
            sink,
            swarm: OnceCell::new(),
            metas: Mutex::new(HashMap::new()),
            open: Mutex::new(HashMap::new()),
            bannered: Mutex::new(HashSet::new()),
        }
    }

    pub(super) fn out(&self, line: String) {
        (self.sink)(Msg::Out(line));
    }

    pub(super) fn first_banner(&self, repo: &str) -> bool {
        self.bannered
            .lock()
            .map(|mut b| b.insert(repo.to_owned()))
            .unwrap_or(false)
    }

    pub(super) async fn swarm(&self) -> Result<&Swarm> {
        let config = self.config.clone();
        self.swarm
            .get_or_try_init(|| async move { Swarm::new(config).await })
            .await
    }

    async fn site_torrent(&self, repo: &str) -> Option<Vec<u8>> {
        let Ok(SiteAnswer::Found(entry)) = self.site.lookup(repo, None).await else {
            return None;
        };
        self.site
            .torrent_bytes(entry.torrent.as_deref()?)
            .await
            .ok()
            .flatten()
    }

    /// The torrent's file list for a plan entry, refused before any piece is wanted when a path could
    /// leave its folder. The site's .torrent first, so no peer has to be waited on; else the DHT.
    /// Errors are the message the user sees.
    pub(super) async fn meta(
        &self,
        repo: &str,
        infohash: &str,
    ) -> Result<Arc<TorrentMeta>, String> {
        if let Some(m) = self
            .metas
            .lock()
            .ok()
            .and_then(|m| m.get(infohash).cloned())
        {
            return Ok(m);
        }
        let v1 = if lower_hex(infohash, 40) {
            Some(infohash.to_owned())
        } else if lower_hex(infohash, 64) {
            None
        } else {
            return Err(format!(
                "{infohash} is not a v1 (40-hex) or v2 (64-hex) infohash"
            ));
        };
        let matches = |m: &TorrentMeta| {
            m.info_hash_v1 == infohash || m.info_hash_v2.as_deref() == Some(infohash)
        };
        let mut found = None;
        if let Some(data) = self.site_torrent(repo).await {
            match TorrentMeta::parse(&data) {
                Ok(m) if matches(&m) => found = Some(m),
                Err(e @ Error::Unsafe(_)) => return Err(format!("{repo}: {e}")),
                _ => {}
            }
        }
        let meta = match (found, v1) {
            (Some(m), _) => m,
            (None, None) => {
                return Err(format!(
                    "{repo}: {infohash} is a v2-only infohash and the site has no .torrent naming it; \
                     this engine joins torrents by their v1 infohash, so it is skipped"
                ));
            }
            (None, Some(v1)) => {
                let swarm = self.swarm().await.map_err(|e| format!("{repo}: {e}"))?;
                let magnet = Magnet {
                    v1: Some(v1),
                    trackers: TRACKERS.iter().map(|t| t.to_string()).collect(),
                    ..Magnet::default()
                };
                swarm
                    .metadata(&magnet)
                    .await
                    .map_err(|e| format!("{repo}: {e}"))?
            }
        };
        let meta = Arc::new(meta);
        if let Ok(mut m) = self.metas.lock() {
            m.insert(infohash.to_owned(), meta.clone());
        }
        Ok(meta)
    }

    /// The folder a torrent writes, relative to the Smart Seeding directory: where its held files
    /// already are (a manifest written before per-torrent folders names `<name>`), else
    /// `<v1 infohash>/<name>`. Listings of one name (same-named repos, revisions packed apart) then never
    /// write each other's files (upstream #400); `info.name` stays as the packing standard defines it.
    pub(super) fn folder(meta: &TorrentMeta, infohash: &str, held: &[HeldFile]) -> String {
        held.iter().find(|e| e.infohash == infohash).map_or_else(
            || format!("{}/{}", meta.info_hash_v1, meta.name),
            |e| e.torrent_name.clone(),
        )
    }

    /// The torrent in the session with exactly `wanted` selected, added on first use under `folder`.
    /// Returns the folder it actually writes: an open torrent keeps the one it was added with.
    pub(super) async fn open_with(
        &self,
        infohash: &str,
        meta: &Arc<TorrentMeta>,
        folder: &str,
        wanted: &HashSet<usize>,
    ) -> Result<(Arc<ManagedTorrent>, String)> {
        let swarm = self.swarm().await?;
        let existing = self.open.lock().ok().and_then(|o| o.get(infohash).cloned());
        let (handle, folder) = match existing {
            Some(o) => (o.handle, o.folder),
            None => {
                let mut trackers = Vec::new();
                for t in meta.trackers.iter().map(String::as_str).chain(TRACKERS) {
                    if !trackers.iter().any(|x: &String| x == t) {
                        trackers.push(t.to_owned());
                    }
                }
                let mut only: Vec<usize> = wanted.iter().copied().collect();
                only.sort_unstable();
                let opts = AddTorrentOptions {
                    only_files: Some(only),
                    overwrite: true,
                    output_folder: Some(
                        folder
                            .split('/')
                            .fold(self.fleet_dir.clone(), |p, part| p.join(part))
                            .to_string_lossy()
                            .into_owned(),
                    ),
                    trackers: Some(trackers),
                    initial_peers: swarm.dht_peers(&meta.info_hash_v1).await,
                    ..AddTorrentOptions::default()
                };
                let resp = swarm
                    .session()
                    .add_torrent(AddTorrent::from_bytes(meta.info_only_torrent()), Some(opts))
                    .await
                    .map_err(engine)?;
                let (handle, fresh) = match resp {
                    AddTorrentResponse::Added(_, h) => (h, true),
                    AddTorrentResponse::AlreadyManaged(_, h) => (h, false),
                    AddTorrentResponse::ListOnly(_) => {
                        return Err(engine("the engine did not start the torrent"));
                    }
                };
                let mut folder = folder.to_owned();
                if let Ok(mut o) = self.open.lock() {
                    // Already managed under its other hash (v1 and v2 of one torrent): it writes
                    // where it was first added.
                    if let Some(other) = o.values().find(|x| Arc::ptr_eq(&x.handle, &handle)) {
                        folder = other.folder.clone();
                    }
                    o.insert(
                        infohash.to_owned(),
                        Open {
                            handle: handle.clone(),
                            meta: meta.clone(),
                            folder: folder.clone(),
                        },
                    );
                }
                if fresh {
                    return Ok((handle, folder));
                }
                (handle, folder)
            }
        };
        // librqbit refuses a new file selection while the torrent is still initializing.
        handle.wait_until_initialized().await.map_err(engine)?;
        swarm
            .session()
            .update_only_files(&handle, wanted)
            .await
            .map_err(engine)?;
        Ok((handle, folder))
    }

    /// Drop a torrent from the session, keeping its files. Every plan infohash that names it (a v1 and
    /// its v2 alias) leaves with it: kept for the alias, it would go on serving a file being evicted.
    /// `seed` adds back what is still held at the end of the cycle.
    pub(super) async fn drop_torrent(&self, infohash: &str) -> Result<()> {
        let gone = {
            let mut o = self
                .open
                .lock()
                .map_err(|_| Error::Other("the session state is poisoned".into()))?;
            // The plan may name the torrent by the hash it was not opened under (its v1, opened as
            // v2): then it is found by its own hashes, or it would go on serving the evicted file.
            let key = open_key(
                o.iter().map(|(k, x)| {
                    (
                        k.as_str(),
                        x.meta.info_hash_v1.as_str(),
                        x.meta.info_hash_v2.as_deref(),
                    )
                }),
                infohash,
            );
            let Some(gone) = key.and_then(|k| o.remove(&k)) else {
                return Ok(());
            };
            o.retain(|_, x| !Arc::ptr_eq(&x.handle, &gone.handle));
            gone
        };
        self.swarm()
            .await?
            .session()
            .delete(TorrentIdOrHash::Id(gone.handle.id()), false)
            .await
            .map_err(engine)
    }

    /// File indices in `meta` of the complete held files of one torrent.
    pub(super) fn held_indices(
        meta: &TorrentMeta,
        infohash: &str,
        held: &[HeldFile],
    ) -> HashSet<usize> {
        held.iter()
            .filter(|e| !e.partial && e.infohash == infohash)
            .filter_map(|e| meta.file(&e.path).map(|f| f.index))
            .collect()
    }
}

impl Engine for LiveEngine {
    async fn fetch(
        &self,
        model: &PlanModel,
        files: &[PlanFile],
        held: &[HeldFile],
    ) -> Result<Fetched, FetchError> {
        self.fetch_files(model, files, held).await
    }

    async fn release(&self, infohash: &str) -> Result<()> {
        self.drop_torrent(infohash).await
    }

    async fn seed_held(&self, held: &[HeldFile]) -> Vec<String> {
        self.seed(held).await
    }

    fn live(&self, entries: &[HeldFile], plan: Option<&Plan>) -> Live {
        self.snapshot(entries, plan)
    }
}

pub(super) fn tag(line: impl std::fmt::Display) -> String {
    format!("{TAG} {line}")
}

/// The `open` key of the torrent `infohash` names: the key itself, else the torrent whose v1 or v2
/// hash it is.
fn open_key<'a>(
    open: impl Iterator<Item = (&'a str, &'a str, Option<&'a str>)> + Clone,
    infohash: &str,
) -> Option<String> {
    let is = |h: &str| h.eq_ignore_ascii_case(infohash);
    open.clone()
        .find(|(k, _, _)| *k == infohash)
        .or_else(|| {
            open.clone()
                .find(|(_, v1, v2)| is(v1) || v2.is_some_and(is))
        })
        .map(|(k, _, _)| k.to_owned())
}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod tests;
