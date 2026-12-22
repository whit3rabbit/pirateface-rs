//! Raw magnet / infohash targets: no site, no Pirate Face trackers, no Hugging Face. A magnet's own
//! trackers run alongside DHT peers from pf's own client; a bare infohash uses the DHT only. The file
//! list is waited for and refused exactly as a listed torrent's would be, before any piece is
//! requested.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use librqbit::{AddTorrent, AddTorrentOptions, AddTorrentResponse};
use tokio::time::Instant;

use super::{Swarm, engine, wait};
use crate::download::{Downloader, Event, Source};
use crate::error::{Error, Result};
use crate::torrent::{Magnet, TorrentMeta};

impl Swarm {
    /// The torrent's file list from peers (BEP 9), refused exactly as a listed torrent's would be
    /// (paths that leave the folder, Windows names, collisions, symlinks) before any piece is wanted.
    pub async fn metadata(&self, magnet: &Magnet) -> Result<TorrentMeta> {
        let mut peers = None;
        self.metadata_with(magnet, &mut peers).await
    }

    /// `metadata`, keeping in `peers` the DHT peers of the try that answered (a download adds the
    /// torrent again and reuses them). The engine takes peers only when a torrent is added, so a try
    /// whose peers all fail ends at once; each new try looks the peers up again, until
    /// `metadata_timeout` is spent.
    pub(crate) async fn metadata_with(
        &self,
        magnet: &Magnet,
        peers: &mut Option<Vec<SocketAddr>>,
    ) -> Result<TorrentMeta> {
        let Some(v1) = magnet.v1.as_deref() else {
            return Err(Error::Invalid(V2_ONLY.into()));
        };
        let deadline = Instant::now() + self.metadata_timeout();
        loop {
            if peers.is_none() {
                *peers = self.dht_peers(v1).await;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::Timeout(NO_LIST.into()));
            }
            if peers.is_some() || !magnet.trackers.is_empty() {
                let list = AddTorrentOptions {
                    list_only: true,
                    initial_peers: peers.clone(),
                    ..AddTorrentOptions::default()
                };
                let pending = self
                    .session()
                    .add_torrent(AddTorrent::from_url(magnet.to_uri()), Some(list));
                match tokio::time::timeout(left, pending).await {
                    Err(_) => return Err(Error::Timeout(NO_LIST.into())),
                    Ok(Ok(AddTorrentResponse::ListOnly(listed))) => {
                        return TorrentMeta::parse(&listed.torrent_bytes);
                    }
                    Ok(Ok(_)) => return Err(engine("unexpected engine answer")),
                    // Every peer of this try failed: look again.
                    Ok(Err(e)) => tracing::debug!("no file list from this try's peers: {e:#}"),
                }
            }
            *peers = None;
            tokio::time::sleep(RETRY.min(deadline.saturating_duration_since(Instant::now()))).await;
        }
    }
}

const NO_LIST: &str = "no peer sent the file list in time";
/// Pause between two tries, so a magnet nobody seeds does not spin.
const RETRY: Duration = Duration::from_secs(2);

const V2_ONLY: &str = "v2-only magnets and 64-hex infohashes are not supported by this engine: use a magnet with a v1 (btih) hash";

/// Download every file of a magnet into `local_dir` (default "."). Returns the torrent's top path.
pub async fn download_magnet(
    dl: &Downloader,
    magnet: &Magnet,
    local_dir: Option<PathBuf>,
    save_torrent: Option<PathBuf>,
) -> Result<PathBuf> {
    if magnet.v1.is_none() {
        return Err(Error::Invalid(V2_ONLY.into()));
    }
    let swarm = dl.swarm().await?;
    let mut peers = None;
    let meta = swarm.metadata_with(magnet, &mut peers).await?;
    let base = local_dir.unwrap_or_else(|| PathBuf::from("."));
    let top = base.join(&meta.name);
    let output = if meta.single {
        base.clone()
    } else {
        top.clone()
    };
    let total = meta.total_size();
    (dl.events)(Event::Plan {
        repo: meta.name.clone(),
        commit: meta.info_hash_v1.clone(),
        files: meta.files.len(),
        bytes: total,
        from: "the DHT".into(),
    });
    let opts = AddTorrentOptions {
        only_files: Some(meta.files.iter().map(|f| f.index).collect()),
        overwrite: true,
        output_folder: Some(output.to_string_lossy().into_owned()),
        trackers: (!magnet.trackers.is_empty()).then(|| magnet.trackers.clone()),
        initial_peers: peers,
        ..AddTorrentOptions::default()
    };
    let add = swarm
        .session()
        .add_torrent(AddTorrent::from_bytes(meta.info_only_torrent()), Some(opts));
    let resp = tokio::select! {
        r = add => r.map_err(engine)?,
        _ = dl.cancel.cancelled() => return Err(Error::Cancelled),
    };
    let handle = resp
        .into_handle()
        .ok_or_else(|| engine("the engine did not start the torrent"))?;
    let events = dl.events.clone();
    let name = meta.name.clone();
    let progress = move |done: u64| {
        events(Event::Progress {
            path: name.clone(),
            done,
            size: Some(total),
        })
    };
    (dl.events)(Event::FileStart {
        path: meta.name.clone(),
        size: Some(total),
        source: Source::Swarm,
    });
    let files: Vec<_> = meta.files.iter().collect();
    let stall = dl.config.stall_timeout.max(Duration::from_secs(1));
    wait::files_complete(&handle, &files, stall, None, &progress, &dl.cancel).await?;
    (dl.events)(Event::FileDone {
        path: meta.name.clone(),
        source: Source::Swarm,
        size: total,
    });
    if let Some(path) = save_torrent
        && let Err(e) = crate::util::atomic::write_bytes(&path, &meta.info_only_torrent(), None)
    {
        (dl.events)(Event::Note(format!("no .torrent saved: {e}")));
    }
    Ok(top)
}
