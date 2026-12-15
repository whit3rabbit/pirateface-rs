//! Which files of a model torrent can join a per-file swarm, and adding those swarms to a v2 client.
//!
//! Pirate Face publishes a pure v2 torrent per file, keyed by its BEP 52 pieces root
//! (`/api/files/<root>`); every upload with the same bytes shares it. The model torrent already holds
//! each file's pieces root, so nothing is hashed here.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::Digest;

use crate::api::{FileRoot, SiteClient};
use crate::bencode::{Limits, Value, decode};
use crate::clients::Client;
use crate::config::{MAX_TORRENT_BYTES, MIN_FILE_BYTES};
use crate::error::{Error, Result};
use crate::prompt::Ask;
use crate::seed::package;
use crate::torrent::TorrentMeta;
use crate::util::paths::unsafe_path;
use crate::util::patterns::is_hex;
use crate::util::text::printable;

/// A freshly added torrent may 404 for a moment while the client registers it.
const TRACKER_TRIES: usize = 3;
const TRACKER_WAIT: Duration = Duration::from_millis(500);

fn pieces_root(info: &Value, parts: &[&str]) -> Option<String> {
    let mut node = info.get("file tree")?;
    for p in parts {
        node = node.as_dict()?.get(p.as_bytes())?;
    }
    let leaf = node.as_dict()?.get(&b""[..])?;
    leaf.get("pieces root")
        .and_then(Value::as_bytes)
        .map(hex::encode)
}

/// (local path, pieces root) of the torrent's files of 1 MiB or more that `save_dir` holds at the
/// right size. None when the torrent is v1 only (no pieces roots).
pub fn local_files(data: &[u8], save_dir: &Path) -> Result<Option<Vec<(PathBuf, String)>>> {
    let meta = TorrentMeta::parse(data)?; // refuses unsafe paths before any is joined to save_dir
    if meta.info_hash_v2.is_none() {
        return Ok(None);
    }
    let top = decode(data, Limits::default()).map_err(|e| Error::Unreadable(e.to_string()))?;
    let info = top
        .get("info")
        .ok_or_else(|| Error::Unreadable("no info dict".into()))?;
    let mut found = Vec::new();
    for f in meta.files.iter().filter(|f| f.size >= MIN_FILE_BYTES) {
        let (parts, local): (Vec<&str>, PathBuf) = if meta.single {
            (vec![meta.name.as_str()], save_dir.join(&meta.name))
        } else {
            (
                f.path.split('/').collect(),
                save_dir.join(&meta.name).join(&f.path),
            )
        };
        let Some(root) = pieces_root(info, &parts) else {
            continue;
        };
        if std::fs::metadata(&local).is_ok_and(|m| m.is_file() && m.len() == f.size) {
            found.push((local, root));
        } else {
            eprintln!("Skipping {}: unreadable or wrong size", local.display());
        }
    }
    Ok(Some(found))
}

/// The largest real file in the torrent (pads excluded): under 1 MiB, nothing earns a per-file swarm.
pub fn biggest_file(data: &[u8]) -> Result<u64> {
    Ok(TorrentMeta::parse(data)?
        .files
        .iter()
        .map(|f| f.size)
        .max()
        .unwrap_or(0))
}

/// Adds the per-file torrents of one or more models to one client, never the same one twice.
pub struct Adder<'a> {
    client: &'a Client,
    site: &'a SiteClient,
    seeds: PathBuf,
    /// This account's keyed seeding tracker, so seeding each file's swarm counts on the account.
    mine: Option<String>,
    ask: &'a dyn Ask,
    known: HashSet<String>,
    pub added: HashSet<String>,
    pub had: HashSet<String>,
    pub asked: usize,
    pub listed: usize,
}

impl<'a> Adder<'a> {
    pub async fn new(
        client: &'a Client,
        site: &'a SiteClient,
        seeds: PathBuf,
        mine: Option<String>,
        ask: &'a dyn Ask,
    ) -> Result<Self> {
        let known = client
            .entries()
            .await?
            .into_iter()
            .map(|e| e.infohash_v2.to_lowercase())
            .filter(|h| !h.is_empty())
            .collect();
        Ok(Adder {
            client,
            site,
            seeds,
            mine,
            ask,
            known,
            added: HashSet::new(),
            had: HashSet::new(),
            asked: 0,
            listed: 0,
        })
    }

