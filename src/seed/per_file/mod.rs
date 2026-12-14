//! Per-file swarms: for one model as `pf seed` shares it, or for every model already seeded
//! (`pf seed --update-per-file`). The model torrents keep seeding and nothing is downloaded.

mod adder;

use std::path::Path;

pub use adder::{Adder, biggest_file, local_files};

use super::Seeder;
use super::report::{layer_block, print_capped};
use crate::clients::{self, Client, Entry};
use crate::config::MIN_FILE_BYTES;
use crate::error::{Error, Result};

pub const NEEDS_V2: &str =
    "per-file torrents are BitTorrent v2 only and need qBittorrent (Web UI on) or spill";
const NOT_YET: &str = "    Per-file swarms are not available yet.";

#[derive(Debug, Default, Clone, Copy)]
pub struct Counts {
    pub added: usize,
    pub skipped: usize,
}

/// The torrent bytes to read: `data`, or the site's stored copy of the same torrent when `data` does not
/// parse (a client's export can differ from what the site stores).
async fn load(seeder: &Seeder<'_>, data: Vec<u8>, v1: &str) -> Result<Vec<u8>> {
    match crate::torrent::TorrentMeta::parse(&data) {
        Ok(_) => Ok(data),
        Err(e) => {
            let stored = seeder
                .dl
                .site()
                .torrent_bytes(&format!("/api/torrents/{v1}.torrent"))
                .await?
                .ok_or(e)?;
            crate::torrent::TorrentMeta::parse(&stored)?;
            Ok(stored)
        }
    }
}

fn layers(model: Option<&str>, per_file: String, next: Option<String>, report: bool) {
    if report {
        let mut rows = vec![("per-file", per_file)];
        if let Some(m) = model {
            rows.insert(0, ("model", m.to_owned()));
        }
        layer_block(&rows, next);
    }
}

