//! qBittorrent over its Web API v2 (QBT_URL, QBT_USER, QBT_PASS). The session cookie from auth/login is
//! carried by hand (one cookie, one host), and a Referer is sent as the Web UI's CSRF check wants.

use std::time::{Duration, Instant};

use reqwest::{Client, StatusCode};
use serde_json::Value;

use super::{Entry, Named, Recheck, multipart};
use crate::config::{Env, env_text, process_env};
use crate::error::{Error, Result};
use crate::util::patterns::is_hex;

pub(super) fn valid_hash(hash: &str) -> Result<&str> {
    if is_hex(hash, 40) || is_hex(hash, 64) {
        Ok(hash)
    } else {
        Err(Error::Invalid("invalid torrent infohash".into()))
    }
}

pub struct QBittorrent {
    http: Client,
    base: String,
    /// The session cookies auth/login set, renewed when the session lapses.
    cookie: std::sync::Mutex<Option<String>>,
    /// QBT_USER and QBT_PASS, kept to log in again: the Web UI ends a session after an hour by
    /// default, and a long hashing run outlives it.
    login: Option<(String, String)>,
}

#[derive(Clone)]
pub enum Body<'a> {
    None,
    Form(&'a [(&'a str, &'a str)]),
    Multipart(Vec<u8>, String),
}

/// QBT_URL (default the local Web UI), and QBT_USER/QBT_PASS when the UI wants a login.
pub(super) fn env_login(env: Env) -> (String, Option<String>, String) {
    let base = env_text(env, "QBT_URL")
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| "http://localhost:8080".into())
        .trim_end_matches('/')
        .to_owned();
    let user = env_text(env, "QBT_USER")
        .map(|u| u.trim().to_owned())
        .filter(|u| !u.is_empty());
    (base, user, env_text(env, "QBT_PASS").unwrap_or_default())
}

impl QBittorrent {
    pub async fn connect() -> Result<Self> {
        let (base, user, pass) = env_login(&process_env);
        Self::connect_to(base, user, &pass).await
    }

    /// Log in to the Web UI at `base` (no login when `user` is None).
    pub async fn connect_to(base: String, user: Option<String>, pass: &str) -> Result<Self> {
        let q = QBittorrent {
            http: crate::net::local_client()?,
            base,
            cookie: std::sync::Mutex::new(None),
            login: user.map(|u| (u, pass.to_owned())),
        };
        // No login needed when "Bypass authentication for clients on localhost" is on.
        q.log_in().await?;
        // Whatever auth/login answers, a 403 on any API call means we are not let in.
        match q.call("app/version", Body::None).await {
            Err(Error::Refused(_)) => Err(Error::Refused(
                "qBittorrent refused the login: check QBT_USER and QBT_PASS".into(),
            )),
            other => other.map(|_| q),
        }
    }

    /// Log in when there are credentials, keeping every cookie the answer sets: newer builds name the
    /// session cookie after the port (`QBT_SID_<port>`), older ones `SID`.
    async fn log_in(&self) -> Result<()> {
        let Some((user, pass)) = &self.login else {
            return Ok(());
        };
        let resp = self
            .request(
                "auth/login",
                Body::Form(&[("username", user), ("password", pass)]),
            )
            .await?;
        let pairs: Vec<&str> = resp
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .filter_map(|c| c.split(';').next().map(str::trim))
            .filter(|p| p.contains('='))
            .collect();
        let cookie = (!pairs.is_empty()).then(|| pairs.join("; "));
        if let Ok(mut c) = self.cookie.lock() {
            *c = cookie;
        }
        Ok(())
    }

    async fn request(&self, path: &str, body: Body<'_>) -> Result<reqwest::Response> {
        let url = format!("{}/api/v2/{path}", self.base);
        let mut req = match body {
            Body::None => self.http.get(&url),
            Body::Form(f) => {
                let body = url::form_urlencoded::Serializer::new(String::new())
                    .extend_pairs(f)
                    .finish();
                self.http
                    .post(&url)
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body(body)
            }
            Body::Multipart(b, ct) => self.http.post(&url).header("Content-Type", ct).body(b),
        };
        req = req.header("Referer", &self.base);
        let cookie = self.cookie.lock().ok().and_then(|c| c.clone());
        if let Some(c) = cookie {
            req = req.header("Cookie", c);
        }
        Ok(req.send().await?)
    }

