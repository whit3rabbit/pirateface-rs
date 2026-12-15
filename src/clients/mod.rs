//! The user's own torrent client: Transmission (RPC), qBittorrent (Web UI) or spill (Unix socket).
//! `pf seed` hands torrents to it; nothing here seeds in-process.

mod entry;
pub mod qbittorrent;
mod qbt_trackers;
mod recheck;
#[cfg(unix)]
pub mod spill;
pub mod transmission;

use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;

pub use entry::{Entry, find};
pub use qbittorrent::QBittorrent;
pub use recheck::cleanup_pending;
#[cfg(unix)]
pub use spill::Spill;
pub use transmission::Transmission;

use crate::error::{Error, Result};
use crate::prompt::Ask;

pub const HELP: &str = "Transmission: its remote access (RPC) must be on (TR_HOST, TR_AUTH=user:pass). qBittorrent: the Web UI must be on (QBT_URL, QBT_USER, QBT_PASS). spill: the daemon must be running (SPILL_SOCKET).";

static PIRATEFACE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(udp|https?)://tracker\.pirateface\.co[:/]").expect("static regex")
});
/// An account's keyed seeding tracker.
pub static KEYED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^https?://tracker\.pirateface\.co:6970/[0-9a-f]+/announce$").expect("static regex")
});

pub fn is_pirateface(urls: &[String]) -> bool {
    urls.iter().any(|u| PIRATEFACE.is_match(u))
}

/// A torrent of a given name: where it is saved, its trackers and its file paths.
#[derive(Debug, Clone)]
pub struct Named {
    pub save_path: String,
    pub trackers: Vec<String>,
    pub paths: Vec<String>,
}

/// How long a client may take to start a recheck it was asked for. Until it shows one, its state is
/// still the one from before, so it is not read as the recheck's result.
pub(crate) const RECHECK_GRACE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recheck {
    Seeding,
    Incomplete,
}

#[derive(Debug, Default)]
pub struct TrackerTally {
    pub added: usize,
    pub current: usize,
    pub skipped: usize,
    pub extra: String,
}

