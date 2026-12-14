//! The sync half of the cached index (shards fetched over the swarm into PF_CACHE/index/shards/), and
//! the stand-ins a download uses while pirateface.co is down: a listing and a swarm context per repo.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use super::{BOOTSTRAP_MAGNET, INDEX_REPO, Parsed, State, is_index_file, shards};
use crate::api::{Listing, ListingFile};
use crate::config::Config;
use crate::download::Downloader;
use crate::download::context::{SwarmContext, allowed_seed};
use crate::error::{Error, Result};
use crate::torrent::{Magnet, TorrentMeta};
use crate::util::atomic::{copy_with, write_bytes};
use crate::util::hash::sha256_file;

/// Parse the cached copy off the async runtime (shards can be tens of MB).
pub async fn load(config: &Config) -> Parsed {
    let config = config.clone();
    tokio::task::spawn_blocking(move || super::load(&config))
        .await
        .unwrap_or_default()
}

/// `load` for one repo: a download during an outage does not need every other model in memory.
async fn load_one(config: &Config, repo: &str) -> Parsed {
    let (config, repo) = (config.clone(), repo.to_owned());
    tokio::task::spawn_blocking(move || super::load_one(&config, &repo))
        .await
        .unwrap_or_default()
}

/// The torrent behind a magnet: the cached .torrent for its v1 hash, else the file list from peers
/// (cached afterwards, so the next outage needs no peers for it).
pub(crate) async fn meta_for(dl: &Downloader, magnet: &Magnet) -> Result<TorrentMeta> {
    let v1 = magnet
        .v1
        .as_deref()
        .ok_or_else(|| Error::Invalid("index magnet without a v1 hash".into()))?;
    let cached = dl.config.torrents_dir().join(format!("{v1}.torrent"));
    if let Ok(data) = std::fs::read(&cached)
        && let Ok(m) = TorrentMeta::parse(&data)
        && m.info_hash_v1 == v1
    {
        return Ok(m);
    }
    let meta = dl.swarm().await?.metadata(magnet).await?;
    if meta.info_hash_v1 != v1 {
        return Err(Error::Unavailable("peers sent another torrent".into()));
    }
    let _ = write_bytes(&cached, &meta.info_only_torrent(), None);
    Ok(meta)
}

fn context_from(
    dl: &Downloader,
    repo: &str,
    magnet: Magnet,
    meta: TorrentMeta,
    commit: Option<String>,
) -> SwarmContext {
    let web_seeds = magnet
        .web_seeds
        .iter()
        .filter(|u| allowed_seed(u, &dl.config))
        .cloned()
        .collect();
    SwarmContext {
        repo: repo.into(),
        meta,
        magnet,
        shas: None,
        revision: commit,
        web_seeds,
    }
}

/// The repo as the cached index names it, in the listing's shape, or None. No per-file sha256: the
/// infohash commits to every piece, and the engine counts a piece only once its hash matches.
pub async fn listing(dl: &Downloader, repo: &str) -> Result<Option<Listing>> {
    let parsed = load_one(&dl.config, repo).await;
    let Some(entry) = parsed.resolve(repo) else {
        return Ok(None);
    };
    let Some(commit) = entry.commit.clone() else {
        return Ok(None);
    };
    let magnet = Magnet::parse(&entry.magnet)?;
    let meta = meta_for(dl, &magnet).await?;
    let files: BTreeMap<String, ListingFile> = meta
        .files
        .iter()
        .map(|f| {
            (
                f.path.clone(),
                ListingFile {
                    size: f.size,
                    sha256: None,
                },
            )
        })
        .collect();
    Ok(Some(Listing {
        repo_id: repo.into(),
        commit,
        files,
        meta,
        magnet: Some(entry.magnet.clone()),
        trust: format!(
            "the cached index (build {}): infohash {}",
            entry.build, entry.infohash
        ),
    }))
}

/// The swarm context the cached index gives a repo while the site cannot be reached.
pub async fn context(
    dl: &Downloader,
    repo: &str,
    known: Option<&Listing>,
) -> Result<Option<SwarmContext>> {
    let parsed = load_one(&dl.config, repo).await;
    if parsed.broken {
        return Err(Error::Unavailable(
            "the cached index lost a removals list, so it is not being used".into(),
        ));
    }
    let Some(entry) = parsed.resolve(repo) else {
        return Ok(None);
    };
    let magnet = Magnet::parse(&entry.magnet)?;
    let meta = match known.filter(|l| Some(&l.meta.info_hash_v1) == magnet.v1.as_ref()) {
        Some(l) => l.meta.clone(),
        None => meta_for(dl, &magnet).await?,
    };
    Ok(Some(context_from(
        dl,
        repo,
        magnet,
        meta,
        entry.commit.clone(),
    )))
}

/// The build to join: the site's, else the magnet from the last sync, else the one in the package.
async fn remote_magnet(dl: &Downloader, state: &State) -> String {
    if let Some((magnet, _)) = super::published(&dl.site).await {
        return magnet;
    }
    state
        .magnet
        .clone()
        .unwrap_or_else(|| BOOTSTRAP_MAGNET.into())
}

/// Whether the cached file is the copy this build names: same size, and the recorded digest when there
/// is one. An unreadable file never is.
fn unchanged(path: &Path, size: u64, recorded: Option<&String>) -> Option<String> {
    if std::fs::metadata(path).ok()?.len() != size {
        return None;
    }
    let digest = sha256_file(path).ok()?;
    (recorded.is_none() || recorded == Some(&digest)).then_some(digest)
}

/// Mirror the index torrent's shards into the cache and return the newest build date. Removals sort
/// before their shard, so a half-finished mirror never lists what a build dropped.
pub async fn sync(dl: &Downloader) -> Result<Option<String>> {
    let config = &dl.config;
    let mut state = super::state(config);
    let magnet = Magnet::parse(&remote_magnet(dl, &state).await)?;
    let meta = meta_for(dl, &magnet).await?;
    let mut files: Vec<(String, bool, &crate::torrent::TorrentFile)> = meta
        .files
        .iter()
        .filter(|f| is_index_file(&f.path))
        .filter_map(|f| {
            let name = f.path.rsplit('/').next()?;
            shards::shard_date(name).map(|(date, removed)| (date, !removed, f))
        })
        .collect();
    files.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
    let dir = super::shards_dir(config);
    std::fs::create_dir_all(&dir).map_err(|e| Error::io(&dir, e))?;
    let swarm = dl.swarm().await?;
    let ctx = context_from(dl, INDEX_REPO, magnet.clone(), meta.clone(), None);
    for (_, _, f) in &files {
        let name = f.path.rsplit('/').next().unwrap_or(&f.path).to_owned();
        let dest = dir.join(&name);
        if let Some(d) = unchanged(&dest, f.size, state.digests.get(&name)) {
            state.digests.insert(name, d);
            continue;
        }
        let src = swarm
            .fetch(&ctx, f, config.stall_timeout, &|_| {}, &dl.cancel)
            .await?;
        copy_with(&src, &dest, |_| {})?;
        state.digests.insert(name, sha256_file(&dest)?);
    }
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .map_err(|e| Error::io(&dir, e))?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| shards::shard_date(n).is_some())
        .collect();
    names.sort();
    state.digests.retain(|k, _| names.contains(k));
    state.build = shards::dates(&dir).pop();
    state.magnet = Some(magnet.to_uri());
    state.shards = names;
    state.synced = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs_f64());
    let json = serde_json::to_vec_pretty(&state).map_err(|e| Error::Other(e.to_string()))?;
    write_bytes(&super::state_path(config), &json, None)?;
    Ok(state.build)
}
