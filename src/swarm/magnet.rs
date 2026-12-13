//! Raw magnet / infohash targets: no site, no Pirate Face trackers, no Hugging Face. A magnet's own
//! trackers run alongside the DHT; a bare infohash uses the DHT only. The file list is waited for and
//! refused exactly as a listed torrent's would be, before any piece is requested.

use std::path::PathBuf;
use std::time::Duration;

use librqbit::{AddTorrent, AddTorrentOptions, AddTorrentResponse};

use super::{Swarm, engine, wait};
use crate::download::{Downloader, Event, Source};
use crate::error::{Error, Result};
use crate::torrent::{Magnet, TorrentMeta};

impl Swarm {
    /// The torrent's file list from peers (BEP 9), refused exactly as a listed torrent's would be
    /// (paths that leave the folder, Windows names, collisions, symlinks) before any piece is wanted.
    pub async fn metadata(&self, magnet: &Magnet) -> Result<TorrentMeta> {
        if magnet.v1.is_none() {
            return Err(Error::Invalid(V2_ONLY.into()));
        }
        let list = AddTorrentOptions {
            list_only: true,
            ..AddTorrentOptions::default()
        };
        let pending = self
            .session()
            .add_torrent(AddTorrent::from_url(magnet.to_uri()), Some(list));
        let resp = tokio::time::timeout(self.metadata_timeout(), pending)
            .await
            .map_err(|_| Error::Timeout("no peer sent the file list in time".into()))?
            .map_err(engine)?;
        let AddTorrentResponse::ListOnly(listed) = resp else {
            return Err(engine("unexpected engine answer"));
        };
        TorrentMeta::parse(&listed.torrent_bytes)
    }
}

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
    let uri = magnet.to_uri();
    let meta = swarm.metadata(magnet).await?;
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
        ..AddTorrentOptions::default()
    };
    let resp = swarm
        .session()
        .add_torrent(AddTorrent::from_url(uri), Some(opts))
        .await
        .map_err(engine)?;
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
    wait::files_complete(&handle, &files, stall, &progress, &dl.cancel).await?;
    (dl.events)(Event::FileDone {
        path: meta.name.clone(),
        source: Source::Swarm,
        size: total,
    });
    if let Some(path) = save_torrent {
        if let Err(e) = crate::util::atomic::write_bytes(&path, &meta.info_only_torrent(), None) {
            (dl.events)(Event::Note(format!("no .torrent saved: {e}")));
        }
    }
    Ok(top)
}
