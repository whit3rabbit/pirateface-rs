//! spill over its Unix control socket (SPILL_SOCKET): one JSON request line, one JSON reply line.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{Entry, KEYED, Named, Recheck, TrackerTally, is_pirateface};
use crate::config::{Env, env_path, process_env};
use crate::error::{Error, Result};

const MAX_RESPONSE: usize = 64 << 20;
const MIN_VERSION: (u64, u64, u64) = (0, 8, 4);

pub struct Spill {
    socket: PathBuf,
}

fn default_socket() -> PathBuf {
    default_socket_in(&process_env, cfg!(target_os = "macos"))
}

/// SPILL_SOCKET, else where spill puts it: macOS's Application Support, else XDG_RUNTIME_DIR, else
/// ~/.local/state.
pub(super) fn default_socket_in(env: Env, macos: bool) -> PathBuf {
    if let Some(p) = env_path(env, "SPILL_SOCKET") {
        return match (p.strip_prefix("~"), dirs::home_dir()) {
            (Ok(rest), Some(home)) => home.join(rest),
            _ => p,
        };
    }
    let home = dirs::home_dir().unwrap_or_default();
    if macos {
        return home.join("Library/Application Support/spill/spill.sock");
    }
    match env_path(env, "XDG_RUNTIME_DIR") {
        Some(run) => run.join("spill.sock"),
        None => home.join(".local/state/spill/spill.sock"),
    }
}

/// Leading major.minor.patch of a version string ("v0.8.4-dev" -> (0, 8, 4)).
pub fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let t = text.trim().trim_start_matches('v');
    let mut parts = t.splitn(3, '.');
    let num = |s: &str| s.parse::<u64>().ok();
    let (a, b) = (num(parts.next()?)?, num(parts.next()?)?);
    let c: String = parts
        .next()?
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    Some((a, b, num(&c)?))
}

fn abs(dir: &str) -> String {
    std::path::absolute(Path::new(dir))
        .map_or_else(|_| dir.to_owned(), |p| p.to_string_lossy().into_owned())
}

