//! The in-process BitTorrent engine (librqbit). One session per process; a torrent is added the first
//! time one of its files is wanted and then reused, with the wanted-file set growing per request.
//! librqbit joins hybrid torrents by their v1 infohash; v2-only swarms are not supported.

mod magnet;
mod peers;
mod wait;

pub(crate) use wait::Arrivals;

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use librqbit::api::TorrentIdOrHash;
use librqbit::limits::LimitsConfig;
use librqbit::{
    AddTorrent, AddTorrentOptions, ListenerOptions, ManagedTorrent, Session, SessionOptions,
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

pub use magnet::download_magnet;

use crate::api::TRACKERS;
use crate::config::Config;
use crate::download::Downloader;
use crate::download::context::SwarmContext;
use crate::error::{Error, Result};
use crate::torrent::TorrentFile;

struct Open {
    handle: Arc<ManagedTorrent>,
    wanted: HashSet<usize>,
}

pub struct Swarm {
    session: Arc<Session>,
    root: PathBuf,
    config: Arc<Config>,
    open: Mutex<HashMap<String, Open>>,
    /// pf's own DHT client, started on the first lookup (see `peers`).
    dht: Mutex<Option<crate::dht::Dht>>,
}

pub(crate) fn engine(e: impl std::fmt::Display) -> Error {
    Error::Unavailable(format!("swarm: {e}"))
}

impl Swarm {
    pub async fn new(config: Arc<Config>) -> Result<Self> {
        let root = config.swarm_dir();
        std::fs::create_dir_all(&root).map_err(|e| Error::io(&root, e))?;
        let nz = |v: u32| NonZeroU32::new(v);
        let opts = SessionOptions {
            // librqbit's DHT stops for good on the first UDP receive error outside Windows; peers come
            // from pf's own DHT client instead (`peers`).
            dht: None,
            listen: Some(ListenerOptions {
                listen_addr: config.listen_addr,
                // The router port mapping can outlive Ctrl-C by tens of seconds; the Python client turns it off too.
                enable_upnp_port_forwarding: false,
                ..ListenerOptions::default()
            }),
            ratelimits: LimitsConfig {
                upload_bps: nz(config.upload_rate),
                download_bps: nz(config.download_rate),
            },
            disable_upload: config.no_upload,
            // Local service discovery multicasts infohashes on the LAN; the Python client turns it off.
            disable_local_service_discovery: true,
            client_name_and_version: Some(crate::net::user_agent()),
            ..SessionOptions::default()
        };
        let session = Session::new_with_opts(root.clone(), opts)
            .await
            .map_err(engine)?;
        Ok(Swarm {
            session,
            root,
            config,
            open: Mutex::new(HashMap::new()),
            dht: Mutex::new(None),
        })
    }

    pub fn session(&self) -> &Arc<Session> {
        &self.session
    }

    /// Where a torrent's files land: one folder per v1 infohash, paths as the torrent lists them.
    pub fn folder(&self, v1: &str) -> PathBuf {
        self.root.join(v1)
    }

    /// Download one file of a listed torrent and return its path once every byte is verified by piece hash.
    pub async fn fetch(
        &self,
        ctx: &SwarmContext,
        file: &TorrentFile,
        stall: Duration,
        progress: &(dyn Fn(u64) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<PathBuf> {
        self.fetch_or_leave(ctx, file, stall, false, progress, cancel)
            .await
    }

    /// `fetch`; with `leave_slow`, a swarm too slow to be worth waiting for fails like a stalled one
    /// (for a caller that has another source).
    pub(crate) async fn fetch_or_leave(
        &self,
        ctx: &SwarmContext,
        file: &TorrentFile,
        stall: Duration,
        leave_slow: bool,
        progress: &(dyn Fn(u64) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<PathBuf> {
        let v1 = ctx.meta.info_hash_v1.clone();
        // A new torrent's DHT lookup (up to 10 s) runs before the lock, so fetches of torrents
        // already open never wait behind it, and a cancel stops it.
        let known = self.open.lock().await.contains_key(&v1);
        let peers = if known {
            None
        } else {
            tokio::select! {
                p = self.dht_peers(&v1) => p,
                _ = cancel.cancelled() => return Err(Error::Cancelled),
            }
        };
        let mut open = self.open.lock().await;
        let handle = match open.get(&v1).map(|o| o.handle.clone()) {
            Some(handle) => {
                // librqbit refuses a new file selection while the torrent is still initializing, which
                // can take minutes (it re-checks data on disk). Wait without the lock, so other
                // torrents' files go on, and stop on cancel.
                drop(open);
                tokio::select! {
                    r = handle.wait_until_initialized() => r.map_err(engine)?,
                    _ = cancel.cancelled() => return Err(Error::Cancelled),
                }
                let mut open = self.open.lock().await;
                let o = open
                    .get_mut(&v1)
                    .ok_or_else(|| engine("the torrent left the session"))?;
                o.wanted.insert(file.index);
                self.session
                    .update_only_files(&o.handle, &o.wanted)
                    .await
                    .map_err(engine)?;
                handle
            }
            None => {
                let mut trackers: Vec<String> = ctx.magnet.trackers.clone();
                trackers.extend(TRACKERS.iter().map(|t| t.to_string()));
                trackers.dedup();
                let opts = AddTorrentOptions {
                    only_files: Some(vec![file.index]),
                    overwrite: true,
                    output_folder: Some(self.folder(&v1).to_string_lossy().into_owned()),
                    trackers: Some(trackers),
                    initial_peers: peers,
                    ..AddTorrentOptions::default()
                };
                let bytes = ctx.meta.info_only_torrent();
                let resp = self
                    .session
                    .add_torrent(AddTorrent::from_bytes(bytes), Some(opts))
                    .await
                    .map_err(engine)?;
                let handle = resp
                    .into_handle()
                    .ok_or_else(|| engine("the engine did not start the torrent"))?;
                let wanted = HashSet::from([file.index]);
                open.insert(
                    v1.clone(),
                    Open {
                        handle: handle.clone(),
                        wanted,
                    },
                );
                drop(open);
                handle
            }
        };
        let min_rate = leave_slow.then(|| wait::min_rate(self.config.download_rate));
        let done = wait::file_complete(&handle, file, stall, min_rate, progress, cancel).await;
        if let Err(e) = done {
            self.unwant(&v1, file.index).await;
            return Err(e);
        }
        Ok(file
            .path
            .split('/')
            .fold(self.folder(&v1), |p, part| p.join(part)))
    }

    /// After a stall or a cancel the caller moves on (to a web seed or Hugging Face): the engine stops
    /// fetching the file, and a torrent no file is wanted from leaves the session (its files stay).
    async fn unwant(&self, v1: &str, index: usize) {
        let mut open = self.open.lock().await;
        let Some(o) = open.get_mut(v1) else {
            return;
        };
        o.wanted.remove(&index);
        if !o.wanted.is_empty() {
            let _ = self.session.update_only_files(&o.handle, &o.wanted).await;
            return;
        }
        let id = o.handle.id();
        open.remove(v1);
        let _ = self.session.delete(TorrentIdOrHash::Id(id), false).await;
    }

    /// The default timeout for metadata from peers.
    pub fn metadata_timeout(&self) -> Duration {
        self.config.metadata_timeout
    }
}

impl Downloader {
    /// The process-wide swarm, started on first use.
    pub async fn swarm(&self) -> Result<Arc<Swarm>> {
        let config = self.config.clone();
        self.swarm
            .get_or_try_init(|| async move { Swarm::new(config).await.map(Arc::new) })
            .await
            .cloned()
    }
}