    /// The answer's text. 403 is `Refused`; 404 is `NotFound` (an endpoint an older build lacks).
    pub async fn call(&self, path: &str, body: Body<'_>) -> Result<Vec<u8>> {
        let retry = self.login.as_ref().map(|_| body.clone());
        let mut resp = self.request(path, body).await?;
        // A lapsed session answers 403: log in again once and repeat the call.
        if resp.status() == StatusCode::FORBIDDEN
            && let Some(body) = retry
        {
            self.log_in().await?;
            resp = self.request(path, body).await?;
        }
        match resp.status() {
            StatusCode::FORBIDDEN => Err(Error::Refused(format!("qBittorrent: {path}: forbidden"))),
            StatusCode::NOT_FOUND => Err(Error::NotFound(format!("qBittorrent: {path}"))),
            StatusCode::CONFLICT => Err(Error::Refused(format!(
                "qBittorrent refused {path} (it may already have this torrent)"
            ))),
            s if !s.is_success() => Err(Error::Other(format!(
                "qBittorrent: {path}: HTTP {}",
                s.as_u16()
            ))),
            _ => crate::net::read_limited(resp, 256 << 20).await,
        }
    }

    pub(super) async fn json(&self, path: &str) -> Result<Value> {
        serde_json::from_slice(&self.call(path, Body::None).await?)
            .map_err(|e| Error::Unreadable(format!("qBittorrent: {path}: {e}")))
    }

    pub async fn torrents(&self) -> Result<Vec<Entry>> {
        let v = self.json("torrents/info").await?;
        Ok(v.as_array()
            .into_iter()
            .flatten()
            .map(Entry::from_qbt)
            .collect())
    }