fn tiers(row: &Value) -> Vec<String> {
    row["tracker_tiers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|u| u.as_str().map(str::to_owned))
        .collect()
}

impl Spill {
    pub async fn connect() -> Result<Self> {
        Self::connect_at(default_socket()).await
    }

    /// Check the daemon at `socket` answers and is new enough.
    pub async fn connect_at(socket: PathBuf) -> Result<Self> {
        let s = Spill { socket };
        let health = s
            .rpc(json!({"op": "health"}), Duration::from_secs(5))
            .await?;
        let version = health["version"]
            .as_str()
            .ok_or_else(|| Error::Unreadable("unexpected answer from spill".into()))?;
        if parse_version(version).is_none_or(|v| v < MIN_VERSION) {
            return Err(Error::Refused(format!(
                "spill {version} is too old; upgrade to spill >= 0.8.4"
            )));
        }
        Ok(s)
    }

    pub async fn rpc(&self, payload: Value, timeout: Duration) -> Result<Value> {
        let call = async {
            let mut sock = tokio::net::UnixStream::connect(&self.socket)
                .await
                .map_err(|e| Error::io(&self.socket, e))?;
            let mut line = serde_json::to_vec(&payload).map_err(|e| Error::Other(e.to_string()))?;
            line.push(b'\n');
            sock.write_all(&line).await?;
            let (mut buf, mut chunk) = (Vec::new(), vec![0u8; 65536]);
            loop {
                let n = sock.read(&mut chunk).await?;
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > MAX_RESPONSE {
                    return Err(Error::Unreadable("spill answer over 64 MiB".into()));
                }
                if chunk[..n].contains(&b'\n') {
                    break;
                }
            }
            Ok::<_, Error>(buf)
        };
        let buf = tokio::time::timeout(timeout, call)
            .await
            .map_err(|_| Error::Timeout("spill did not answer".into()))??;
        let line = buf.split(|b| *b == b'\n').next().unwrap_or_default();
        if line.is_empty() {
            return Err(Error::Unreadable("empty answer from spill".into()));
        }
        let reply: Value =
            serde_json::from_slice(line).map_err(|e| Error::Unreadable(format!("spill: {e}")))?;
        match reply["code"].as_i64() {
            Some(0) => Ok(reply["data"].clone()),
            code => Err(Error::Other(format!(
                "spill ({}): {}",
                code.unwrap_or(-1),
                reply["error"].as_str().unwrap_or("command failed")
            ))),
        }
    }

    async fn call(&self, payload: Value) -> Result<Value> {
        self.rpc(payload, Duration::from_secs(30)).await
    }

    async fn raw(&self) -> Result<Vec<Value>> {
        Ok(
            self.call(json!({"op": "list", "summary": false})).await?["torrents"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
        )
    }

    pub async fn torrents(&self) -> Result<Vec<Entry>> {
        Ok(self.raw().await?.iter().map(Entry::from_spill).collect())
    }

    pub async fn trackers(&self, id: &str) -> Result<Vec<String>> {
        Ok(tiers(&self.call(json!({"op": "get", "id": id})).await?))
    }

    pub async fn torrents_named(&self, name: &str) -> Result<Vec<Named>> {
        let mut found = Vec::new();
        for row in self
            .raw()
            .await?
            .into_iter()
            .filter(|r| r["name"].as_str() == Some(name))
        {
            let files = self.call(json!({"op": "files", "id": row["id"]})).await?;
            // spill's paths are already relative to the torrent's root folder.
            let paths = files["files"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|f| f["padding"].as_bool() != Some(true))
                .filter_map(|f| f["path"].as_str().map(str::to_owned))
                .collect();
            found.push(Named {
                save_path: row["output_dir"].as_str().unwrap_or_default().into(),
                trackers: tiers(&row),
                paths,
            });
        }
        Ok(found)
    }

    pub async fn export(&self, id: &str) -> Result<Vec<u8>> {
        let data = self.call(json!({"op": "export", "id": id})).await?;
        let b64 = data["metainfo"]
            .as_str()
            .ok_or_else(|| Error::Unreadable("spill export: no metainfo".into()))?;
        data_encoding::BASE64
            .decode(b64.as_bytes())
            .map_err(|e| Error::Unreadable(format!("spill export: {e}")))
    }

    /// Resume a torrent retrying with an error. True when it was stuck.
    pub async fn revive(&self, v1: &str) -> Result<bool> {
        match super::find(self.torrents().await?, &[v1]) {
            Some(t) if t.last_error.is_some() => {
                self.call(json!({"op": "resume", "id": t.hash})).await?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    pub async fn add_magnet(&self, magnet: &str, save_dir: &str) -> Result<()> {
        let req = json!({"op": "add", "magnet": magnet, "output_dir": abs(save_dir), "paused": false, "settings": {"announce_all_tiers": true}});
        self.call(req).await.map(|_| ())
    }

    pub async fn add_magnets(&self, urls: &[String]) -> Result<()> {
        for url in urls {
            let req = json!({"op": "add", "magnet": url, "paused": false, "settings": {"announce_all_tiers": true}});
            match self.call(req).await {
                Err(Error::Other(m))
                    if m.starts_with("spill (2)")
                        && m.to_lowercase().contains("already exists") => {}
                other => {
                    other?;
                }
            }
        }
        Ok(())
    }

    pub async fn add(&self, data: &[u8], save_dir: &str, paused: bool) -> Result<Vec<String>> {
        let req = json!({"op": "add", "metainfo": data_encoding::BASE64.encode(data), "output_dir": abs(save_dir), "paused": paused, "settings": {"announce_all_tiers": true}});
        let reply = self.call(req).await?;
        Ok(reply["id"]
            .as_str()
            .map(|s| vec![s.to_owned()])
            .unwrap_or_default())
    }

    pub async fn add_paused_and_recheck(
        &self,
        data: &[u8],
        save_dir: &str,
        v1: &str,
        timeout: Duration,
    ) -> Result<Recheck> {
        let mut id = self.add(data, save_dir, true).await?.into_iter().next();
        let result = async {
            let tid = match &id {
                Some(i) => i.clone(),
                None => super::find(self.torrents().await?, &[v1])
                    .map(|t| t.hash)
                    .ok_or_else(|| Error::Other("spill did not report the added torrent".into()))?,
            };
            id = Some(tid.clone());
            self.call(json!({"op": "recheck", "id": tid})).await?;
            let (start, deadline) = (Instant::now(), Instant::now() + timeout);
            let mut checking = false;
            while Instant::now() < deadline {
                let row = self.call(json!({"op": "get", "id": tid})).await?;
                // A failed recheck can sit in "queued" with a retry time: the error decides first.
                if !row["last_error"].is_null() {
                    break;
                }
                let state = row["state"].as_str().unwrap_or_default();
                let busy = matches!(
                    state,
                    "checking" | "queued" | "starting" | "recovering" | "stopping"
                );
                checking |= busy;
                // The state from before the recheck is no answer until a check was seen or the
                // grace has passed.
                if !busy && (checking || start.elapsed() >= super::RECHECK_GRACE) {
                    if row["completed"].as_bool() == Some(true) {
                        self.call(json!({"op": "resume", "id": tid})).await?;
                        return Ok(Recheck::Seeding);
                    }
                    break;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            self.remove(&tid).await?;
            Ok(Recheck::Incomplete)
        }
        .await;
        if result.is_err()
            && let Some(i) = &id
        {
            let _ = self.remove(i).await;
        }
        result
    }

    pub async fn remove(&self, id: &str) -> Result<()> {
        self.call(json!({"op": "remove", "id": id, "delete_payload": false}))
            .await
            .map(|_| ())
    }

    /// Append a seeding tracker tier, and announce to every tier on a public torrent.
    pub async fn add_tracker(&self, infohash: &str, url: &str) -> Result<()> {
        let row = self.call(json!({"op": "get", "id": infohash})).await?;
        let all_tiers = row["private"].as_bool() != Some(true)
            && row["settings"]["announce_all_tiers"].as_bool() != Some(true);
        let has = tiers(&row).iter().any(|u| u == url);
        let mut values = serde_json::Map::new();
        if all_tiers {
            values.insert("announce_all_tiers".into(), Value::Bool(true));
        }
        if !has {
            let mut t = row["tracker_tiers"].as_array().cloned().unwrap_or_default();
            t.push(json!([url]));
            values.insert("tracker_tiers".into(), Value::Array(t));
        }
        if values.is_empty() {
            return Ok(());
        }
        self.call(json!({"op": "set", "id": row["id"], "values": values}))
            .await
            .map(|_| ())
    }

    pub async fn update_trackers(&self, mine: &str) -> Result<TrackerTally> {
        let mut tally = TrackerTally::default();
        let mut enabled = 0;
        for row in self.raw().await? {
            let urls = tiers(&row);
            let public = row["private"].as_bool() != Some(true);
            if !is_pirateface(&urls) {
                tally.skipped += 1;
                continue;
            }
            if urls.iter().any(|u| u == mine) {
                tally.current += 1;
                // Added straight with `spill add`: it still needs to announce past the first tier.
                if public && row["settings"]["announce_all_tiers"].as_bool() != Some(true) {
                    self.call(json!({"op": "set", "id": row["id"], "values": {"announce_all_tiers": true}})).await?;
                    enabled += 1;
                }
                continue;
            }
            let mut kept: Vec<Value> = row["tracker_tiers"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_array)
                .map(|tier| {
                    tier.iter()
                        .filter(|u| !u.as_str().is_some_and(|u| KEYED.is_match(u)))
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .filter(|t| !t.is_empty())
                .map(Value::Array)
                .collect();
            kept.push(json!([mine]));
            let mut values = json!({"tracker_tiers": kept});
            if public {
                values["announce_all_tiers"] = Value::Bool(true);
            }
            self.call(json!({"op": "set", "id": row["id"], "values": values}))
                .await?;
            tally.added += 1;
        }
        if enabled > 0 {
            tally.extra = format!(" Enabled announce_all_tiers on {enabled} existing torrent(s).");
        }
        Ok(tally)
    }
}
