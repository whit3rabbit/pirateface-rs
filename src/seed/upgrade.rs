//! `pf seed --upgrade`: move v1-only Pirate Face torrents to hybrid (v1 + v2) ones, whose files get
//! per-file swarms.
//!
//! With a repo (its uploader): rebuild your v1 torrent as a hybrid from the copy your client seeds, same
//! name and paths, and have the site list it in place of the old one; seed it from the same files, drop
//! the old torrent (files stay) and add the per-file swarms. `--mine`: the same for every listed v1
//! torrent you submitted. Without a repo (any seeder): switch every replaced v1 torrent in the client to
//! its replacement, so you keep seeding the swarm that is listed.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::json;

use super::Seeder;
use super::per_file::{Counts, NEEDS_V2};
use super::report::{layer_block, print_capped};
use crate::api::TorrentStatus;
use crate::clients::{self, Client, Entry, Recheck};
use crate::error::{Error, Result};
use crate::torrent::TorrentMeta;
use crate::torrent::hybrid::{self, Options};
use crate::util::text::printable;

/// The superseded note must never hold up `pf seed`: the whole scan gets this long.
const NUDGE_BUDGET: Duration = Duration::from_secs(10);

async fn v2_or_fail() -> Result<Client> {
    clients::v2_client()
        .await
        .ok_or_else(|| Error::Refused(NEEDS_V2.into()))
}

