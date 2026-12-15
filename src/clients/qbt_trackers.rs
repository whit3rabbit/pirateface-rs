//! qBittorrent: this account's seeding tracker on the Pirate Face torrents it already has.

use serde_json::json;

use super::qbittorrent::{Body, QBittorrent, valid_hash};
use super::{KEYED, TrackerTally, is_pirateface};
use crate::error::{Error, Result};
use crate::prompt::Ask;

impl QBittorrent {
    pub async fn add_tracker(&self, infohash: &str, url: &str, ask: &dyn Ask) -> Result<()> {
        let h = &valid_hash(infohash)?[..40];
        if self.trackers(h).await?.iter().any(|u| u == url) {
            return Ok(());
        }
        self.ensure_announce_all(ask).await?;
        self.call(
            "torrents/addTrackers",
            Body::Form(&[("hash", h), ("urls", url)]),
        )
        .await
        .map(|_| ())
    }

    /// qBittorrent stops at the first tracker that answers by default, so a keyed tracker added after
    /// the site's would never hear from it. Changing that applies to every torrent, so it asks first.
    pub async fn ensure_announce_all(&self, ask: &dyn Ask) -> Result<bool> {
        let prefs = self.json("app/preferences").await?;
        if prefs["announce_to_all_trackers"].as_bool() == Some(true)
            && prefs["announce_to_all_tiers"].as_bool() == Some(true)
        {
            return Ok(false);
        }
        eprintln!(
            "    qBittorrent announces to the first tracker that answers, so your seeding tracker would not\n    hear from it. pf can turn on Options > Advanced > Always announce to all trackers in a tier /\n    to all tiers. This applies to every torrent in qBittorrent."
        );
        if !ask.confirm("    Type yes to change it: ")? {
            return Err(Error::Refused("qBittorrent settings left unchanged".into()));
        }
        let v =
            json!({"announce_to_all_trackers": true, "announce_to_all_tiers": true}).to_string();
        self.call("app/setPreferences", Body::Form(&[("json", &v)]))
            .await?;
        Ok(true)
    }

    pub async fn update_trackers(&self, mine: &str, ask: &dyn Ask) -> Result<TrackerTally> {
        let mut tally = TrackerTally::default();
        if self.ensure_announce_all(ask).await? {
            tally.extra = " Turned on Options > Advanced > Always announce to all trackers in a tier / to all tiers.".into();
        }
        let mut changed = Vec::new();
        for t in self.torrents().await? {
            let urls = self.trackers(&t.hash).await?;
            if !is_pirateface(&urls) {
                tally.skipped += 1;
            } else if urls.iter().any(|u| u == mine) {
                tally.current += 1;
            } else {
                let old: Vec<&str> = urls
                    .iter()
                    .filter(|u| KEYED.is_match(u))
                    .map(String::as_str)
                    .collect();
                if !old.is_empty() {
                    self.call(
                        "torrents/removeTrackers",
                        Body::Form(&[("hash", &t.hash), ("urls", &old.join("|"))]),
                    )
                    .await?;
                }
                self.call(
                    "torrents/addTrackers",
                    Body::Form(&[("hash", &t.hash), ("urls", mine)]),
                )
                .await?;
                tally.added += 1;
                changed.push(t.hash);
            }
        }
        if !changed.is_empty() {
            self.call(
                "torrents/reannounce",
                Body::Form(&[("hashes", &changed.join("|"))]),
            )
            .await?;
        }
        Ok(tally)
    }
}
