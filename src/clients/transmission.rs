//! Transmission over its RPC (TR_HOST, TR_AUTH=user:pass). 409 hands out the session id to retry with.

use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::{KEYED, TrackerTally, is_pirateface};
use crate::config::{Env, env_text, process_env};
use crate::error::{Error, Result};

pub struct Transmission {
    http: Client,
    url: String,
    auth: Option<String>,
    session: Mutex<Option<String>>,
    version: i64,
}

/// TR_HOST (host:port or a URL; the RPC path is added unless it ends in /rpc) and TR_AUTH (user:pass).
pub(super) fn env_endpoint(env: Env) -> (String, Option<String>) {
    let host = env_text(env, "TR_HOST")
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "localhost:9091".into());
    let url = if host.starts_with("http") {
        host
    } else {
        format!("http://{host}")
    };
    let url = if url.ends_with("/rpc") {
        url
    } else {
        format!("{}/transmission/rpc", url.trim_end_matches('/'))
    };
    let auth = env_text(env, "TR_AUTH")
        .filter(|a| !a.is_empty())
        .map(|a| format!("Basic {}", data_encoding::BASE64.encode(a.as_bytes())));
    (url, auth)
}

impl Transmission {
    pub async fn connect() -> Result<Self> {
        let (url, auth) = env_endpoint(&process_env);
        Self::connect_to(url, auth).await
    }

    /// Open an RPC session at `url` (the full .../rpc URL), with an Authorization header value.
    pub async fn connect_to(url: String, auth: Option<String>) -> Result<Self> {
        let mut t = Transmission {
            http: crate::net::local_client()?,
            url,
            auth,
            session: Mutex::new(None),
            version: 0,
        };
        let v = t
            .rpc("session-get", json!({"fields": ["rpc-version"]}))
            .await?;
        t.version = v.get("rpc-version").and_then(Value::as_i64).unwrap_or(0);
        Ok(t)
    }

    pub async fn rpc(&self, method: &str, args: Value) -> Result<Value> {
        let body = json!({"method": method, "arguments": args});
        for _ in 0..2 {
            let mut req = self.http.post(&self.url).json(&body);
            if let Some(a) = &self.auth {
                req = req.header("Authorization", a);
            }
            if let Some(s) = self.session.lock().await.as_ref() {
                req = req.header("X-Transmission-Session-Id", s);
            }
            let resp = req.send().await?;
            match resp.status() {
                StatusCode::UNAUTHORIZED => {
                    return Err(Error::Refused(
                        "Transmission refused the login: check TR_AUTH (user:pass)".into(),
                    ));
                }
                StatusCode::CONFLICT => {
                    let id = resp
                        .headers()
                        .get("X-Transmission-Session-Id")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    *self.session.lock().await = id;
                    continue;
                }
                s if !s.is_success() => {
                    return Err(Error::Other(format!("Transmission: HTTP {}", s.as_u16())));
                }
                _ => {}
            }
            let out: Value =
                serde_json::from_slice(&crate::net::read_limited(resp, 64 << 20).await?)
                    .map_err(|e| Error::Unreadable(format!("Transmission: {e}")))?;
            if out.get("result").and_then(Value::as_str) != Some("success") {
                return Err(Error::Other(format!("Transmission: {}", out["result"])));
            }
            return Ok(out.get("arguments").cloned().unwrap_or(Value::Null));
        }
        Err(Error::Other("no Transmission session id".into()))
    }

    async fn torrents(&self, fields: &[&str]) -> Result<Vec<Value>> {
        let v = self.rpc("torrent-get", json!({"fields": fields})).await?;
        Ok(v["torrents"].as_array().cloned().unwrap_or_default())
    }

    pub async fn has(&self, v1: &str) -> Result<bool> {
        let v = self
            .rpc("torrent-get", json!({"ids": [v1], "fields": ["id"]}))
            .await?;
        Ok(v["torrents"].as_array().is_some_and(|a| !a.is_empty()))
    }

    pub async fn add(&self, data: &[u8], save_dir: &str) -> Result<()> {
        let args =
            json!({"metainfo": data_encoding::BASE64.encode(data), "download-dir": save_dir});
        self.rpc("torrent-add", args).await.map(|_| ())
    }

    pub async fn update_trackers(&self, mine: &str) -> Result<TrackerTally> {
        let mut tally = TrackerTally::default();
        let mut changed = Vec::new();
        for t in self.torrents(&["id", "trackers"]).await? {
            let trackers = t["trackers"].as_array().cloned().unwrap_or_default();
            let url = |x: &Value| x["announce"].as_str().unwrap_or_default().to_owned();
            let urls: Vec<String> = trackers.iter().map(url).collect();
            if !is_pirateface(&urls) {
                tally.skipped += 1;
                continue;
            }
            if urls.iter().any(|u| u == mine) {
                tally.current += 1;
                continue;
            }
            let id = t["id"].clone();
            // A key replaced at /account: the old keyed tracker goes.
            let keep: Vec<&Value> = trackers
                .iter()
                .filter(|x| !KEYED.is_match(&url(x)))
                .collect();
            if self.version >= 17 {
                // Transmission 4: trackerList, one tier per blank-line block.
                let mut tiers: std::collections::BTreeMap<i64, Vec<String>> = Default::default();
                for x in keep {
                    tiers
                        .entry(x["tier"].as_i64().unwrap_or(0))
                        .or_default()
                        .push(url(x));
                }
                let lines: Vec<String> = tiers.values().map(|v| v.join("\n")).collect();
                let list = format!("{}\n\n{mine}", lines.join("\n\n"));
                self.rpc("torrent-set", json!({"ids": [id], "trackerList": list}))
                    .await?;
            } else {
                let old: Vec<&Value> = trackers
                    .iter()
                    .filter(|x| KEYED.is_match(&url(x)))
                    .map(|x| &x["id"])
                    .collect();
                if !old.is_empty() {
                    self.rpc("torrent-set", json!({"ids": [id], "trackerRemove": old}))
                        .await?;
                }
                self.rpc("torrent-set", json!({"ids": [id], "trackerAdd": [mine]}))
                    .await?;
            }
            tally.added += 1;
            changed.push(id);
        }
        if !changed.is_empty() {
            self.rpc("torrent-reannounce", json!({"ids": changed}))
                .await?;
        }
        Ok(tally)
    }

    /// (save folder, tracker URLs, paths inside the torrent) of each torrent called `name`.
    pub async fn torrents_named(&self, name: &str) -> Result<Vec<super::Named>> {
        let prefix = format!("{name}/");
        Ok(self
            .torrents(&["name", "downloadDir", "trackers", "files"])
            .await?
            .into_iter()
            .filter(|t| t["name"].as_str() == Some(name))
            .map(|t| super::Named {
                save_path: t["downloadDir"].as_str().unwrap_or_default().into(),
                trackers: t["trackers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|x| x["announce"].as_str().map(str::to_owned))
                    .collect(),
                paths: t["files"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|f| f["name"].as_str())
                    .map(|n| n.strip_prefix(&prefix).unwrap_or(n).to_owned())
                    .collect(),
            })
            .collect())
    }
}