impl Seeder<'_> {
    /// (bytes, meta) of the repo's listed v1-only torrent (or the one with this infohash, which the
    /// site redirects to its hybrid once upgraded); None when it is hybrid already.
    async fn listed_v1(
        &self,
        repo: &str,
        infohash: Option<&str>,
    ) -> Result<Option<(Vec<u8>, TorrentMeta)>> {
        let (site, api) = (self.dl.site(), &self.dl.config().api);
        let old = match infohash {
            Some(h) => {
                site.torrent_bytes(&format!("/api/torrents/{h}.torrent"))
                    .await
            }
            None => super::quant::torrent_file(site, repo, None).await,
        }
        .map_err(|_| Error::Refused(format!("could not reach {api}")))?
        .ok_or_else(|| {
            Error::Refused(format!(
                "Pirate Face has no .torrent for {repo} you can use. See {api}/{repo}"
            ))
        })?;
        let meta = TorrentMeta::parse(&old).map_err(|e| {
            Error::Refused(format!(
                "{repo}'s listed .torrent lists paths pf won't write: {e}"
            ))
        })?;
        if meta.info_hash_v2.is_some() {
            println!(
                "==> {repo} is already hybrid. If you still seed its v1 torrent, switch with: pf seed --upgrade"
            );
            return Ok(None);
        }
        if meta.single {
            return Err(Error::Refused(
                "this is a single-file torrent: its file already has one swarm".into(),
            ));
        }
        Ok(Some((old, meta)))
    }

    /// Rebuild one listed v1 torrent as a hybrid and relist it. None when it is hybrid already.
    pub async fn upgrade_one(
        &self,
        client: &Client,
        key: &str,
        repo: &str,
        infohash: Option<&str>,
        report: bool,
    ) -> Result<Option<Counts>> {
        let Some((_, meta)) = self.listed_v1(repo, infohash).await? else {
            return Ok(None);
        };
        let v1 = &meta.info_hash_v1;
        let entry = client.find(&[v1]).await?.filter(|e| e.progress >= 1.0).ok_or_else(|| {
            Error::Refused(format!("{} must hold {repo}'s torrent complete. Run pf seed {repo}, let it finish, rerun", client.name()))
        })?;
        let folder = PathBuf::from(&entry.save_path).join(&meta.name);
        for f in &meta.files {
            let p = folder.join(&f.path);
            if !std::fs::metadata(&p).is_ok_and(|m| m.is_file() && m.len() == f.size) {
                return Err(Error::Refused(format!(
                    "{} is missing or has the wrong size",
                    p.display()
                )));
            }
        }
        println!(
            "==> Rebuilding {repo} as a hybrid torrent from {}",
            folder.display()
        );
        let trackers = self.dl.site().trackers(Some(key)).await;
        let paths: Vec<String> = meta.files.iter().map(|f| f.path.clone()).collect();
        let (f2, tr, progress) = (folder.clone(), trackers.clone(), self.progress.clone());
        let total = meta
            .files
            .iter()
            .fold(0u64, |sum, f| sum.saturating_add(f.size));
        // Same name and paths as the v1 torrent, so the same folder serves both.
        let built = tokio::task::spawn_blocking(move || {
            let advance = |n: u64| progress.advance(n);
            let opts = Options {
                keep_sums: true,
                on_bytes: Some(&advance),
                ..Default::default()
            };
            progress.start(total);
            let built = hybrid::build(&f2, Some(paths), &tr, None, opts);
            progress.finish();
            built
        })
        .await
        .map_err(|e| Error::Other(e.to_string()))??;
        let manifest: Vec<_> = built
            .sums
            .iter()
            .map(|(p, h)| json!({"path": p, "sha256": h}))
            .collect();
        let body = json!({"from": v1, "torrent": data_encoding::BASE64.encode(&built.torrent), "manifest": manifest});
        let (code, answer) = self.dl.site().upgrade(key, &body).await?;
        if code != 200 {
            let why = answer["error"].as_str().map_or_else(
                || printable(&answer.to_string()).into_owned(),
                |e| printable(e).into_owned(),
            );
            return Err(Error::Refused(format!(
                "Pirate Face did not take the upgrade (HTTP {code}): {why}"
            )));
        }
        println!(
            "    Listed in place of the v1 torrent: {}/{repo}",
            self.dl.config().api
        );
        if !client.has(&built.v1).await? {
            client
                .add_verified(&built.torrent, &entry.save_path)
                .await?; // every byte was just hashed
        }
        if entry.infohash_v2.is_empty() {
            client.remove(&entry.hash).await?; // only a v1-only entry; never drop a hybrid
        }
        println!(
            "    Seeding the hybrid ({}) from the same files; the v1 torrent is out of {}.",
            built.v1,
            client.name()
        );
        println!("    Seeders of the old torrent get told to switch: pf seed --upgrade");
        let save = PathBuf::from(&entry.save_path);
        Ok(Some(
            self.seed_model(&built.torrent, &save, &built.v1, true, Some(repo), report)
                .await,
        ))
    }

    /// `pf seed --upgrade REPO`.
    pub async fn rebuild(&self, repo: &str) -> Result<()> {
        let key = crate::account::load_key(self.dl.config(), self.ask)?;
        if self
            .upgrade_one(&v2_or_fail().await?, &key, repo, None, true)
            .await?
            .is_none()
        {
            layer_block(
                &[("model", "hybrid v1+v2".into())],
                Some("pf seed --upgrade".into()),
            );
        }
        Ok(())
    }

    /// `pf seed --upgrade --mine`: every listed v1 torrent this account submitted. Keeps going past
    /// failures and lists them at the end. Safe to rerun.
    pub async fn upgrade_mine(&self) -> Result<()> {
        let key = crate::account::load_key(self.dl.config(), self.ask)?;
        let client = v2_or_fail().await?;
        let api = &self.dl.config().api;
        let mine = self.dl.site().my_torrents(&key).await.ok_or_else(|| {
            Error::Refused(format!(
                "could not list your torrents from {api} (key rejected or site down)"
            ))
        })?;
        if mine.is_empty() {
            println!("    You have no listed v1-only torrents to upgrade.");
            return Ok(());
        }
        println!("==> Upgrading your {} listed v1 torrents", mine.len());
        let (mut upgraded, mut already, mut problems) = (Vec::new(), 0, Vec::new());
        for row in &mine {
            let repo = row["repo"].as_str().unwrap_or_default();
            match self
                .upgrade_one(&client, &key, repo, row["infohash"].as_str(), false)
                .await
            {
                Ok(Some(c)) => upgraded.push(c),
                Ok(None) => already += 1,
                Err(e) => problems.push(format!(
                    "{}: {}",
                    printable(repo),
                    printable(&e.to_string())
                )),
            }
        }
        let (added, skipped) = upgraded
            .iter()
            .fold((0, 0), |(a, s), c| (a + c.added, s + c.skipped));
        let mut rows = vec![
            (
                "model",
                format!("{} upgraded, {already} already hybrid", upgraded.len()),
            ),
            ("per-file", format!("{added} added, {skipped} skipped")),
        ];
        if !problems.is_empty() {
            rows.push(("could not", problems.len().to_string()));
        }
        let next = (upgraded.is_empty() && already > 0 && problems.is_empty())
            .then(|| "pf seed --upgrade".to_owned());
        layer_block(&rows, next);
        if !problems.is_empty() {
            println!("    Not upgraded:");
            print_capped(&problems);
        }
        Ok(())
    }

    /// The site's record of a v1-only Pirate Face torrent in the client, if it was replaced.
    async fn replacement(&self, client: &Client, t: &Entry) -> Option<TorrentStatus> {
        if !t.infohash_v2.is_empty()
            || !clients::is_pirateface(&client.trackers(&t.hash).await.ok()?)
        {
            return None;
        }
        let id = if t.infohash_v1.is_empty() {
            &t.hash
        } else {
            &t.infohash_v1
        };
        let s = self.dl.site().torrent_status(id).await?;
        (s.status.as_deref() == Some("superseded") && s.superseded_by.is_some()).then_some(s)
    }

    /// `pf seed --upgrade`: add each replacement on the same files, then drop the replaced torrent. The
    /// client checks the files against the new torrent; nothing is downloaded.
    pub async fn switch_all(&self) -> Result<()> {
        let client = v2_or_fail().await?;
        println!(
            "==> Switching replaced Pirate Face torrents in {}",
            client.name()
        );
        let key = crate::account::load_key(self.dl.config(), self.ask)?;
        let trackers = self.dl.site().trackers(Some(&key)).await;
        let (mut switched, mut skipped) = (0, 0);
        for t in client.entries().await? {
            let Some(status) = self.replacement(&client, &t).await else {
                continue;
            };
            match self.switch(&client, &t, &status, &trackers).await {
                Ok(true) => switched += 1,
                Ok(false) => skipped += 1,
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(e) => {
                    println!(
                        "    Skipped {}: {}",
                        printable(&t.name),
                        printable(&e.to_string())
                    );
                    skipped += 1;
                }
            }
        }
        let next = (switched > 0).then(|| "pf seed --update-per-file".to_owned());
        layer_block(
            &[("model", format!("{switched} switched, {skipped} skipped"))],
            next,
        );
        Ok(())
    }

    async fn switch(
        &self,
        client: &Client,
        t: &Entry,
        status: &TorrentStatus,
        trackers: &[String],
    ) -> Result<bool> {
        let new = status.superseded_by.as_deref().unwrap_or_default();
        if !new.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(false);
        }
        if !client.has(new).await? {
            let data = self
                .dl
                .site()
                .torrent_bytes(&format!("/api/torrents/{new}.torrent"))
                .await?;
            let meta = data.as_deref().and_then(|d| TorrentMeta::parse(d).ok());
            let same_name = meta.as_ref().is_some_and(|m| m.name == t.name);
            let (Some(data), Some(meta)) = (data.filter(|_| same_name), meta) else {
                // Another name would download everything again.
                let repo = status.repo.as_deref().unwrap_or_default();
                println!(
                    "    Skipped {}: get its replacement at {}/{}",
                    printable(&t.name),
                    self.dl.config().api,
                    printable(repo)
                );
                return Ok(false);
            };
            // The old torrent's folder may hold links into the model cache: the replacement is added
            // stopped and rechecked, and only a complete match seeds. Anything else is removed again,
            // so a client never downloads into those links.
            let status = client
                .recheck_until(
                    &super::package::with_trackers(&data, trackers)?,
                    &t.save_path,
                    &meta.info_hash_v1,
                    self.dl.cancel_token(),
                )
                .await?;
            if status == Recheck::Incomplete {
                println!(
                    "    Skipped {}: its replacement does not match the files on disk; kept the old torrent",
                    printable(&t.name)
                );
                return Ok(false);
            }
        }
        client.remove(&t.hash).await?;
        Ok(true)
    }

    /// A best-effort note, never fatal and never slow: replaced torrents in the client and how to
    /// switch them. Only those called `name` and for `repo`, when given.
    pub async fn nudge(&self, repo: Option<&str>, name: Option<&str>) {
        let mut found: Vec<String> = Vec::new();
        let scan = async {
            let Some(client) = clients::v2_client().await else {
                return;
            };
            let Ok(entries) = client.entries().await else {
                return;
            };
            for t in entries.iter().filter(|t| name.is_none_or(|n| t.name == n)) {
                let Some(s) = self.replacement(&client, t).await else {
                    continue;
                };
                if repo.is_some() && s.repo.as_deref() != repo {
                    continue;
                }
                found.push(s.repo.unwrap_or_default());
            }
        };
        let _ = tokio::time::timeout(NUDGE_BUDGET, scan).await;
        if found.is_empty() {
            return;
        }
        let mut repos: Vec<&str> = found
            .iter()
            .map(String::as_str)
            .filter(|r| !r.is_empty())
            .collect();
        repos.sort();
        repos.dedup();
        let names = if repos.is_empty() {
            "your torrents".to_owned()
        } else {
            repos.join(", ")
        };
        println!(
            "    {} superseded torrent(s) in your torrent client ({}): switch with: pf seed --upgrade",
            found.len(),
            printable(&names)
        );
    }
}
