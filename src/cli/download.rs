//! `pf download`.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::bail;

use pirateface::Config;
use pirateface::download::{Downloader, Request};
use pirateface::torrent::Target;
use pirateface::util::paths::unsafe_here;
use pirateface::util::size::parse_rate_mbps;

use super::render::Renderer;

#[derive(clap::Args)]
pub struct Args {
    /// A repo id (author/model), or a magnet:? URI or bare infohash (40-hex v1, 64-hex v2).
    repo_id: String,
    /// Branch, tag or commit (repo ids only).
    #[arg(long)]
    revision: Option<String>,
    /// Put the files in this folder instead of the Hugging Face cache.
    #[arg(long)]
    local_dir: Option<PathBuf>,
    /// Hugging Face first, the swarm only when it fails.
    #[arg(long)]
    hf_first: bool,
    /// Download only this file, repeatable (repo ids only: a magnet carries every file).
    #[arg(long = "file", value_name = "PATH", value_parser = file_path)]
    files: Vec<String>,
    /// Cap the swarm's upload at this many decimal MB/s.
    #[arg(long = "max-upload-rate", value_name = "MB/s", value_parser = parse_rate_mbps)]
    upload_rate: Option<u32>,
    /// Cap the swarm's download at this many decimal MB/s.
    #[arg(long = "max-download-rate", value_name = "MB/s", value_parser = parse_rate_mbps)]
    download_rate: Option<u32>,
    /// Share (almost) nothing while downloading.
    #[arg(long)]
    no_upload: bool,
    /// No DHT: peers come from the torrent's trackers and web seeds only.
    #[arg(long)]
    no_dht: bool,
    /// Also write the torrent's .torrent here (metainfo only, no trackers).
    #[arg(long, value_name = "PATH")]
    save_torrent: Option<PathBuf>,
    /// Files downloaded at once (default: PF_MAX_WORKERS, else 8).
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..=32))]
    max_workers: Option<u16>,
    /// Use individual progress bars instead of the default terminal dashboard.
    #[arg(long)]
    no_tui: bool,
    // Keep the original opt-in spelling valid for scripts.
    #[arg(long, hide = true, conflicts_with = "no_tui")]
    tui: bool,
    /// No progress output.
    #[arg(long, short)]
    quiet: bool,
}

fn file_path(value: &str) -> Result<String, String> {
    match unsafe_here(value) {
        Some(why) => Err(why),
        None => Ok(value.to_owned()),
    }
}

pub fn apply_swarm_flags(
    config: &mut Config,
    upload: Option<u32>,
    download: Option<u32>,
    no_upload: bool,
    no_dht: bool,
) -> anyhow::Result<()> {
    config.no_upload |= no_upload;
    config.no_dht |= no_dht;
    if let Some(r) = upload {
        config.upload_rate = r;
    }
    if let Some(r) = download {
        config.download_rate = r;
    }
    if config.no_upload && config.upload_rate > 0 {
        bail!(
            "no-upload can't be combined with a max upload rate (drop --no-upload/PF_NO_UPLOAD or --max-upload-rate/PF_MAX_UPLOAD_RATE)"
        );
    }
    Ok(())
}

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let mut config = Config::from_env()?;
    apply_swarm_flags(
        &mut config,
        args.upload_rate,
        args.download_rate,
        args.no_upload,
        args.no_dht,
    )?;
    config.hf_first |= args.hf_first;
    let quiet = args.quiet || config.quiet;
    let target = Target::parse(&args.repo_id)?;
    let renderer = Renderer::download(quiet, !args.no_tui, matches!(target, Target::Magnet(_)));
    let dl = Downloader::new(config)?.with_events(renderer.sink());
    match target {
        Target::Magnet(magnet) => {
            if args.revision.is_some() {
                bail!("--revision can't be used with a magnet or infohash");
            }
            if args.hf_first {
                bail!("--hf-first can't be used with a magnet or infohash");
            }
            if !args.files.is_empty() {
                bail!("--file can't be used with a magnet or infohash: they carry every file");
            }
            super::magnet_download(&dl, magnet, args.local_dir, args.save_torrent).await
        }
        Target::Repo(repo) => {
            let req = Request {
                repo,
                revision: args.revision,
                files: args.files,
                local_dir: args.local_dir,
                concurrency: args.max_workers.map_or(0, usize::from),
            };
            let out = dl.download(&req).await?;
            if let Some(path) = &args.save_torrent {
                save_torrent(&dl, &req.repo, path).await;
            }
            renderer.finish();
            if req.files.is_empty() {
                println!("{}", out.root.display());
            } else {
                out.files
                    .iter()
                    .for_each(|f| println!("{}", f.local.display()));
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// Write the repo's .torrent (info dict only) when the caller asked; a failure never undoes the download.
async fn save_torrent(dl: &Downloader, repo: &str, path: &std::path::Path) {
    let meta = async {
        let entry = dl.site().lookup(repo, None).await.ok()?.entry()?.clone();
        let data = dl
            .site()
            .torrent_bytes(entry.torrent.as_deref()?)
            .await
            .ok()??;
        pirateface::torrent::TorrentMeta::parse(&data).ok()
    };
    match meta.await {
        Some(m) => {
            if let Err(e) =
                pirateface::util::atomic::write_bytes(path, &m.info_only_torrent(), None)
            {
                eprintln!("[pirateface] no .torrent saved: {e}");
            }
        }
        None => eprintln!("[pirateface] no .torrent saved: this repo has no swarm"),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Cli, Command};
    use clap::Parser;

    #[test]
    fn dashboard_is_default_and_can_be_disabled() {
        for (flags, disabled) in [
            (vec![], false),
            (vec!["--tui"], false),
            (vec!["--no-tui"], true),
        ] {
            let cli = Cli::try_parse_from(["pf", "download", "org/model"].into_iter().chain(flags))
                .unwrap();
            let Command::Download(args) = cli.command else {
                panic!("expected download")
            };
            assert_eq!(args.no_tui, disabled);
        }
    }
}
