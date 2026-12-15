//! The live engine's work: fetching one model's files, re-seeding held torrents, and the rates snapshot
//! the heartbeat reports.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use super::Msg;
use super::engine::{FetchError, Fetched, LiveEngine, tag};
use super::heartbeat::{Key, Listed, Live, Pending, split};
use super::plan::{Plan, PlanFile, PlanModel};
use super::store::HeldFile;
use super::wait;
use crate::download::{Event, Source};
use crate::torrent::TorrentFile;

impl LiveEngine {
    /// Download one model's selected files into the Smart Seeding directory; the session seeds them
    /// from there. A mid-download failure carries the files that did arrive.
    pub(super) async fn fetch_files(
        &self,
        model: &PlanModel,
        files: &[PlanFile],
        held: &[HeldFile],
    ) -> Result<Fetched, FetchError> {
        let repo = &model.repo_id;
        let meta = self
            .meta(repo, &model.infohash)
            .await
            .map_err(FetchError::new)?;
        let mut pairs: Vec<(PlanFile, TorrentFile)> = Vec::new();
        for file in files {
            match meta.file(&file.path) {
                Some(tf) => {
                    if i64::try_from(tf.size)
                        .ok()
                        .is_some_and(|s| s <= file.size_bytes)
                    {
                        let mut adjusted = file.clone();
                        adjusted.size_bytes = tf.size as i64;
                        pairs.push((adjusted, tf.clone()));
                    } else {
                        self.out(tag(format!(
                            "{repo}: {} is {} bytes in the torrent, over the plan's {} bytes; skipped",
                            crate::util::text::printable(&file.path),
                            tf.size,
                            file.size_bytes
                        )));
                    }
                }
                None => self.out(tag(format!(
                    "{repo} has no file {} in its torrent; skipped",
                    crate::util::text::printable(&file.path)
                ))),
            }
        }
        if pairs.is_empty() {
            return Err(FetchError::new(format!(
                "{repo}: none of the plan's files are in its torrent"
            )));
        }
        let keep = Self::held_indices(&meta, &model.infohash, held);
        let mut wanted = keep.clone();
        wanted.extend(pairs.iter().map(|(_, tf)| tf.index));
        let folder = Self::folder(&meta, &model.infohash, held);
        let (handle, folder) = self
            .open_with(&model.infohash, &meta, &folder, &wanted)
            .await
            .map_err(|e| FetchError::new(format!("{repo}: {e}")))?;
        let total: u64 = pairs.iter().map(|(_, tf)| tf.size).sum();
        if self.first_banner(repo) {
            (self.sink)(Msg::Event(Event::Plan {
                repo: repo.clone(),
                commit: meta.info_hash_v1.clone(),
                files: pairs.len(),
                bytes: total,
                from: "the Smart Seeding plan".into(),
            }));
        }
        let name = meta.name.clone();
        (self.sink)(Msg::Event(Event::FileStart {
            path: name.clone(),
            size: Some(total),
            source: Source::Swarm,
        }));
        let sink = self.sink.clone();
        let shown = name.clone();
        let progress = move |done: u64, _files_done: usize| {
            sink(Msg::Event(Event::Progress {
                path: shown.clone(),
                done,
                size: Some(total),
            }))
        };
        let tfs: Vec<&TorrentFile> = pairs.iter().map(|(_, tf)| tf).collect();
        let stall = self.config.stall_timeout.max(Duration::from_secs(1));
        match wait::files(&handle, &tfs, stall, &progress).await {
            Ok(()) => {
                (self.sink)(Msg::Event(Event::FileDone {
                    path: name.clone(),
                    source: Source::Swarm,
                    size: total,
                }));
                Ok(Fetched {
                    torrent_name: folder,
                    placed: pairs.into_iter().map(|(f, _)| f).collect(),
                })
            }
            Err(e) => {
                let stats = handle.stats();
                let have =
                    |tf: &TorrentFile| stats.file_progress.get(tf.index).copied().unwrap_or(0);
                let (placed, rest): (Vec<_>, Vec<_>) =
                    pairs.iter().partition(|(_, tf)| have(tf) >= tf.size);
                let mut partials = Vec::new();
                for (file, _) in &rest {
                    let mut on_disk = self.fleet_dir.clone();
                    on_disk.extend(folder.split('/').chain(file.path.split('/')));
                    let size = std::fs::metadata(&on_disk).map(|m| m.len()).unwrap_or(0);
                    if size > 0 {
                        partials.push((file.clone(), i64::try_from(size).unwrap_or(i64::MAX)));
                    }
                }
                // Unwant the rest: a stalled torrent left selected keeps requesting and buffering
                // pieces across plan rotations. Whole files stay selected, so they keep seeding.
                let mut still = keep;
                still.extend(placed.iter().map(|(_, tf)| tf.index));
                // Best effort: this cycle already failed, and seed() retries what is held.
                let unwanted = if still.is_empty() {
                    let _ = self.drop_torrent(&model.infohash).await;
                    Ok(())
                } else {
                    match self.swarm().await {
                        Ok(s) => s
                            .session()
                            .update_only_files(&handle, &still)
                            .await
                            .map_err(|e| e.to_string()),
                        Err(e) => Err(e.to_string()),
                    }
                };
                if unwanted.is_err() {
                    let _ = self.drop_torrent(&model.infohash).await;
                }
                Err(FetchError {
                    message: format!(
                        "{repo}: {e}; {} of {} files are on disk",
                        placed.len(),
                        pairs.len()
                    ),
                    torrent_name: Some(folder),
                    placed: placed.into_iter().map(|(f, _)| f.clone()).collect(),
                    partials,
                })
            }
        }
    }

