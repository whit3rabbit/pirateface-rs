//! `pf seed`: share a model on Pirate Face. Listed already: seed it with the files you have. Not listed:
//! package, submit and seed it (submit.rs). Seeding itself is the user's torrent client's job; local
//! files are only read and linked, never changed.

pub mod checks;
pub mod from_cache;
pub mod hf_cache;
pub mod hub;
mod index_add;
mod links;
pub mod package;
pub mod per_file;
mod post;
pub mod proofs;
pub mod quant;
mod report;
pub mod submit;
mod upgrade;

use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(feature = "torrent")]
pub use index_add::add_index;
pub use index_add::add_newest;
pub use submit::{SubmitArgs, hashing_threads};

use crate::clients::{self, Client, Recheck};
use crate::download::{Downloader, Request};
use crate::error::{Error, Result};
use crate::hf::RepoCache;
use crate::prompt::Ask;
use crate::torrent::TorrentMeta;
use crate::torrent::magnet::Magnet;
use crate::util::atomic::write_bytes;
use crate::util::patterns::{COMMIT_ANY, is_repo};
use crate::work::{NoProgress, WorkProgress};

pub struct Seeder<'a> {
    pub dl: &'a Downloader,
    pub ask: &'a dyn Ask,
    /// Also seed each file another upload shares in its own swarm (needs a v2 client). On by default.
    pub per_file: bool,
    /// Bytes hashed while building a torrent (submit, upgrade). The CLI draws a bar; the default shows
    /// nothing.
    pub progress: Arc<dyn WorkProgress>,
}

impl<'a> Seeder<'a> {
    pub fn new(dl: &'a Downloader, ask: &'a dyn Ask) -> Self {
        Seeder {
            dl,
            ask,
            per_file: true,
            progress: Arc::new(NoProgress),
        }
    }

    /// The model's snapshot folder in the Hugging Face cache, downloading it first when `download`.
    async fn local_copy(
        &self,
        repo: &str,
        revision: Option<&str>,
        download: bool,
    ) -> Result<Option<(PathBuf, String)>> {
        let cache = RepoCache::new(&self.dl.config().hf_cache, repo);
        let commit = match revision {
            Some(r) if COMMIT_ANY.is_match(r) => Some(r.to_lowercase()),
            r => cache.read_ref(r.unwrap_or("main")),
        };
        if let Some(c) = commit.filter(|c| cache.snapshot_dir(c).is_dir()) {
            return Ok(Some((cache.snapshot_dir(&c), c)));
        }
        if !download {
            return Ok(None);
        }
        println!("==> Downloading {repo}");
        // We are about to submit it ourselves: asking the site to rescue it would race the submission.
        let mut config = self.dl.config().clone();
        config.no_rescue = true;
        let dl = Downloader::new(config)?.with_cancel(self.dl.cancel_token().clone());
        let req = Request {
            repo: repo.into(),
            revision: revision.map(str::to_owned),
            files: Vec::new(),
            local_dir: None,
            concurrency: 1,
        };
        let out = dl
            .download(&req)
            .await
            .map_err(|e| Error::Refused(format!("could not download {repo}: {e}")))?;
        Ok(Some((out.root, out.commit)))
    }

    /// Verify linked files before anything seeds: qBittorrent adds the torrent stopped and rechecks it.
    /// The links stay only at 100%, so a mismatched file is never rewritten through a link.
    async fn recheck_linked(&self, data: &[u8], save_dir: &Path, v1: &str) -> Result<()> {
        let qbt = clients::running()
            .await
            .into_iter()
            .find(|c| matches!(c, Client::QBittorrent(_)));
        let Some(qbt) = qbt else {
            return Err(Error::Refused(
                "qBittorrent is not reachable; pf cannot verify the linked files without it, so it will not seed them. Start qBittorrent (Web UI on) and rerun, or seed with an empty source.".into(),
            ));
        };
        let cancel = self.dl.cancel_token();
        match qbt.recheck_until(data, &save_dir.to_string_lossy(), v1, cancel).await {
            Ok(Recheck::Seeding) => Ok(()),
            Err(Error::Cancelled) => Err(Error::Cancelled),
            Ok(Recheck::Incomplete) => Err(Error::Refused("qBittorrent's recheck was below 100%; the torrent was removed and the links were cleared.".into())),
            Err(e) => Err(Error::Refused(format!("qBittorrent failed to verify the linked files ({e}); the links were cleared."))),
        }
    }