/// A multipart/form-data body: (field, value, file name). The boundary is random enough that a
/// .torrent's bytes cannot contain it by chance.
pub fn multipart(fields: Vec<(String, Vec<u8>, Option<&str>)>) -> (Vec<u8>, String) {
    use sha2::Digest;
    let seed = format!(
        "{:?}{}{:p}",
        std::time::SystemTime::now(),
        std::process::id(),
        &fields
    );
    let b = hex::encode(&sha2::Sha256::digest(seed)[..16]);
    let mut body = Vec::new();
    for (name, value, file) in fields {
        body.extend_from_slice(
            format!("--{b}\r\nContent-Disposition: form-data; name=\"{name}\"").as_bytes(),
        );
        if let Some(f) = file {
            body.extend_from_slice(
                format!("; filename=\"{f}\"\r\nContent-Type: application/x-bittorrent").as_bytes(),
            );
        }
        body.extend_from_slice(b"\r\n\r\n");
        body.extend_from_slice(&value);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{b}--\r\n").as_bytes());
    (body, format!("multipart/form-data; boundary={b}"))
}

pub enum Client {
    Transmission(Transmission),
    QBittorrent(QBittorrent),
    #[cfg(unix)]
    Spill(Spill),
}

impl Client {
    pub fn name(&self) -> &'static str {
        match self {
            Client::Transmission(_) => "Transmission",
            Client::QBittorrent(_) => "qBittorrent",
            #[cfg(unix)]
            Client::Spill(_) => "spill",
        }
    }

    /// qBittorrent and spill speak BitTorrent v2 (per-file swarms need it).
    pub fn is_v2(&self) -> bool {
        !matches!(self, Client::Transmission(_))
    }

    pub async fn has(&self, v1: &str) -> Result<bool> {
        match self {
            Client::Transmission(c) => c.has(v1).await,
            Client::QBittorrent(c) => Ok(find(c.torrents().await?, &[v1]).is_some()),
            #[cfg(unix)]
            Client::Spill(c) => Ok(find(c.torrents().await?, &[v1]).is_some()),
        }
    }

    pub async fn revive(&self, v1: &str) -> Result<bool> {
        match self {
            Client::Transmission(_) => Ok(false),
            Client::QBittorrent(c) => c.revive(v1).await,
            #[cfg(unix)]
            Client::Spill(c) => c.revive(v1).await,
        }
    }

    pub async fn add(&self, data: &[u8], save_dir: &str) -> Result<()> {
        match self {
            Client::Transmission(c) => c.add(data, save_dir).await,
            Client::QBittorrent(c) => c.add(data, save_dir, false).await.map(|_| ()),
            #[cfg(unix)]
            Client::Spill(c) => c.add(data, save_dir, false).await.map(|_| ()),
        }
    }

    pub async fn add_magnet(&self, magnet: &str, save_dir: &str) -> Result<()> {
        match self {
            Client::Transmission(_) => Err(Error::Refused(
                "Transmission is not used for magnets here".into(),
            )),
            Client::QBittorrent(c) => c.add_magnet(magnet, save_dir).await,
            #[cfg(unix)]
            Client::Spill(c) => c.add_magnet(magnet, save_dir).await,
        }
    }

    pub async fn add_paused_and_recheck(
        &self,
        data: &[u8],
        save_dir: &str,
        v1: &str,
    ) -> Result<Recheck> {
        let t = Duration::from_secs(1800);
        match self {
            Client::Transmission(_) => Err(Error::Refused(
                "Transmission cannot verify linked files here".into(),
            )),
            Client::QBittorrent(c) => c.add_paused_and_recheck(data, save_dir, v1, t).await,
            #[cfg(unix)]
            Client::Spill(c) => c.add_paused_and_recheck(data, save_dir, v1, t).await,
        }
    }

    pub async fn torrents_named(&self, name: &str) -> Result<Vec<Named>> {
        match self {
            Client::Transmission(c) => c.torrents_named(name).await,
            Client::QBittorrent(c) => c.torrents_named(name).await,
            #[cfg(unix)]
            Client::Spill(c) => c.torrents_named(name).await,
        }
    }

    pub async fn update_trackers(&self, mine: &str, ask: &dyn Ask) -> Result<TrackerTally> {
        match self {
            Client::Transmission(c) => c.update_trackers(mine).await,
            Client::QBittorrent(c) => c.update_trackers(mine, ask).await,
            #[cfg(unix)]
            Client::Spill(c) => c.update_trackers(mine).await,
        }
    }

    pub async fn force_start(&self, v2: &str) -> Result<()> {
        match self {
            Client::QBittorrent(c) => c.force_start(v2).await,
            _ => Ok(()),
        }
    }

    pub async fn all_infohashes(&self) -> Result<std::collections::HashSet<String>> {
        let entries = match self {
            Client::Transmission(_) => Vec::new(),
            Client::QBittorrent(c) => c.torrents().await?,
            #[cfg(unix)]
            Client::Spill(c) => c.torrents().await?,
        };
        Ok(entries
            .iter()
            .flat_map(|e| e.ids())
            .filter(|i| !i.is_empty())
            .map(str::to_lowercase)
            .collect())
    }

    /// Every torrent in the client, normalised (Transmission: none, it has no v2).
    pub async fn entries(&self) -> Result<Vec<Entry>> {
        match self {
            Client::Transmission(_) => Ok(Vec::new()),
            Client::QBittorrent(c) => c.torrents().await,
            #[cfg(unix)]
            Client::Spill(c) => c.torrents().await,
        }
    }

    pub async fn find(&self, ids: &[&str]) -> Result<Option<Entry>> {
        Ok(find(self.entries().await?, ids))
    }

    pub async fn trackers(&self, hash: &str) -> Result<Vec<String>> {
        match self {
            Client::Transmission(_) => Ok(Vec::new()),
            Client::QBittorrent(c) => c.trackers(hash).await,
            #[cfg(unix)]
            Client::Spill(c) => c.trackers(hash).await,
        }
    }

    pub async fn export(&self, hash: &str) -> Result<Vec<u8>> {
        match self {
            Client::Transmission(_) => {
                Err(Error::Refused("Transmission cannot export here".into()))
            }
            Client::QBittorrent(c) => c.export(hash).await,
            #[cfg(unix)]
            Client::Spill(c) => c.export(hash).await,
        }
    }

    /// Add with the files already verified (qBittorrent skips its check; spill always verifies).
    pub async fn add_verified(&self, data: &[u8], save_dir: &str) -> Result<()> {
        match self {
            Client::QBittorrent(c) => c.add_with(data, save_dir, false, true).await.map(|_| ()),
            other => other.add(data, save_dir).await,
        }
    }

    pub async fn add_tracker(&self, hash: &str, url: &str, ask: &dyn Ask) -> Result<()> {
        match self {
            Client::Transmission(_) => Ok(()),
            Client::QBittorrent(c) => c.add_tracker(hash, url, ask).await,
            #[cfg(unix)]
            Client::Spill(c) => c.add_tracker(hash, url).await,
        }
    }

    /// Remove a torrent; its files stay on disk.
    pub async fn remove(&self, hash: &str) -> Result<()> {
        match self {
            Client::Transmission(_) => Err(Error::Refused("not used with Transmission".into())),
            Client::QBittorrent(c) => c.remove(hash).await,
            #[cfg(unix)]
            Client::Spill(c) => c.remove(hash).await,
        }
    }

    pub async fn add_magnets(&self, urls: &[String]) -> Result<()> {
        match self {
            Client::Transmission(_) => Err(Error::Refused("needs qBittorrent or spill".into())),
            Client::QBittorrent(c) => c.add_magnets(urls).await,
            #[cfg(unix)]
            Client::Spill(c) => c.add_magnets(urls).await,
        }
    }
}

