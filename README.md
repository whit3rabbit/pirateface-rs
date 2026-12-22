<h1 align="center">pirateface-rs</h1>

<p align="center">
  <a href="https://github.com/whit3rabbit/pirateface-rs/actions/workflows/ci.yml"><img src="https://github.com/whit3rabbit/pirateface-rs/actions/workflows/ci.yml/badge.svg" alt="CI status"></a>
  <a href="https://crates.io/crates/pirateface-rs"><img src="https://img.shields.io/crates/v/pirateface-rs?color=ff9f0a" alt="Version on crates.io"></a>
  <a href="https://docs.rs/pirateface-rs"><img src="https://img.shields.io/docsrs/pirateface-rs?label=docs.rs" alt="API documentation"></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/rust-1.100%2B-ffd31e" alt="Rust 1.100 or newer"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-4c9e82" alt="MIT license"></a>
</p>

<p align="center">
  <img src="assets/preview.png" width="820" alt="pf preview showing the unofficial Pirate Face logo beside a simulated Qwen3-8B download at 64% over BitTorrent">
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#common-tasks">Common tasks</a> ·
  <a href="#more-commands">More commands</a> ·
  <a href="#library">Library</a> ·
  <a href="#other-languages">Other languages</a><br>
  <a href="#security">Security</a> ·
  <a href="#development">Development</a> ·
  <a href="#license">License</a> ·
  <a href="#differences-from-the-python-client">Differences from the Python client</a>
</p>