    /// Seed the torrent Pirate Face already lists, with whatever files `src` has.
    pub async fn seed_listed(&self, repo: &str, src: Option<&Path>, key: &str) -> Result<()> {
        if !is_repo(repo) {
            return Err(Error::Refused(
                "the repo must look like author/model".into(),
            ));
        }
        if let Some(why) = hub::gate_problem(self.dl.hf(), repo, None).await {
            return Err(Error::Refused(format!("{why}; refusing to seed it")));
        }
        let (site, api) = (self.dl.site(), &self.dl.config().api);
        let q = match src {
            Some(s) => quant::matching_quant(site, repo, s).await,
            None => None,
        };
        let data = quant::torrent_file(site, repo, q.as_deref())
            .await
            .map_err(|_| Error::Refused(format!("could not reach {api}")))?
            .ok_or_else(|| Error::Refused(format!("Pirate Face has no .torrent for {repo} you can use yet (license terms?). See {api}/{repo}")))?;
        let meta = TorrentMeta::parse(&data).map_err(|e| {
            Error::Refused(format!(
                "Pirate Face's .torrent for {repo} lists paths pf won't write: {e}"
            ))
        })?;
        let paths: Vec<String> = meta.files.iter().map(|f| f.path.clone()).collect();
        if let Some(s) = src {
            let mine = quant::weights(s, &quant::all_files(s));
            if !mine.is_empty() && quant::weights(s, &paths).is_empty() {
                // Another quant of this revision: seeding the listed torrent would download it instead.
                let some: Vec<&str> = mine.iter().take(3).map(String::as_str).collect();
                return Err(Error::Refused(format!(
                    "Pirate Face doesn't list your files for {repo} yet ({}). Submit them as their own torrent: pf submit --repo {repo} {}",
                    some.join(", "),
                    s.display()
                )));
            }
        }
        let trackers = site.trackers(Some(key)).await;
        let data = package::with_trackers(&data, &trackers)?;
        let (name, v1, v2, single) = (
            meta.name.clone(),
            meta.info_hash_v1.clone(),
            meta.info_hash_v2.clone(),
            meta.single,
        );
        let out = package::seeds_folder(&self.dl.config().seeds_dir, repo, &v1);
        let save_dir = out.join("files");
        let target = if single {
            save_dir.clone()
        } else {
            save_dir.join(&name)
        };
        // A client that already has it seeds from this folder: relinking or clearing the links now
        // would pull its files out from under it, so the links stay as they are.
        let already = src.is_some() && clients::any_has(&v1).await;
        let have = match src {
            Some(s) if !already => package::link_existing(s, &target, &paths)?,
            _ => 0,
        };
        if have > 0
            && let Err(e) = self.recheck_linked(&data, &save_dir, &v1).await
        {
            package::clear_links(&target);
            return Err(e);
        }
        std::fs::create_dir_all(&out).map_err(|e| Error::io(&out, e))?;
        let torrent_path = out.join(format!("{name}.torrent"));
        write_bytes(&torrent_path, &data, Some(0o600))?;
        let rest = if have == paths.len() {
            ""
        } else {
            "; the client downloads the rest"
        };
        if !already {
            println!(
                "==> {repo} is on Pirate Face. You have {have} of its {} files{rest}.",
                paths.len()
            );
        }
        if v2.is_none() && !single && have > 0 && have < paths.len() {
            println!(
                "    This listing is v1 only. Pieces that cross a file edge also hold the next file's bytes, so the client fetches those too and rewrites the edges of your files with the same bytes (your files stay intact). To seed only your files, rebuild it as a hybrid from a complete copy: pf seed --upgrade {repo}"
            );
        }
        self.nudge(Some(repo), Some(&name)).await;
        let share = submit::Share {
            repo,
            data: &data,
            save_dir: &save_dir,
            v1: &v1,
            v2: v2.as_deref(),
            name: &name,
            trackers: &trackers,
            torrent_path: &torrent_path,
        };
        self.start_seeding(&share, false).await?;
        if self.per_file {
            self.seed_model(&data, &save_dir, &v1, false, Some(repo), true)
                .await;
        }
        Ok(())
    }