    /// Start seeding every held torrent the session does not have yet.
    pub(super) async fn seed(&self, held: &[HeldFile]) -> Vec<String> {
        let mut groups: BTreeMap<&str, &str> = BTreeMap::new();
        for e in held.iter().filter(|e| !e.partial) {
            groups
                .entry(e.infohash.as_str())
                .or_insert(e.repo_id.as_str());
        }
        let mut failures = Vec::new();
        for (infohash, repo) in groups {
            if self
                .open
                .lock()
                .map(|o| o.contains_key(infohash))
                .unwrap_or(true)
            {
                continue;
            }
            let meta = match self.meta(repo, infohash).await {
                Ok(m) => m,
                Err(e) => {
                    failures.push(e);
                    continue;
                }
            };
            let wanted = Self::held_indices(&meta, infohash, held);
            if wanted.is_empty() {
                continue;
            }
            let folder = Self::folder(&meta, infohash, held);
            if let Err(e) = self.open_with(infohash, &meta, &folder, &wanted).await {
                failures.push(format!("{repo}: {e}"));
            }
        }
        failures
    }

    /// Live per-file rates and progress: each open torrent's rates split over its held files and the
    /// current plan's still-downloading files, held files winning the dedup.
    pub(super) fn snapshot(&self, entries: &[HeldFile], plan: Option<&Plan>) -> Live {
        let open = self.open.lock().map(|o| o.clone()).unwrap_or_default();
        let mut plan_files: HashMap<&str, Vec<&PlanFile>> = HashMap::new();
        for model in plan.map(|p| p.models.as_slice()).unwrap_or_default() {
            plan_files
                .entry(model.infohash.as_str())
                .or_default()
                .extend(model.files.iter());
        }
        let mut live = Live::default();
        for (infohash, o) in &open {
            let stats = o.handle.stats();
            let (up, down) = stats.live.as_ref().map_or((0, 0), |l| {
                (l.upload_speed.as_bytes(), l.download_speed.as_bytes())
            });
            let mut seen = HashSet::new();
            let held: Vec<(&HeldFile, &TorrentFile)> = entries
                .iter()
                .filter(|e| &e.infohash == infohash && seen.insert(e.path.as_str()))
                .filter_map(|e| o.meta.file(&e.path).map(|tf| (e, tf)))
                .collect();
            let held_paths: HashSet<&str> = held.iter().map(|(e, _)| e.path.as_str()).collect();
            let wanted = plan_files
                .get(infohash.as_str())
                .cloned()
                .unwrap_or_default();
            let plan_paths: HashSet<&str> = wanted.iter().map(|f| f.path.as_str()).collect();
            let pending: Vec<(&PlanFile, &TorrentFile)> = wanted
                .iter()
                .filter(|f| !held_paths.contains(f.path.as_str()))
                .filter_map(|f| o.meta.file(&f.path).map(|tf| (*f, tf)))
                .collect();
            if held.is_empty() && pending.is_empty() {
                continue;
            }
            live.download_bps += down;
            let listed: Vec<Listed> = held
                .iter()
                .map(|(e, tf)| (&e.path, *tf))
                .chain(pending.iter().map(|(f, tf)| (&f.path, *tf)))
                .map(|(path, tf)| Listed {
                    path: path.clone(),
                    size: tf.size,
                    done: stats.file_progress.get(tf.index).copied().unwrap_or(0),
                })
                .collect();
            let (rates, progress) = split(&listed, up, down);
            let key = |path: &str| -> Key { (infohash.clone(), path.to_owned()) };
            for (e, _) in &held {
                let r = rates.get(&e.path).copied().unwrap_or((0, 0));
                live.rates.insert(key(&e.path), r);
                // A held file the plan does not name is complete and still reports 1.0.
                let p = if plan_paths.contains(e.path.as_str()) {
                    progress.get(&e.path).copied().unwrap_or(1.0)
                } else {
                    1.0
                };
                live.progress.insert(key(&e.path), p);
            }
            for (f, _) in &pending {
                let r = rates.get(&f.path).copied().unwrap_or((0, 0));
                live.rates.insert(key(&f.path), r);
                live.progress
                    .insert(key(&f.path), progress.get(&f.path).copied().unwrap_or(0.0));
                live.pending.push(Pending {
                    path: f.path.clone(),
                    file_root: f.file_root.clone(),
                    infohash: infohash.clone(),
                });
            }
        }
        live
    }
}
