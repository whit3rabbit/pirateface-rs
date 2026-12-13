//! `pf seed`: seed a listed model, or package, submit and seed one that is not listed.

use std::path::PathBuf;
use std::process::ExitCode;

use pirateface::Config;
use pirateface::download::Downloader;
use pirateface::seed::{Seeder, hashing_threads};
use pirateface::torrent::Target;

use super::ask::{exit_for, for_flags};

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
    /// Add your seeding tracker to torrents already seeding.
    #[arg(long)]
    update_trackers: bool,
    /// Skip every prompt; only on the user's explicit OK.
    #[arg(short, long)]
    yes: bool,
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let ask = for_flags(args.yes);
    let dl = Downloader::new(Config::from_env()?)?;
    let seeder = Seeder::new(&dl, ask.as_ref());
    let done = async {
        let target = args.repo_id.as_deref().map(Target::parse).transpose()?;
        match target {
            Some(Target::Magnet(m)) => {
                if args.revision.is_some() {
                    anyhow::bail!("--revision can't be used with a magnet or infohash");
                }
                if args.update_trackers {
                    anyhow::bail!("a magnet or infohash can't be combined with other seed modes");
                }
                let folder = args.folder.as_deref().ok_or_else(|| {
                    anyhow::anyhow!("a magnet or infohash needs a folder: pf seed <magnet> FOLDER")
                })?;
                if !folder.is_dir() {
                    anyhow::bail!("{} is not a folder", folder.display());
                }
                seeder.seed_magnet(&m, folder).await?;
            }
            _ if args.update_trackers => seeder.update_trackers().await?,
            Some(Target::Repo(repo)) => {
                let threads = hashing_threads(args.hashing_threads)?;
                let folder = args.folder.as_deref();
                seeder
                    .seed(&repo, folder, args.revision.as_deref(), threads)
                    .await?;
            }
            None => anyhow::bail!(
                "give a repo (author/model), a magnet or infohash, or --update-trackers"
            ),
        }
        Ok(ExitCode::SUCCESS)
    };
    done.await.or_else(exit_for)
}