    pub async fn trackers(&self, hash: &str) -> Result<Vec<String>> {
        let hash = valid_hash(hash)?;
        let v = self.json(&format!("torrents/trackers?hash={hash}")).await?;
        Ok(v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x["url"].as_str())
            .filter(|u| u.contains("://"))
            .map(str::to_owned)
            .collect())
    }

    pub async fn torrents_named(&self, name: &str) -> Result<Vec<Named>> {
        let prefix = format!("{name}/");
        let mut found = Vec::new();
        for t in self
            .torrents()
            .await?
            .into_iter()
            .filter(|t| t.name == name)
        {
            let files = self
                .json(&format!("torrents/files?hash={}", t.hash))
                .await?;
            let paths = files
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|f| f["name"].as_str())
                .map(|n| n.strip_prefix(&prefix).unwrap_or(n).to_owned())
                .collect();
            let trackers = self.trackers(&t.hash).await?;
            found.push(Named {
                save_path: t.save_path,
                trackers,
                paths,
            });
        }
        Ok(found)
    }

    /// The .torrent of a torrent in the client (qBittorrent 4.5 or later).
    pub async fn export(&self, hash: &str) -> Result<Vec<u8>> {
        let hash = valid_hash(hash)?;
        self.call(&format!("torrents/export?hash={hash}"), Body::None)
            .await
    }

    async fn start(&self, hash: &str) -> Result<()> {
        let hash = valid_hash(hash)?;
        // torrents/start replaced torrents/resume in qBittorrent 5.0; 404 means the older build.
        match self
            .call("torrents/start", Body::Form(&[("hashes", hash)]))
            .await
        {
            Err(Error::NotFound(_)) => self
                .call("torrents/resume", Body::Form(&[("hashes", hash)]))
                .await
                .map(|_| ()),
            other => other.map(|_| ()),
        }
    }

    /// Recheck and resume a torrent left in missingFiles or error. True when it was stuck.
    pub async fn revive(&self, v1: &str) -> Result<bool> {
        let Some(t) = super::find(self.torrents().await?, &[v1]) else {
            return Ok(false);
        };
        if !matches!(t.state.as_str(), "missingFiles" | "error") {
            return Ok(false);
        }
        // Start before the recheck: a recheck on a stopped torrent re-stops it afterwards.
        self.start(&t.hash).await?;
        self.call("torrents/recheck", Body::Form(&[("hashes", &t.hash)]))
            .await?;
        Ok(true)
    }

    async fn add_multipart(&self, fields: Vec<(String, Vec<u8>, Option<&str>)>) -> Result<String> {
        let (body, ct) = multipart(fields);
        let answer = self.call("torrents/add", Body::Multipart(body, ct)).await?;
        let answer = String::from_utf8_lossy(&answer).trim().to_owned();
        if answer == "Fails." {
            return Err(Error::Other("qBittorrent did not take it".into()));
        }
        Ok(answer)
    }

    /// Magnets with qBittorrent's default save path; trackers in each magnet are announced to.
    pub async fn add_magnets(&self, urls: &[String]) -> Result<()> {
        self.add_multipart(vec![("urls".into(), urls.join("\r\n").into_bytes(), None)])
            .await
            .map(|_| ())
    }

    pub async fn add_magnet(&self, magnet: &str, save_dir: &str) -> Result<()> {
        let f = |k: &str, v: &str| (k.to_owned(), v.as_bytes().to_vec(), None);
        // Started: qBittorrent 4 reads paused, 5 reads stopped.
        let fields = vec![
            f("savepath", save_dir),
            f("paused", "false"),
            f("stopped", "false"),
            f("urls", magnet),
        ];
        self.add_multipart(fields).await.map(|_| ())
    }

    /// Add .torrent bytes; returns the ids qBittorrent reports for it (newer builds only).
    pub async fn add(&self, data: &[u8], save_dir: &str, stopped: bool) -> Result<Vec<String>> {
        self.add_with(data, save_dir, stopped, false).await
    }

    /// `skip_checking`: the files were just verified against this torrent's own hashes, so qBittorrent
    /// seeds without re-reading them. Peers still check every block they get.
    pub async fn add_with(
        &self,
        data: &[u8],
        save_dir: &str,
        stopped: bool,
        skip_checking: bool,
    ) -> Result<Vec<String>> {
        let f = |k: &str, v: &str| (k.to_owned(), v.as_bytes().to_vec(), None);
        let mut fields = vec![f("savepath", save_dir)];
        if stopped {
            fields.push(f("paused", "true"));
            fields.push(f("stopped", "true"));
        }
        if skip_checking {
            fields.push(f("skip_checking", "true"));
        }
        fields.push(("torrents".into(), data.to_vec(), Some("model.torrent")));
        let answer = self.add_multipart(fields).await?;
        Ok(serde_json::from_str::<Value>(&answer)
            .ok()
            .and_then(|v| v["added_torrent_ids"].as_array().cloned())
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect())
    }

    /// Add stopped, recheck, and start only a complete verified match; anything else is removed again
    /// (files stay on disk).
    pub async fn add_paused_and_recheck(
        &self,
        data: &[u8],
        save_dir: &str,
        v1: &str,
        timeout: Duration,
    ) -> Result<Recheck> {
        // The cleanup below removes whatever answers to these ids, so it must only ever find the
        // torrent this call added: a torrent the user already had is left alone.
        if super::find(self.torrents().await?, &[v1]).is_some() {
            return Err(Error::Refused(
                "qBittorrent already has this torrent; pf left it as it is".into(),
            ));
        }
        let mut ids = vec![v1.to_owned()];
        let result = async {
            ids.extend(self.add(data, save_dir, true).await?);
            let idr: Vec<&str> = ids.iter().map(String::as_str).collect();
            let deadline = Instant::now() + Duration::from_secs(30);
            let hash = loop {
                if let Some(t) = super::find(self.torrents().await?, &idr) {
                    break t.hash;
                }
                if Instant::now() > deadline {
                    return Err(Error::Other(
                        "qBittorrent did not report the added torrent".into(),
                    ));
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            };
            self.call("torrents/recheck", Body::Form(&[("hashes", &hash)]))
                .await?;
            let (start, deadline) = (Instant::now(), Instant::now() + timeout);
            let mut checking = false;
            while Instant::now() < deadline {
                let mut with = idr.clone();
                with.push(&hash);
                let Some(t) = super::find(self.torrents().await?, &with) else {
                    return Err(Error::Other(
                        "qBittorrent removed the torrent during its recheck".into(),
                    ));
                };
                let now_checking = t.state.to_lowercase().contains("check");
                checking |= now_checking;
                // Right after the request the torrent may still show its state from before the
                // recheck: that is no answer until a check was seen or the grace has passed.
                if !now_checking && (checking || start.elapsed() >= super::RECHECK_GRACE) {
                    if t.amount_left == 0 && t.progress >= 1.0 {
                        self.start(&hash).await?;
                        return Ok(Recheck::Seeding);
                    }
                    break;
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            self.remove(&hash).await?;
            Ok(Recheck::Incomplete)
        }
        .await;
        if result.is_err() {
            let idr: Vec<&str> = ids.iter().map(String::as_str).collect();
            if let Ok(Some(t)) = self.torrents().await.map(|ts| super::find(ts, &idr)) {
                let _ = self.remove(&t.hash).await;
            }
        }
        result
    }

    /// Remove a torrent, keeping its files.
    pub async fn remove(&self, hash: &str) -> Result<()> {
        let hash = valid_hash(hash)?;
        self.call(
            "torrents/delete",
            Body::Form(&[("hashes", hash), ("deleteFiles", "false")]),
        )
        .await
        .map(|_| ())
    }

    /// Seed past the queue limit. qBittorrent ids a v2 torrent by its v2 hash cut to 40 digits.
    pub async fn force_start(&self, v2: &str) -> Result<()> {
        let id = &valid_hash(v2)?[..40];
        self.call(
            "torrents/setForceStart",
            Body::Form(&[("hashes", id), ("value", "true")]),
        )
        .await
        .map(|_| ())
    }
}