    /// `found`: local_files() of the model torrent whose v1 infohash is `v1`. One file's failure never
    /// stops the rest.
    pub async fn add_files(
        &mut self,
        found: &[(PathBuf, String)],
        v1: &str,
        verified: bool,
        label: Option<&str>,
    ) {
        for (path, root) in found {
            self.asked += 1;
            let Some(entry) = self.site.file_root(root).await else {
                continue;
            };
            self.listed += 1;
            let only_here = entry.siblings.iter().all(|s| {
                s["infohash"]
                    .as_str()
                    .is_some_and(|h| h.eq_ignore_ascii_case(v1))
            });
            let Some(h) = entry
                .infohash_v2
                .as_deref()
                .filter(|h| is_hex(h, 64))
                .map(str::to_lowercase)
            else {
                continue;
            };
            if only_here {
                continue; // only in this upload: the model torrent is its swarm
            }
            if self.known.contains(&h) {
                self.had.insert(h);
            } else if !self.added.contains(&h) {
                match self.add_file(&entry, &h, root, path, verified).await {
                    Ok(true) => {
                        self.added.insert(h);
                    }
                    Ok(false) => {}
                    Err(e) => println!(
                        "    Skipped {}: {}",
                        printable(&label.map_or_else(|| path.display().to_string(), str::to_owned)),
                        printable(&e.to_string())
                    ),
                }
            }
        }
    }

    async fn add_file(
        &self,
        entry: &FileRoot,
        v2: &str,
        expected_root: &str,
        path: &Path,
        verified: bool,
    ) -> Result<bool> {
        // Name and root come from the site: neither may lead out of the seeds folder.
        let name = &entry.name;
        let root: String = entry
            .root
            .as_deref()
            .unwrap_or_default()
            .chars()
            .take(16)
            .collect();
        let single = Path::new(name)
            .file_name()
            .is_some_and(|n| n == name.as_str());
        if !single || root.is_empty() || unsafe_path(&format!("{root}/{name}"), true).is_some() {
            return Ok(false);
        }
        let Some(torrent) = (match entry.torrent.as_deref() {
            Some(p) => self.site.torrent_bytes(p).await?,
            None => None,
        }) else {
            return Ok(false);
        };
        let expected_size = std::fs::metadata(path)
            .map_err(|e| Error::io(path, e))?
            .len();
        validate_per_file_torrent(&torrent, v2, name, expected_root, expected_size)?;
        let folder = self.seeds.join("per-file").join(&root);
        let dest = folder.join(name);
        if std::fs::symlink_metadata(&dest).is_ok_and(|m| m.file_type().is_symlink()) {
            std::fs::remove_file(&dest).map_err(|e| Error::io(&dest, e))?;
        }
        let target = std::fs::canonicalize(path).map_err(|e| Error::io(path, e))?;
        package::link(&target, &dest)?;
        let dir = folder.to_string_lossy();
        if verified {
            self.client.add_verified(&torrent, &dir).await?;
        } else {
            self.client.add(&torrent, &dir).await?;
        }
        self.client.force_start(v2).await?;
        self.add_seeding_tracker(v2).await?;
        Ok(true)
    }

    async fn add_seeding_tracker(&self, v2: &str) -> Result<()> {
        let Some(mine) = &self.mine else {
            return Ok(());
        };
        for attempt in 1..=TRACKER_TRIES {
            match self.client.add_tracker(v2, mine, self.ask).await {
                Err(Error::NotFound(_)) if attempt < TRACKER_TRIES => {
                    tokio::time::sleep(TRACKER_WAIT).await
                }
                other => return other,
            }
        }
        Ok(())
    }
}

