//! `pf submit` (package a folder and submit the listing) and `pf restore` (put .torrent metadata back).

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use pirateface::download::Downloader;
use pirateface::restore::{self, Outcome};
use pirateface::seed::{Seeder, SubmitArgs, checks, hashing_threads, package};
use pirateface::util::paths::packing_name;
use pirateface::util::patterns::{COMMIT_ANY, is_repo};
use pirateface::{Config, account};

use super::ask::{exit_for, for_flags};
use super::render::ByteBar;

#[derive(clap::Args)]
pub struct SubmitCli {
    /// The model's files.
    folder: Option<PathBuf>,
    /// Hugging Face id, author/model.
    #[arg(long)]
    repo: Option<String>,
    /// Commit the files came from (default: Hugging Face's, when the hashes match).
    #[arg(long)]
    revision: Option<String>,
    /// Hash up to N files at once (1 to 256; default 1 or PF_HASHING_THREADS).
    #[arg(long, value_name = "N")]
    hashing_threads: Option<usize>,
    /// Torrent name (default: the folder's name).
    #[arg(long)]
    name: Option<String>,
    /// Where the .torrent and file links go (default: ./pirateface-NAME).
    #[arg(long)]
    out: Option<PathBuf>,
    /// Your own model, not on Hugging Face: no Hugging Face check.
    #[arg(long)]
    direct: bool,
    /// License id from the site's /api/licenses (direct listings, or none on Hugging Face).
    #[arg(long)]
    license: Option<String>,
    /// Direct listings: https base URL serving BASE/NAME/PATH (BEP 19).
    #[arg(long)]
    web_seed: Option<String>,
    /// Build and print everything; adds nothing to a torrent client and submits nothing.
    #[arg(long)]
    dry_run: bool,
    /// Skip every prompt; only on the user's explicit OK.
    #[arg(short, long)]
    yes: bool,
}

pub async fn submit(a: SubmitCli) -> anyhow::Result<ExitCode> {
    let (Some(folder), Some(repo)) = (a.folder, a.repo) else {
        anyhow::bail!("usage: pf submit --repo author/model [options] ./model-folder");
    };
    if !is_repo(&repo) {
        anyhow::bail!("--repo must look like author/model");
    }
    if a.revision
        .as_deref()
        .is_some_and(|r| !COMMIT_ANY.is_match(r))
    {
        anyhow::bail!("--revision must be a full 40-character commit ID");
    }
    let name_ok = |n: &str| {
        !n.is_empty()
            && n.chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    };
    if a.name.as_deref().is_some_and(|n| !name_ok(n)) {
        anyhow::bail!("--name may only use letters, numbers, . _ -");
    }
    if let Some(w) = &a.web_seed {
        if !a.direct {
            anyhow::bail!("--web-seed is only for direct listings (--direct)");
        }
        checks::check_web_seed(w)?;
    }
    if !folder.is_dir() {
        anyhow::bail!("{} is not a folder", folder.display());
    }
    let src = std::fs::canonicalize(&folder)?;
    // A repo@revision pack is named <org>--<repo>@<commit_12> (Packing Standard v1.1, upstream #417);
    // a pack of a local folder with no commit keeps the folder's name. --revision is checked above.
    let name = a.name.unwrap_or_else(|| match &a.revision {
        Some(rev) => packing_name(&repo, rev),
        None => src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
    });
    if !package::unportable(std::slice::from_ref(&name)).is_empty() {
        anyhow::bail!("{name:?} can't be a folder name on Windows; pass --name");
    }
    let out = a
        .out
        .unwrap_or_else(|| PathBuf::from(format!("pirateface-{name}")));
    let threads = hashing_threads(a.hashing_threads)?;
    let ask = for_flags(a.yes);
    let config = Config::from_env()?;
    // A dry run needs no key: without one the torrent gets only the public trackers (same infohash).
    let key = if a.dry_run {
        account::read_key()
    } else {
        Some(account::load_key(&config, ask.as_ref())?)
    };
    let dl = Downloader::new(config)?;
    let args = SubmitArgs {
        repo,
        src,
        revision: a.revision,
        key,
        name: Some(name),
        out: Some(out),
        direct: a.direct,
        license: a.license,
        web_seed: a.web_seed,
        dry_run: a.dry_run,
        command: "pf submit",
        threads,
    };
    // As in the Python client, only `pf seed` adds per-file swarms; `pf submit` lists the model.
    let mut seeder = Seeder::new(&dl, ask.as_ref());
    seeder.per_file = false;
    seeder.progress = Arc::new(ByteBar::new(dl.config().quiet));
    match seeder.submit_new(args).await {
        Ok(()) => Ok(ExitCode::SUCCESS),
        Err(e) => exit_for(e.into()),
    }
}

#[derive(clap::Args)]
pub struct RestoreCli {
    /// .torrent file(s) or folder(s) (e.g. qBittorrent BT_backup or Transmission torrents/).
    #[arg(required = true)]
    paths: Vec<PathBuf>,
    /// Skip the confirmation prompt.
    #[arg(short, long)]
    yes: bool,
}

pub async fn restore(a: RestoreCli) -> anyhow::Result<ExitCode> {
    let (files, missing) = restore::collect(&a.paths);
    for m in &missing {
        eprintln!("not found: {}", m.display());
    }
    if files.is_empty() {
        anyhow::bail!("no .torrent files found");
    }
    let name = |p: &PathBuf| {
        p.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    println!(
        "==> pf restore: {} .torrent file(s) will be uploaded to Pirate Face:",
        files.len()
    );
    files.iter().for_each(|p| println!("    {}", name(p)));
    let ask = for_flags(a.yes);
    if !ask.yes() {
        let answer = ask.line("    Type yes to upload: ", false)?.to_lowercase();
        if answer != "yes" && answer != "y" {
            anyhow::bail!("aborted: nothing was uploaded");
        }
    }
    let config = Config::from_env()?;
    let key = account::load_key(&config, ask.as_ref())?;
    let dl = Downloader::new(config)?;
    let mut failures = 0;
    for path in &files {
        let data = match restore::read(path) {
            Ok(d) => d,
            Err(why) => {
                println!("{why}");
                failures += 1;
                continue;
            }
        };
        let n = name(path);
        let outcome = restore::send(dl.site(), &key, data).await.map_err(|e| {
            anyhow::anyhow!(
                "could not reach {} ({e}); nothing more was sent",
                dl.config().api
            )
        })?;
        match outcome {
            Outcome::Restored { repo, infohash } => {
                println!(
                    "restored: {n} -> {} ({})",
                    pirateface::util::text::printable(&repo),
                    pirateface::util::text::printable(&infohash)
                )
            }
            Outcome::NotListed => println!("not listed: {n}"),
            Outcome::AlreadyHasMetadata => println!("already has metadata: {n}"),
            Outcome::AuthFailed(m) => anyhow::bail!("{m}"),
            Outcome::Failed(code, m) => {
                println!(
                    "error ({code}): {n} - {}",
                    pirateface::util::text::printable(&m)
                );
                failures += 1;
            }
            Outcome::Unreadable(why) => {
                println!(
                    "error (response unreadable): {n} - {}",
                    pirateface::util::text::printable(&why)
                );
                failures += 1;
            }
            Outcome::Unexpected => {
                println!("error (unexpected response): {n} - try again later");
                failures += 1;
            }
        }
    }
    if failures > 0 {
        anyhow::bail!(
            "{failures} of {} .torrent file(s) could not be restored",
            files.len()
        );
    }
    Ok(ExitCode::SUCCESS)
}