impl Seeder<'_> {
    async fn adder<'c>(&'c self, client: &'c Client) -> Result<Adder<'c>> {
        let mine = crate::account::seeding_tracker(self.dl.site()).await;
        Adder::new(
            client,
            self.dl.site(),
            self.dl.config().seeds_dir.clone(),
            mine,
            self.ask,
        )
        .await
    }

    /// Per-file torrents for the model just added. `verified`: its files were just hashed.
    pub async fn seed_model(
        &self,
        data: &[u8],
        save_dir: &Path,
        v1: &str,
        verified: bool,
        label: Option<&str>,
        report: bool,
    ) -> Counts {
        println!("\n==> Per-file swarms");
        let found = match load(self, data.to_vec(), v1)
            .await
            .and_then(|d| local_files(&d, save_dir))
        {
            Ok(f) => f,
            Err(e) => {
                println!("    Skipped: this torrent's metadata could not be read ({e}).");
                layers(None, "skipped".into(), None, report);
                return Counts::default();
            }
        };
        let Some(found) = found else {
            println!("    Skipped: this torrent is v1 only, so its files have no per-file swarms.");
            let next = Some(label.map_or_else(
                || "pf seed --upgrade".into(),
                |l| format!("pf seed --upgrade {l}"),
            ));
            layers(Some("v1 only"), "skipped".into(), next, report);
            return Counts::default();
        };
        let Some(client) = clients::v2_client().await else {
            println!("    Skipped: {NEEDS_V2}.");
            layers(Some("hybrid v1+v2"), "skipped".into(), None, report);
            return Counts::default();
        };
        let complete = matches!(client.find(&[v1]).await, Ok(Some(e)) if e.progress >= 1.0);
        let verified = verified || complete;
        let mut adder = match self.adder(&client).await {
            Ok(a) => a,
            Err(e) => {
                println!("    Skipped: {e}");
                return Counts::default();
            }
        };
        adder.add_files(&found, v1, verified, label).await;
        if adder.listed == 0 {
            println!("{NOT_YET}");
            layers(Some("hybrid v1+v2"), "skipped".into(), None, report);
            return Counts::default();
        }
        if adder.added.is_empty() && adder.had.is_empty() {
            println!("    None of its files (1 MiB or more) are in another listed upload.");
        } else if verified {
            println!("    Already verified: they seed now.");
        } else {
            println!("    Each is checked against your copy, then seeds.");
        }
        let c = Counts {
            added: adder.added.len(),
            skipped: adder.had.len(),
        };
        layers(
            Some("hybrid v1+v2"),
            format!("{} added, {} skipped", c.added, c.skipped),
            None,
            report,
        );
        c
    }

    /// `pf seed --update-per-file`: per-file torrents for every model already seeded that can have them.
    pub async fn update_per_file(&self) -> Result<()> {
        println!("==> Adding per-file swarms for the Pirate Face torrents you seed");
        let client = clients::v2_client()
            .await
            .ok_or_else(|| Error::Refused(NEEDS_V2.into()))?;
        let mut adder = self.adder(&client).await?;
        let (mut v1_only, mut incomplete) = (Vec::new(), Vec::new());
        for t in client.entries().await? {
            match self.classify(&t, &client).await {
                Some(Class::Ready(found)) => {
                    adder
                        .add_files(&found, &t.infohash_v1, true, Some(&repo_of(&t)))
                        .await
                }
                Some(Class::V1Only) => v1_only.push(repo_of(&t)),
                Some(Class::Incomplete) => incomplete.push(repo_of(&t)),
                None => {}
            }
        }
        if adder.asked > 0 && adder.listed == 0 {
            println!("{NOT_YET}");
        }
        if !v1_only.is_empty() {
            println!(
                "    These are v1 only. `pf seed --upgrade` switches any their uploader made hybrid; if you uploaded one, run `pf seed --upgrade org/model`:"
            );
            print_capped(&v1_only);
        }
        if !incomplete.is_empty() {
            println!("    These aren't complete yet:");
            print_capped(&incomplete);
        }
        let (added, had) = (adder.added.len(), adder.had.len());
        let mut rows = Vec::new();
        if added + had > 0 {
            rows.push(("model", "hybrid v1+v2".to_owned()));
        }
        if v1_only.len() == 1 && added + had == 0 {
            rows.push(("model", "v1 only".into()));
        } else if !v1_only.is_empty() {
            rows.push(("v1 only", v1_only.len().to_string()));
        }
        if !incomplete.is_empty() {
            rows.push(("incomplete", incomplete.len().to_string()));
        }
        let none = !v1_only.is_empty() && added + had == 0 && incomplete.is_empty();
        rows.push((
            "per-file",
            if none {
                "skipped".into()
            } else {
                format!("{added} added, {had} skipped")
            },
        ));
        let next = match v1_only.len() {
            0 => None,
            1 => Some(format!("pf seed --upgrade {}", v1_only[0])),
            _ => Some("pf seed --upgrade".into()),
        };
        layer_block(&rows, next);
        Ok(())
    }

    /// What one client torrent is to the per-file layer, or None to leave it alone: per-file torrents
    /// themselves (no v1), torrents pf did not seed (no Pirate Face tracker) and tiny models.
    async fn classify(&self, t: &Entry, client: &Client) -> Option<Class> {
        if t.infohash_v1.is_empty() {
            return None;
        }
        let run = async {
            if !clients::is_pirateface(&client.trackers(&t.hash).await?) {
                return Ok(None);
            }
            let data = load(self, client.export(&t.hash).await?, &t.infohash_v1).await?;
            if biggest_file(&data)? < MIN_FILE_BYTES {
                return Ok(None);
            }
            Ok::<_, Error>(Some(local_files(&data, Path::new(&t.save_path))?))
        };
        match run.await {
            Ok(None) => None,
            Ok(Some(None)) => Some(Class::V1Only),
            Ok(Some(Some(found))) if t.progress >= 1.0 && !found.is_empty() => {
                Some(Class::Ready(found))
            }
            Ok(Some(Some(_))) => Some(Class::Incomplete),
            Err(e) => {
                let n = if t.name.is_empty() { &t.hash } else { &t.name };
                println!("    Skipped {n}: {e}");
                None
            }
        }
    }
}

enum Class {
    Ready(Vec<(std::path::PathBuf, String)>),
    V1Only,
    Incomplete,
}

/// The repo a model torrent belongs to: pf seeds into `<SEEDS>/<author>--<model>/files`, so the parent of
/// its save folder names it. Otherwise the torrent's name.
pub fn repo_of(t: &Entry) -> String {
    let folder = Path::new(&t.save_path)
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if folder.contains("--") {
        return folder.replacen("--", "/", 1);
    }
    if t.name.is_empty() {
        t.hash.chars().take(8).collect()
    } else {
        t.name.clone()
    }
}
