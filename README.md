# pirateface-rs

A Rust library and CLI (`pf`) for downloading open-source models from [Pirate Face](https://pirateface.co)
seeders over BitTorrent. Every file is checked against Hugging Face's fingerprint, and Hugging Face is
the fallback. Files land in the standard Hugging Face cache, so any tool that reads `HF_HUB_CACHE` will
find them.

This is an unofficial Rust port of the Python [`pirateface_cli`](https://github.com/pirateface/pirateface_cli).
`pf download` behaves like `hf download`.

> Status: 0.2, in progress. Done: `download` (repo, files, revision, local dir, magnet/infohash),
> `index [--sync|--add]`, `find-model`, `submit`, `restore`, and `seed` with per-file swarms,
> `--upgrade`, `--hf-cache` and `--from-cache`. Still to port: `work`, smart-seed, `keep`, `dedupe` and
> `origin`.

## Install

```bash
cargo install pirateface-rs
```

This installs two names for the same binary, `pf` and `pirateface`.

## CLI

```bash
pf download Qwen/Qwen3-0.6B                          # whole repo into the HF cache
pf download Qwen/Qwen3-0.6B --file config.json       # one file (repeatable)
pf download Qwen/Qwen3-0.6B --local-dir ./qwen       # a plain folder instead of the cache
pf download 'magnet:?xt=urn:btih:...' --local-dir .  # any magnet, from the DHT
pf index --sync                                      # mirror the magnet index for outages
pf find-model ./model.safetensors                    # which listed models hold this file
pf seed Qwen/Qwen3-0.6B                              # seed it, or package, submit and seed it
pf seed --hf-cache                                   # every complete model in the Hugging Face cache
pf seed --from-cache [--comfyui DIR]                 # listed torrents from HF/Ollama/ComfyUI files
pf seed --update-per-file                            # per-file swarms for models you already seed
pf seed --upgrade [org/model | --mine]               # move v1 torrents to hybrid ones
pf submit --repo org/model ./model --dry-run         # build and show a submission, send nothing
pf restore ~/qBittorrent/BT_backup                   # put missing .torrent metadata back
```

Seeding is done by your own torrent client: Transmission (RPC on), qBittorrent (Web UI on) or spill.
Per-file swarms, `--from-cache` and `--upgrade` need BitTorrent v2, so qBittorrent or spill.
Local files are only read and linked into the seed folder, never changed.

`pf download` prints only result paths on stdout. Progress and notes go to stderr.

### How a file is fetched

1. Swarm: the torrent the site lists, joined by its v1 infohash (librqbit).
2. Pirate Face web seed (BEP 19 over HTTP).
3. Hugging Face.

`--hf-first` (or `PF_HF_FIRST=1`) puts Hugging Face first. Bytes from any source are hashed and must
match Hugging Face's etag: sha256 for LFS files, git blob sha1 otherwise. A mismatch is discarded and
the next source is tried.

Fallbacks:

- Hugging Face down: the site's listing stands in.
- Both down: the cached magnet index (`pf index --sync`) stands in. The torrent's piece hashes are then
  the only check, and the CLI says so.
- Repos that only Pirate Face has (`hf: false`) are planned from the listing.
- Gated repos still need accepted terms on Hugging Face. The swarm is never a way around a licence.

### Environment

| Variable | Meaning |
| --- | --- |
| `PF_API` | Site base URL (default `https://pirateface.co`) |
| `PF_CACHE` | pf's own cache: swarm data, .torrent files, index |
| `HF_HUB_CACHE`, `HF_HOME` | Hugging Face cache location |
| `HF_ENDPOINT`, `HF_TOKEN` | Hugging Face endpoint and token (sent only to that host) |
| `PF_HF_FIRST` | Hugging Face before the swarm |
| `PF_DISABLE` | Skip Pirate Face entirely |
| `PF_NO_SWARM` | No in-process BitTorrent; web seed and Hugging Face only |
| `PF_NO_UPLOAD`, `PF_MAX_UPLOAD_RATE`, `PF_MAX_DOWNLOAD_RATE` | Swarm sharing and rate caps (MB/s) |
| `PF_NO_DHT`, `PF_LISTEN` | DHT off; listen address (`0.0.0.0:0,[::]:0` form) |
| `PF_METADATA_TIMEOUT`, `PF_STALL_TIMEOUT`, `PF_ONLY_STALL_TIMEOUT` | Seconds |
| `PF_NO_RESCUE` | Do not ask the site to add an unlisted repo |
| `PIRATEFACE_KEY` | Account key (`pfct_...`); else the saved key file, else a hidden prompt |
| `PIRATEFACE_SEEDS` | Seed folder for `pf seed` |
| `QBT_URL`, `QBT_USER`, `QBT_PASS` | qBittorrent Web UI |
| `TR_HOST`, `TR_AUTH` | Transmission RPC (`user:pass`) |
| `SPILL_SOCKET` | spill daemon socket |
| `OLLAMA_MODELS` | Ollama model store for `pf seed --from-cache` (default `~/.ollama/models`; on Linux the system store is tried first) |
| `PF_HASHING_THREADS` | Files hashed at once while building a torrent (1 to 256) |
| `PF_NO_BLOCK_PROOFS` | Submit without block proofs |
| `PF_DEBUG`, `PF_LOG` | Logging (`PF_LOG` takes a tracing filter) |

## Library

```toml
[dependencies]
pirateface-rs = { version = "0.2", default-features = false, features = ["torrent"] }
```

The package is `pirateface-rs`; in code the library is `pirateface`.

```rust,no_run
use pirateface::download::{Downloader, Request};

# async fn run() -> pirateface::Result<()> {
let dl = Downloader::new(pirateface::Config::from_env()?)?;
let path = dl.get("Qwen/Qwen3-0.6B", None, "config.json").await?;
let out = dl
    .download(&Request {
        repo: "Qwen/Qwen3-0.6B".into(),
        files: vec!["model.safetensors".into()],
        ..Request::default()
    })
    .await?;
# Ok(()) }
```

`Downloader::with_events` reports plan, per-file progress, fallbacks and notes.
`Downloader::with_cancel` takes a `CancellationToken`.

### Features

| Feature | Default | What it adds |
| --- | --- | --- |
| `torrent` | yes | In-process BitTorrent (librqbit). Without it: site lookups, web seed, Hugging Face, verification |
| `cli` | yes | The `pf` / `pirateface` binaries |
| `blocking` | no | `pirateface::blocking::Client`, a sync facade over a private tokio runtime |

## Using it from turbospark

turbospark uses synchronous `reqwest::blocking`, so the `blocking` facade is the natural fit:

```toml
pirateface-rs = { version = "0.2", default-features = false, features = ["blocking", "torrent"] }
```

```rust,ignore
let pf = pirateface::blocking::Client::from_env()?;
let out = pf.download(&pirateface::download::Request {
    repo: "Qwen/Qwen3-0.6B".into(),
    ..Default::default()
})?;
// out.root is the snapshot folder in the HF cache: hand it to `pull-local`, or open the files
// as a local range source instead of HTTP.
```

MSRV: with `torrent` enabled, this crate needs Rust 1.85 (librqbit is edition 2024). turbospark's MSRV
is 1.82, so there are three options:

- Depend on `pirateface` without `torrent`. You still get web seed plus Hugging Face, with the same
  verification and cache layout.
- Enable `torrent` only in turbospark's CLI crate.
- Raise turbospark's MSRV to 1.85.

Do not call the blocking client from inside an async runtime. Use `Downloader` there.

## Security

- `#![forbid(unsafe_code)]`. No shelling out.
- Site requests never follow redirects. A non-https `PF_API` gets a warning. The HF token goes only to
  the configured HF host and is dropped on cross-host redirects.
- Torrent paths are refused before any piece is requested: `..`, absolute paths, backslashes, Windows
  reserved names, case collisions, symlinks.
- Inputs are bounded: .torrent files up to 4 MB, bencode depth and size limits, capped JSON bodies.
  Web seeds are limited to pirateface.co or the `PF_API` host.
- Magnet-index shards are untrusted. Each magnet is rebuilt from its validated parts, and a shard's
  own trackers are never used. An unreadable removals list makes the index answer nothing.
- Writes go to a temp file in the destination folder, then fsync and rename.

## Development

```bash
cargo fmt --all --check && cargo clippy --all-targets --all-features && cargo test --all-features
cargo check --no-default-features && cargo check --no-default-features --features blocking
scripts/check-lines.sh && cargo deny check
```

No source file may reach 400 lines (CI enforces this). Tests run offline against fixtures and local mock
servers. [AGENTS.md](AGENTS.md) has the layout, the rules for changes and the security invariants; it is
written for coding agents and works as a contributor guide too.

### Releasing

Pushing a tag `vX.Y.Z` that equals the version in `Cargo.toml` runs `.github/workflows/release.yml`: the
same checks as CI, then `cargo publish`. It needs a crates.io API token stored as the
`CARGO_REGISTRY_TOKEN` secret of the `crates-io` environment (or as a repository secret).

```bash
git tag v0.2.0 && git push origin v0.2.0
```

## Changelog and security

[CHANGELOG.md](CHANGELOG.md) lists what each version changed. To report a vulnerability, see
[SECURITY.md](SECURITY.md).

## License

MIT, as upstream.
