//! `pf seed`: seed a listed model, or package, submit and seed one that is not listed; plus the
//! per-file, upgrade, tracker and cache modes.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use pirateface::Config;
use pirateface::download::Downloader;
use pirateface::seed::{Seeder, hashing_threads};
use pirateface::torrent::Target;

use super::ask::{exit_for, for_flags};
use super::render::ByteBar;

#[derive(clap::Args)]
pub struct Args {
    /// Hugging Face id (author/model), or a magnet:? URI or infohash.
    repo_id: Option<String>,
    /// The model's files (default: the Hugging Face cache, downloading if needed). For a magnet or
    /// infohash: the folder that holds the torrent's top folder.
    folder: Option<PathBuf>,
    /// Commit the files came from (default: Hugging Face's, when the hashes match).
    #[arg(long)]
    revision: Option<String>,
    /// Hash up to N files at once while building the torrent (1 to 256; default 1 or PF_HASHING_THREADS).
    #[arg(long, value_name = "N")]
    hashing_threads: Option<usize>,
    /// Every complete model in the Hugging Face cache, asking per model.
    #[arg(long)]
    hf_cache: bool,
    /// Seed already-listed torrents from Hugging Face/Ollama cache files (qBittorrent or spill).
    #[arg(long)]
    from_cache: bool,
    /// Also hash weight files under a ComfyUI models folder and match them (implies --from-cache).
    #[arg(long, value_name = "DIR")]
    comfyui: Option<PathBuf>,
    /// Add per-file swarms for the models you already seed (no download, no submit).
    #[arg(long)]
    update_per_file: bool,
    /// Also seed each file another upload shares (1 MiB or more) in its own swarm (qBittorrent or
    /// spill; default on).
    #[arg(long, overrides_with = "no_per_file")]
    per_file: bool,
    /// Do not seed shared files in their own swarms.
    #[arg(long, overrides_with = "per_file")]
    no_per_file: bool,
    /// With a repo: relist your v1 torrent of it as hybrid. Without: switch replaced torrents.
    #[arg(long)]
    upgrade: bool,
    /// With --upgrade: every v1 torrent you submitted that your client holds complete.
    #[arg(long, requires = "upgrade")]
    mine: bool,
    /// Add your seeding tracker to torrents already seeding.
    #[arg(long)]
    update_trackers: bool,
    /// Disk space to pledge: a size like 200G or 1.5T (binary units), or a whole number of bytes
    /// (activates Smart Seeding, the same as `pf smart-seed --budget SIZE`).
    #[arg(long, value_name = "SIZE", value_parser = pirateface::util::size::parse_budget)]
    budget: Option<u64>,
    #[command(flatten)]
    smart: super::fleet::Opts,
    /// Skip every prompt; only on the user's explicit OK.
    #[arg(short, long)]
    yes: bool,
}

impl Args {
    fn other_modes(&self) -> bool {
        self.update_trackers
            || self.update_per_file
            || self.upgrade
            || self.mine
            || self.hf_cache
            || self.from_cache
    }
}

async fn dispatch(args: Args, seeder: &Seeder<'_>) -> anyhow::Result<()> {
    if args.comfyui.is_some()
        && (args.repo_id.is_some()
            || args.update_trackers
            || args.update_per_file
            || args.upgrade
            || args.hf_cache)
    {
        anyhow::bail!("--comfyui can't be combined with other seed modes");
    }
    let target = match args.repo_id.as_deref() {
        Some(t) => Some(Target::parse(t)?),
        None => None,
    };
    if let Some(Target::Magnet(m)) = target {
        if args.revision.is_some() {
            anyhow::bail!("--revision can't be used with a magnet or infohash");
        }
        if args.other_modes() {
            anyhow::bail!("a magnet or infohash can't be combined with other seed modes");
        }
        let folder = args.folder.as_deref().ok_or_else(|| {
            anyhow::anyhow!("a magnet or infohash needs a folder: pf seed <magnet> FOLDER")
        })?;
        if !folder.is_dir() {
            anyhow::bail!("{} is not a folder", folder.display());
        }
        return Ok(seeder.seed_magnet(&m, folder).await?);
    }
    let repo = match target {
        Some(Target::Repo(r)) => Some(r),
        _ => None,
    };
    if args.update_trackers {
        seeder.update_trackers().await?;
    } else if args.update_per_file {
        seeder.update_per_file().await?;
    } else if args.from_cache || args.comfyui.is_some() {
        seeder.seed_from_cache(args.comfyui).await?;
    } else if args.upgrade {
        match (repo, args.mine) {
            (Some(r), _) => seeder.rebuild(&r).await?,
            (None, true) => seeder.upgrade_mine().await?,
            (None, false) => seeder.switch_all().await?,
        }
    } else if args.hf_cache {
        seeder
            .seed_cache(hashing_threads(args.hashing_threads)?)
            .await?;
    } else if let Some(r) = repo {
        let threads = hashing_threads(args.hashing_threads)?;
        seeder
            .seed(
                &r,
                args.folder.as_deref(),
                args.revision.as_deref(),
                threads,
            )
            .await?;
    } else {
        anyhow::bail!(
            "give a repo (author/model), --hf-cache, --from-cache, --update-trackers, --update-per-file or --upgrade"
        );
    }
    Ok(())
}

pub async fn run(mut args: Args) -> anyhow::Result<ExitCode> {
    // Same routing as the Python client: --budget turns `pf seed` into `pf smart-seed`.
    if let Some(budget) = args.budget {
        if args.repo_id.is_some() || args.folder.is_some() {
            anyhow::bail!("--budget activates Smart Seeding; do not pass a model repo or folder");
        }
        let opts = std::mem::take(&mut args.smart);
        return super::fleet::run(super::fleet::Args { budget, opts }).await;
    }
    if args.smart.any() {
        anyhow::bail!(
            "--dir, --max-down and --max-up require --budget: pf seed --budget SIZE activates Smart Seeding"
        );
    }
    let ask = for_flags(args.yes);
    let dl = Downloader::new(Config::from_env()?)?.with_cancel(super::CANCEL.clone());
    let mut seeder = Seeder::new(&dl, ask.as_ref());
    seeder.per_file = !args.no_per_file;
    seeder.progress = Arc::new(ByteBar::new(dl.config().quiet));
    match dispatch(args, &seeder).await {
        Ok(()) => Ok(ExitCode::SUCCESS),
        Err(e) => exit_for(e),
    }
}