/// Probe one client: Ok(Some) when it answers, Err(Refused) when it answered and refused our login,
/// Ok(None) when it is not running (or remote access is off).
async fn probe<F, T>(connect: F, wrap: fn(T) -> Client) -> Result<Option<Client>>
where
    F: std::future::Future<Output = Result<T>>,
{
    match connect.await {
        Ok(c) => Ok(Some(wrap(c))),
        Err(e @ Error::Refused(_)) => Err(e),
        Err(_) => Ok(None),
    }
}

/// The clients that answer, in probe order Transmission, qBittorrent, spill. A refused login is said once.
/// Probed at once: one that does not answer costs its timeout once, not again for each after it.
pub async fn running() -> Vec<Client> {
    let tr = probe(Transmission::connect(), Client::Transmission);
    let qb = probe(QBittorrent::connect(), Client::QBittorrent);
    #[cfg(unix)]
    let sp = probe(Spill::connect(), Client::Spill);
    #[cfg(not(unix))]
    let sp = async { Ok(None) };
    let (tr, qb, sp) = tokio::join!(tr, qb, sp);
    let mut found = Vec::new();
    for t in [tr, qb, sp] {
        match t {
            Ok(Some(c)) => found.push(c),
            Ok(None) => {}
            Err(e) => eprintln!("    {e}"),
        }
    }
    found
}

/// The first v2-capable client that answers (qBittorrent, then spill). Err only when one answered
/// and refused the login, so that is said rather than mistaken for "not running".
async fn v2_probe() -> Result<Option<Client>> {
    let mut refusal = None;
    match probe(QBittorrent::connect(), Client::QBittorrent).await {
        Ok(Some(c)) => return Ok(Some(c)),
        Err(e) => refusal = Some(e),
        Ok(None) => {}
    }
    #[cfg(unix)]
    match probe(Spill::connect(), Client::Spill).await {
        Ok(Some(c)) => return Ok(Some(c)),
        Err(e) => refusal = Some(e),
        Ok(None) => {}
    }
    refusal.map_or(Ok(None), Err)
}

/// The first running v2-capable client, or None (a refused login is printed).
pub async fn v2_client() -> Option<Client> {
    v2_probe().await.unwrap_or_else(|e| {
        eprintln!("    {e}");
        None
    })
}

/// The first running v2-capable client, or a refusal naming why.
pub async fn v2_client_or_fail() -> Result<Client> {
    v2_probe()
        .await?
        .ok_or_else(|| Error::Refused(format!("qBittorrent or spill is not reachable ({HELP})")))
}

/// Whether any running client already has this torrent. A client that does not answer counts as no.
pub async fn any_has(v1: &str) -> bool {
    for c in running().await {
        if c.has(v1).await.unwrap_or(false) {
            return true;
        }
    }
    false
}

/// Add the torrent to the first client that answers (a v2 client first when `prefer_v2`). Returns what
/// happened, or None if no client answered.
pub async fn add(data: &[u8], save_dir: &str, v1: &str, prefer_v2: bool) -> Result<Option<String>> {
    let mut clients = running().await;
    clients.sort_by_key(|c| !(prefer_v2 && c.is_v2()));
    let mut errors = Vec::new();
    for c in clients {
        let attempt = async {
            if c.has(v1).await? {
                if c.revive(v1).await? {
                    return Ok(format!(
                        "Was stuck in {}; rechecking it, then it seeds.",
                        c.name()
                    ));
                }
                return Ok(format!("Already in {}.", c.name()));
            }
            c.add(data, save_dir).await?;
            Ok::<_, Error>(format!(
                "Added to {} with the files in {save_dir}. It checks them, then seeds.",
                c.name()
            ))
        };
        match attempt.await {
            Ok(m) => return Ok(Some(m)),
            Err(e) => errors.push(format!("{} refused it: {e}", c.name())),
        }
    }
    if errors.is_empty() {
        Ok(None)
    } else {
        Err(Error::Refused(errors.join("; ")))
    }
}

#[cfg(test)]
mod env_tests;