fn validate_per_file_torrent(
    data: &[u8],
    v2: &str,
    expected_name: &str,
    expected_root: &str,
    expected_size: u64,
) -> Result<()> {
    if data.len() > MAX_TORRENT_BYTES {
        return Err(Error::Unreadable(
            "per-file .torrent exceeds size limit".into(),
        ));
    }
    let span = crate::bencode::info_span(data, Limits::default())
        .map_err(|e| Error::Unreadable(format!("bad per-file .torrent: {e}")))?
        .ok_or_else(|| Error::Unreadable("per-file .torrent has no info dict".into()))?;
    let actual_v2 = hex::encode(sha2::Sha256::digest(&data[span.clone()]));
    if !actual_v2.eq_ignore_ascii_case(v2) {
        return Err(Error::Unsafe(
            "per-file .torrent infohash does not match entry.infohash_v2".into(),
        ));
    }
    let info = decode(&data[span], Limits::default())
        .map_err(|e| Error::Unreadable(format!("bad per-file info dict: {e}")))?;
    if info.get("meta version").and_then(Value::as_int) != Some(2) {
        return Err(Error::Unsafe("per-file .torrent is not v2".into()));
    }
    let valid_plen = info
        .get("piece length")
        .and_then(Value::as_int)
        .and_then(|n| u64::try_from(n).ok())
        .is_some_and(|n| {
            n.is_power_of_two()
                && (crate::torrent::hybrid::merkle::BLOCK as u64
                    ..=crate::torrent::hybrid::MAX_PIECE_LENGTH)
                    .contains(&n)
        });
    if !valid_plen {
        return Err(Error::Unsafe(
            "per-file .torrent has invalid piece length".into(),
        ));
    }
    if info.get("files").is_some() {
        return Err(Error::Unsafe("per-file .torrent has v1 files list".into()));
    }
    let name = info
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Unsafe("per-file .torrent has no valid UTF-8 name".into()))?;
    if name != expected_name || name.contains('/') || unsafe_path(name, true).is_some() {
        return Err(Error::Unsafe("per-file .torrent name mismatch".into()));
    }
    if info
        .get("attr")
        .and_then(Value::as_bytes)
        .is_some_and(|a| a.contains(&b'l'))
    {
        return Err(Error::Unsafe("per-file .torrent is a symlink".into()));
    }
    let tree = info
        .get("file tree")
        .and_then(Value::as_dict)
        .ok_or_else(|| Error::Unsafe("per-file .torrent has no file tree".into()))?;
    if tree.len() != 1 {
        return Err(Error::Unsafe("per-file .torrent must hold one file".into()));
    }
    let entry = tree
        .get(expected_name.as_bytes())
        .and_then(Value::as_dict)
        .ok_or_else(|| Error::Unsafe("per-file .torrent tree name mismatch".into()))?;
    if entry.len() != 1 {
        return Err(Error::Unsafe(
            "per-file .torrent tree must be one leaf".into(),
        ));
    }
    let leaf = entry
        .get(b"".as_slice())
        .and_then(Value::as_dict)
        .ok_or_else(|| Error::Unsafe("per-file .torrent has no leaf metadata".into()))?;
    if leaf
        .get(b"attr".as_slice())
        .and_then(Value::as_bytes)
        .is_some_and(|a| a.contains(&b'l'))
    {
        return Err(Error::Unsafe("per-file .torrent leaf is a symlink".into()));
    }
    let size = leaf
        .get(b"length".as_slice())
        .and_then(Value::as_int)
        .and_then(|n| u64::try_from(n).ok())
        .ok_or_else(|| Error::Unsafe("per-file .torrent leaf has no valid length".into()))?;
    if size != expected_size {
        return Err(Error::Unsafe("per-file .torrent length mismatch".into()));
    }
    let root_bytes = leaf
        .get(b"pieces root".as_slice())
        .and_then(Value::as_bytes)
        .ok_or_else(|| Error::Unsafe("per-file .torrent leaf has no pieces root".into()))?;
    let expected_root_bytes = hex::decode(expected_root)
        .map_err(|_| Error::Invalid("invalid local pieces root".into()))?;
    if root_bytes != expected_root_bytes.as_slice() {
        return Err(Error::Unsafe(
            "per-file .torrent pieces root mismatch".into(),
        ));
    }
    Ok(())
}