    /// `pf seed REPO [FOLDER]`.
    pub async fn seed(
        &self,
        repo: &str,
        folder: Option<&Path>,
        revision: Option<&str>,
        threads: usize,
    ) -> Result<()> {
        if !is_repo(repo) {
            return Err(Error::Refused(
                "the repo must look like author/model".into(),
            ));
        }
        if revision.is_some_and(|r| !COMMIT_ANY.is_match(r)) {
            return Err(Error::Refused(
                "--revision must be a full 40-character commit ID".into(),
            ));
        }
        if folder.is_some_and(|f| !f.is_dir()) {
            return Err(Error::Refused(format!(
                "{} is not a folder",
                folder.unwrap_or(Path::new("")).display()
            )));
        }
        let key = crate::account::load_key(self.dl.config(), self.ask)?;
        let api = &self.dl.config().api;
        let answer = self
            .dl
            .site()
            .lookup(repo, None)
            .await
            .map_err(|_| Error::Refused(format!("could not reach {api}")))?;
        match answer {
            crate::api::SiteAnswer::Unusable => Err(Error::Refused(format!(
                "{api} gave an answer for {repo} that pf cannot read"
            ))),
            crate::api::SiteAnswer::LicenseRequired => Err(Error::Refused(format!(
                "accept the license terms at {api}/{repo}"
            ))),
            crate::api::SiteAnswer::NotListed => {
                let (src, rev) = match folder {
                    Some(f) => (f.to_path_buf(), revision.map(str::to_owned)),
                    None => {
                        // Refuse a gated or private repo before downloading a single byte of it.
                        if let Some(why) = hub::gate_problem(self.dl.hf(), repo, revision).await {
                            return Err(Error::Refused(format!("{why}; refusing to seed it")));
                        }
                        let (p, c) = self
                            .local_copy(repo, revision, true)
                            .await?
                            .ok_or_else(|| Error::Refused(format!("could not download {repo}")))?;
                        (p, Some(c))
                    }
                };
                let args = SubmitArgs {
                    repo: repo.into(),
                    src,
                    revision: rev,
                    key: Some(key),
                    name: None,
                    out: None,
                    direct: false,
                    license: None,
                    web_seed: None,
                    dry_run: false,
                    command: "pf seed",
                    threads,
                };
                self.submit_new(args).await
            }
            crate::api::SiteAnswer::Found(entry) => {
                let src = match folder {
                    Some(f) => Some(f.to_path_buf()),
                    None => self
                        .local_copy(repo, entry.revision.as_deref(), false)
                        .await?
                        .map(|(p, _)| p),
                };
                self.seed_listed(repo, src.as_deref(), &key).await
            }
        }
    }

    /// `pf seed MAGNET FOLDER`: a v2-capable client fetches the file list and seeds what FOLDER has.
    pub async fn seed_magnet(&self, magnet: &Magnet, folder: &Path) -> Result<()> {
        // A relative path would otherwise resolve under the client's own default save path.
        let folder = std::fs::canonicalize(folder).map_err(|e| Error::io(folder, e))?;
        let client = clients::v2_client_or_fail().await?;
        client
            .add_magnet(&magnet.to_uri(), &folder.to_string_lossy())
            .await
            .map_err(|e| match e {
                Error::Refused(m) if m.contains("409") => Error::Refused(format!(
                    "{} refused the magnet (it may already have this torrent)",
                    client.name()
                )),
                e => e,
            })?;
        let n = client.name();
        println!(
            "==> {} added to {n} with the files in {}. {n} fetches the file list over the DHT, checks the files, then seeds.",
            magnet.id(),
            folder.display()
        );
        println!(
            "    a bare infohash is seeded over the DHT only; a magnet also uses its own trackers and web seeds."
        );
        Ok(())
    }

    /// Put this account's seeding tracker on every Pirate Face torrent already in a client. Trackers sit
    /// outside the info dict, so nothing is downloaded again.
    pub async fn update_trackers(&self) -> Result<()> {
        let mine = crate::account::seeding_tracker_or_fail(self.dl.site()).await?;
        println!("==> Adding your seeding tracker to Pirate Face torrents");
        let running = clients::running().await;
        if running.is_empty() {
            return Err(Error::Refused(format!(
                "no torrent client answered. {}",
                clients::HELP
            )));
        }
        for c in &running {
            let t = c.update_trackers(&mine, self.ask).await?;
            println!(
                "    {}: added to {}, already had it {}, not Pirate Face {}.{}",
                c.name(),
                t.added,
                t.current,
                t.skipped,
                t.extra
            );
        }
        add_newest(self.dl, &mine).await?;
        println!(
            "    Done. Pirate Face counts your seeding from the next announce (within 10 minutes)."
        );
        self.nudge(None, None).await;
        Ok(())
    }
}