> **Unofficial.** This is a community Rust port of the Python
> [`pirateface_cli`](https://github.com/pirateface/pirateface_cli). It is not made, endorsed or supported
> by the Pirate Face project. Report problems with this port here, not upstream.

A Rust library and CLI (`pf`) for downloading open-source models from [Pirate Face](https://pirateface.co)
seeders over BitTorrent. Every file is checked against Hugging Face's fingerprint, and Hugging Face is
the fallback. Files land in the standard Hugging Face cache, so any tool that reads `HF_HUB_CACHE` will
find them.

The CLI follows the Python client's commands, flags, messages and exit codes (`pf download` behaves
like `hf download`). Known differences are listed under [Differences from the Python client](#differences-from-the-python-client).

## Install

```bash
# macOS or Linux: prebuilt binary into ~/.local/bin, no sudo
curl -fsSL https://raw.githubusercontent.com/whit3rabbit/pirateface-rs/master/install.sh | sh

# Homebrew (macOS, Linux)
brew install whit3rabbit/tap/pirateface

# From source, any platform (Rust 1.100 or newer)
cargo install pirateface-rs
```

Windows (PowerShell, adds itself to your `PATH`):

```powershell
irm https://raw.githubusercontent.com/whit3rabbit/pirateface-rs/master/install.ps1 | iex
```

Debian or Ubuntu: get `pirateface_<version>_amd64.deb` (or `_arm64.deb`) from the
[latest release](https://github.com/whit3rabbit/pirateface-rs/releases/latest), then run
`sudo apt install ./pirateface_*.deb`.

Every method installs the same program under two names, `pf` and `pirateface`. The install scripts
check the download against the release's `SHA256SUMS` and install nothing on a mismatch.

<details>
<summary>Script options, platforms and provenance</summary>

`PF_INSTALL_VERSION=X.Y.Z` picks a release other than the latest; `PF_INSTALL_DIR` picks the folder.
Release binaries are built for macOS (Apple silicon, Intel), Linux (x86_64, arm64; static, any
distribution) and Windows (x64), and each release carries build provenance
(`gh attestation verify <file> -R whit3rabbit/pirateface-rs`).

</details>

## Quick start

```bash
pf download Qwen/Qwen3-0.6B   # into the Hugging Face cache; prints the folder
pf seed Qwen/Qwen3-0.6B       # share it back through Transmission, qBittorrent or spill
```

Any Hugging Face repo id works. Browse [pirateface.co](https://pirateface.co) for models the swarm
already carries. Anything else comes straight from Hugging Face, and pf asks the site to list it.

## Common tasks

### Download a model

```bash
# One quantization from a GGUF repo, into a plain folder. Prints the file's path.
pf download unsloth/Qwen3-0.6B-GGUF --file Qwen3-0.6B-Q4_K_M.gguf --local-dir ./models

# A few files only (--file is repeatable)
pf download Qwen/Qwen3-0.6B --file config.json --file tokenizer.json

# On a metered or shared link: cap the download, share nothing back, skip the DHT
pf download Qwen/Qwen3-0.6B --max-download-rate 20 --no-upload --no-dht

# A magnet someone shared: no site lookup. Lands in ./models/<torrent name>
pf download 'magnet:?xt=urn:btih:<infohash>&dn=...' --local-dir ./models
```

Only result paths go to stdout, so scripts can capture them:

```bash
MODEL=$(pf download -q unsloth/Qwen3-0.6B-GGUF --file Qwen3-0.6B-Q4_K_M.gguf)
llama-cli -m "$MODEL" -p "Hello"
```

Gated repos (Llama, Gemma and others) need accepted terms on Hugging Face and a token: `HF_TOKEN`,
`HUGGING_FACE_HUB_TOKEN` or the file `hf auth login` writes. The swarm is never a way around a licence.

### Use the files from other tools

transformers, diffusers, vLLM and the `hf` CLI read the same cache, so they skip the download:

```bash
pf download Qwen/Qwen3-0.6B
HF_HUB_OFFLINE=1 vllm serve Qwen/Qwen3-0.6B
```

Set `HF_HUB_CACHE` for both tools to use a cache somewhere else. Unlike the Python client, pf does not
hook into `huggingface_hub`, so `hf download` and `from_pretrained` won't use the swarm on their own.

### Seed what you have

You need Transmission (RPC on), qBittorrent (Web UI on) or [spill](https://spill.rs) running. pf only
reads your files and links them into `~/pirateface-seeds`. Submitting an unlisted model needs a Pirate
Face account key (`PIRATEFACE_KEY`, or pf asks once and saves it). Why seeding goes through your
client, and what each client supports: [docs/SEEDING.md](docs/SEEDING.md).

```bash
# A model kept in its own folder
pf seed Qwen/Qwen3-0.6B ~/models/Qwen3-0.6B

# Every complete model in your Hugging Face cache, asking per model
pf seed --hf-cache

# Listed models your Hugging Face cache, Ollama store or ComfyUI folder already holds (qBittorrent or spill)
pf seed --from-cache --comfyui ~/ComfyUI/models

# Pledge disk and let pf fetch and seed what the network needs most. Runs until Ctrl-C.
pf seed --budget 200G --max-up 10

# A client on another machine
QBT_URL=http://nas.local:8080 pf seed --hf-cache
```

No spare disk? `pf work --once` builds a torrent for a model someone requested, streamed from Hugging
Face through memory, and submits it under your key.

### Sync the magnet index for when the site is down

pf keeps a copy of the site's magnet index in `~/.cache/pirateface/index/`. When Pirate Face is
unreachable, listed models still download from it. How it syncs and what it trusts:
[docs/INDEX.md](docs/INDEX.md).

```bash
pf index          # what the copy holds, and whether the site has a newer build
pf index --sync   # mirror the newest build now (cron it weekly to stay fresh)
pf index --add    # add every magnet to qBittorrent or spill (asks first: needs a lot of disk)
```

### Identify files you already have

```bash
pf find-model ~/Downloads/model-00001-of-00002.safetensors    # which listed models hold this file
pf origin ~/.cache/huggingface/hub/models--Qwen--Qwen3-0.6B   # Hugging Face, ModelScope, Ollama or a lab
pf origin --index trust-index.jsonl.gz ./models               # the same, offline
```

### Keep a model findable after it leaves Hugging Face

`pf keep` stores a pointer from a repo id to a torrent on the BitTorrent DHT (BEP 44). If a model is
pulled from Hugging Face, anyone holding a copy can publish its magnet, and anyone with the repo id can
find it.

```bash
pf download Qwen/Qwen3-0.6B --save-torrent qwen.torrent
pf keep publish qwen.torrent --repo Qwen/Qwen3-0.6B    # refreshes every 30 min until Ctrl-C (--once to exit)
pf keep resolve Qwen/Qwen3-0.6B                        # the magnets the pointer holds (--files for hashes)
pf seed '<magnet from resolve>' ./models               # keep seeding, or the pointer leads nowhere
```

Anyone can write a pointer, so it helps you find a torrent but proves nothing about where it came
from. Your download is still checked against the infohash it names.

### Reclaim disk space

```bash
pf dedupe           # Unix only: report cache blobs duplicated in the shared store (dry run)
pf dedupe --apply   # hardlink them onto the shared copy
```

## More commands

```bash
pf seed magnet|infohash FOLDER               # raw target; FOLDER required, no submit (qBittorrent or spill)
pf seed --upgrade [repo]                     # relist v1 torrents as hybrid v1+v2 (per-file swarms); or switch to replacements
pf seed --update-trackers                    # add your seeding tracker to torrents already seeding
pf seed --update-per-file                    # per-file swarms for models you already seed (--no-per-file to turn off)
pf submit --repo org/model FOLDER            # package and submit a folder (--dry-run to preview; still writes the output folder)
pf submit --direct --repo org/model FOLDER   # your own model, not on Hugging Face (--license ID, --web-seed URL)
pf restore PATH...                           # upload .torrent files to fix a listing whose magnet stalls (prompts first; -y skips it)
```

`pf <command> --help` lists every flag. Per-file swarms, `--from-cache` and `--upgrade` need
BitTorrent v2, so qBittorrent or spill.

### How a file is fetched

1. Swarm: the torrent the site lists, joined by its v1 infohash (librqbit). Skipped when the site counts
   no seeders and Hugging Face has the repo.
2. Pirate Face web seed (BEP 19 over HTTP). The site currently answers these with a redirect to Hugging
   Face, which pf refuses (a web seed may not send it to another host), so expect step 3 instead.
3. Hugging Face.

When Hugging Face can take over, a swarm that sends nothing, or averages under 20 KiB/s, for
`PF_STALL_TIMEOUT` (60 seconds) is left for the next source.

`--hf-first` (or `PF_HF_FIRST=1`) puts Hugging Face first. Every byte is hashed and must match Hugging
Face's etag (sha256 for LFS files, git blob sha1 otherwise). A mismatch is discarded and the next
source is tried.

If Hugging Face is down, the site's listing stands in. If both are down, the cached magnet index does,
and the torrent's piece hashes are the only check (the CLI says so).

### Environment

| Variable | Use |
| --- | --- |
| `HF_TOKEN` | Gated Hugging Face repos (sent only to the Hugging Face host) |
| `HF_HUB_CACHE` | Where models go (default `~/.cache/huggingface/hub`) |
| `PIRATEFACE_KEY` | Account key for submitting (else the saved key file, else a prompt) |
| `QBT_URL`, `TR_HOST`, `SPILL_SOCKET` | Which torrent client to seed with |
| `PF_NO_UPLOAD`, `PF_MAX_UPLOAD_RATE` | Share nothing, or cap uploads (MB/s) |

[docs/ENV.md](docs/ENV.md) lists every variable, with defaults and how each compares to the Python client.

### Speed settings

The defaults are safe and good on most links. Three opt-in settings trade something for speed on
Hugging Face and web-seed downloads; [docs/BENCHMARKS.md](docs/BENCHMARKS.md) has the measurements.

| Variable | Default | Turn it on when | Cost |
| --- | --- | --- | --- |
| `PF_MAX_WORKERS=32` | 8 | A repo has many small files and each request takes a while (a far server) | More connections at once to the host |
| `PF_CONNECTIONS=4` (to 8) | 1 | One connection is capped below your link, as CDNs often do: large files fetch in 32 MiB ranges at once | Slower on a link with no such cap; a failed download starts over instead of resuming |
| `PF_NO_FSYNC=1` | off | Many small files on a fast link on Linux or Windows, where waiting for the drive can dominate (not measured there) | Crash safety, see below |

Why `PF_NO_FSYNC` is off by default: before a downloaded file is moved into the cache under its final
name, pf waits for the drive to confirm the bytes are stored (fsync; on macOS a full flush of the
drive's cache). On macOS pf groups that wait: each file is handed to the drive, and one full flush
covers every file handed over before it began, so 500 files of 64 KiB take 0.26 s with it and 0.21 s
without (it was 1.7 s with one flush per file). On Linux and Windows each file still waits for its own
fsync. Every byte is still hashed and checked against Hugging Face before the move, so a
bad download is never placed. What the fsync guards against is a power cut or crash right after the
move: the file can then be left with the right name and size but bytes that never reached the drive,
and pf trusts a cached file by its name and size without hashing it again (huggingface_hub does not
rehash either). If
that happens, delete the repo's folder in the cache and download again. The Python client does not
fsync at all, so `PF_NO_FSYNC=1` matches its behaviour.

```bash
PF_NO_FSYNC=1 PF_MAX_WORKERS=32 pf download org/model-with-many-files
PF_CONNECTIONS=8 pf download org/big-model --hf-first
```

## Library

```toml
[dependencies]
pirateface-rs = { version = "0.4", default-features = false, features = ["torrent"] }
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

| Feature | Default | What it adds |
| --- | --- | --- |
| `torrent` | yes | In-process BitTorrent (librqbit). Without it: site lookups, web seed, Hugging Face, verification |
| `cli` | yes | The `pf` / `pirateface` binaries |
| `blocking` | no | `pirateface::blocking::Client`, a sync facade over a private tokio runtime |

Synchronous callers such as turbospark use `blocking`. Don't call it from inside an async runtime;
use `Downloader` there.

```rust,ignore
// features = ["blocking", "torrent"]
let pf = pirateface::blocking::Client::from_env()?;
let out = pf.download(&pirateface::download::Request {
    repo: "Qwen/Qwen3-0.6B".into(),
    ..Default::default()
})?;
// out.root is the snapshot folder in the HF cache.
```

MSRV: Rust 1.100, whatever features are enabled (`rust-version` applies to the whole crate).

## Other languages

[`bindings/`](bindings/README.md) has the download side of the library (plan, download, get, lookup,
cancel). Each binding runs its own tokio runtime, so the host needs none.

| Language | Built with | Package |
| --- | --- | --- |
| Swift (macOS) | UniFFI, XCFramework | `bindings/swift` (SwiftPM) |
| Python | UniFFI, maturin | `pirateface-rs`, imported as `pirateface_rs` |
| Kotlin | UniFFI | generated sources only |
| Node / TypeScript | napi-rs | `pirateface-rs` (npm) |
| C (and Go, C#, Zig, ...) | cbindgen | `bindings/c/include/pirateface.h` + static or dynamic lib |

Seeding, submitting and restoring stay CLI-only, behind its confirmation prompts. There is no
WebAssembly build.

## Security

- The library forbids `unsafe` code; FFI code lives only in the binding crates. No shelling out.
- Site requests never follow redirects. A non-https `PF_API` gets a warning. The HF token goes only to
  the configured HF host and is dropped on cross-host redirects.
- Torrent paths are refused before any piece is requested: `..`, absolute paths, backslashes, Windows
  reserved names, case collisions, symlinks.
- Inputs are bounded: .torrent files up to 4 MB, bencode depth and size limits, capped JSON bodies.
  Web seeds are limited to pirateface.co or the `PF_API` host.
- Magnet-index shards are untrusted. Each magnet is rebuilt from its validated parts, and a shard's
  own trackers are never used. An unreadable removals list makes the index answer nothing.
- Writes go to a temp file in the destination folder, then fsync and rename.

To report a vulnerability, see [SECURITY.md](SECURITY.md).

## Development

```bash
cargo fmt --all --check && cargo clippy --all-targets --all-features && cargo test --all-features
```

Tests run offline against fixtures and local mock servers. [AGENTS.md](AGENTS.md) has the full check
list, the layout and the rules for changes. Releases follow [docs/RELEASE.md](docs/RELEASE.md), and
[CHANGELOG.md](CHANGELOG.md) lists what each version changed.

## License

MIT, as upstream. See [LICENSE](LICENSE).

## Differences from the Python client

Parity target: upstream `pirateface_cli` at commit `9c5c4e1` (0.3.2, 2026-12-15).

- `pf submit` does not add per-file swarms; only `pf seed` does.
- The in-process engine (librqbit, used by `download` and smart-seed) joins hybrid torrents by their v1
  infohash. v2-only swarms run only in an external client (qBittorrent or spill).
- Modes Python limits to qBittorrent (`--from-cache`, `--upgrade`, per-file swarms, `index --add`) also
  work with spill.
- `pf preview` shows an offline demo. `pf download org/model` shows a live dashboard
  by default on interactive stderr. Use `--no-tui` for individual progress bars.
  At 68 columns and 18 rows the logo appears beside the model, byte progress,
  active sources and file counts. Narrower windows use a compact view. Set `NO_COLOR=1` for ASCII.
  Redirected stderr and quiet mode keep their usual behavior.
- The web seed is its own step after the swarm (Python's libtorrent fetches from it next to the peers, and
  follows its redirects). So pf skips a swarm the site counts no seeders for, and leaves one that averages
  under 20 KiB/s, when Hugging Face can take over; Python's download has neither limit.
- `pf download` adds `--max-workers N` (files at once, default 8, or `PF_MAX_WORKERS`) and `-q/--quiet`.
- Downloads are fsynced before they are placed in the cache (Python does not; `PF_NO_FSYNC=1` skips it),
  and a large file can be fetched over several connections (`PF_CONNECTIONS`). See Speed settings.
- `pf work`: a 429, 5xx or redirect answer to a direct lease renewal keeps the lease and pauses (Python
  counts it as lost and gives the job back). After a submission that fails for a reason worth retrying,
  pf renews the lease before pausing, so a finished job is not lost to the 10-minute lapse.
- Smart-seed skips v2-only plan entries with a message, re-adds the files it holds after a restart
  before fetching anything (Python stops seeding them), and does not use web seeds. Each torrent writes
  its own folder, `<v1 infohash>/<name>` (Python shares `<name>` between listings of one name); files
  a manifest already places under `<name>` stay there. A hash check of files on disk is not counted as
  a stall, and the manifest is saved after each fetch.
- `pf keep` talks to the DHT over IPv4 only, prints the published time in UTC, and with `PF_NO_DHT`
  answers at once instead of timing out.
- Clearing a seed folder removes links to folders too (Python's walk keeps them), so a later link never
  writes through one to a place outside the seed folder.
- `pf dedupe` runs on Unix only (Linux, macOS), and its default cache also honours `HF_HOME`.
- `PF_LISTEN` binds one address (the first entry with a port), not every entry. pf's DHT client has
  its own socket, so a loopback listen address (`PF_NO_INCOMING`) turns the swarm's DHT off.
- The swarm's DHT is read-only and IPv4-only: pf looks a torrent's peers up (BEP 5 `get_peers`) when it
  adds the torrent, and a magnet's file list is retried with a fresh lookup until
  `PF_METADATA_TIMEOUT`. pf never announces itself on the DHT, so peers find a pf seed through its
  trackers.
- The Hugging Face token also comes from `HUGGING_FACE_HUB_TOKEN` or the `hf auth login` token file, for
  every request to the Hub (`pf work` included), not only from `HF_TOKEN`.
- No one-time star hint, so `PF_NO_STAR_HINT` has nothing to turn off.
- `pf seed`, `pf submit` and `pf seed --upgrade` show a progress bar while hashing the torrent (Python
  prints nothing between "Hashing and creating the torrent" and the result).
- `pf download --no-tui` draws a bar per file, colored by source, under a total for the repo (Python draws one
  uncolored bar per repo). Without ANSI styling both draw ASCII bars. pf also turns styling off for
  `CLICOLOR=0`, which Python ignores.
- Paths a site job or torrent supplies are checked before use (`pf work`, `pf keep`), and malformed
  site answers end in an `error:` line instead of a traceback.
- Commit ids from Hugging Face or the site must be 40 hex characters, and `pf work` job repo ids must be
  valid `owner/name` ids, before either is used in a path or URL.
- File names with control characters are refused on every platform (Python refuses them on Windows only),
  and remote error text is printed with control characters escaped.
- `pf seed`/`pf submit`/`pf work` also skip SSH keys of every type, `.p12`/`.pfx`, `credentials.json` and `token`.
- `pf origin --index` skips lines over 4 MiB.
- Error text that comes from a library (JSON parsing, connection failures) is worded differently.
- Python's `huggingface_hub` hook, which reroutes `hf download` through the swarm, has no equivalent:
  Rust callers use the [library API](#library).
