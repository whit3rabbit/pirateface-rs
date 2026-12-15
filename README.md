# pirateface-rs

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

Every method installs two names for the same program, `pf` and `pirateface`.

**Cargo** (any platform with Rust 1.100 or newer):

```bash
cargo install pirateface-rs
```

**Homebrew** (macOS, Linux):

```bash
brew install whit3rabbit/tap/pirateface
```

**Linux or macOS, prebuilt binary** (installs to `~/.local/bin`, no sudo):

```bash
curl -fsSL https://raw.githubusercontent.com/whit3rabbit/pirateface-rs/master/install.sh | sh
```

**Windows** (PowerShell; installs to `%LOCALAPPDATA%\Programs\pirateface` and adds it to your PATH):

```powershell
irm https://raw.githubusercontent.com/whit3rabbit/pirateface-rs/master/install.ps1 | iex
```

**Debian, Ubuntu**: download `pirateface_<version>_amd64.deb` (or `_arm64.deb`) from the
[latest release](https://github.com/whit3rabbit/pirateface-rs/releases/latest), then:

```bash
sudo apt install ./pirateface_*.deb
```

Both install scripts check the download against the release's `SHA256SUMS` and install nothing on a
mismatch. `PF_INSTALL_VERSION=X.Y.Z` picks a release other than the latest; `PF_INSTALL_DIR` picks
the folder. Release binaries are built for macOS (Apple silicon, Intel), Linux (x86_64, arm64; static,
any distribution) and Windows (x64), and each release carries build provenance
(`gh attestation verify <file> -R whit3rabbit/pirateface-rs`).

## CLI

```bash
pf download org/model                        # into the Hugging Face cache (--local-dir DIR for a folder)
pf download magnet|infohash                  # raw v1 target: the magnet's own trackers and web seeds (bare 40-hex: DHT only)
pf download org/model --file config.json     # one file only, repeatable (--no-upload, --no-dht, --max-download-rate 20)
pf seed org/model [FOLDER]                   # seed a model, submitting it after seeding if Pirate Face doesn't list it
pf seed magnet|infohash FOLDER               # raw target; FOLDER required, no submit (qBittorrent or spill)
pf seed --hf-cache                           # every complete model in the Hugging Face cache, asking per model
pf seed --from-cache                         # seed already-listed torrents from cached files (qBittorrent or spill)
pf seed --comfyui DIR                        # also hash ComfyUI weight files, matched by content hash (implies --from-cache)
pf seed --upgrade [repo]                     # relist v1 torrents as hybrid v1+v2 (per-file swarms); or switch to replacements
pf seed --update-trackers                    # add your seeding tracker to torrents already seeding
pf seed --per-file                           # one swarm per shared file (1 MiB+), on by default (--no-per-file to turn off)
pf seed --update-per-file                    # per-file swarms for models you already seed
pf seed --budget 200G                        # download and seed the most-needed model files, in a dedicated folder
                                             # (pf smart-seed --budget 200G is the same command)
pf submit --repo org/model FOLDER            # package and submit a folder (--dry-run to preview; still writes the output folder)
pf submit --direct --repo org/model FOLDER   # your own model, not on Hugging Face (--license ID, --web-seed URL)
pf work                                      # build torrents for queued model requests, streamed from Hugging Face (--once: one job)
pf work --hashing-threads 3                  # stream and hash up to three files of the same model at once
pf restore PATH...                           # upload .torrent files to fix a listing whose magnet stalls (prompts first; -y skips it)
pf index [--sync|--add]                      # the cached magnet index; --add puts its magnets in qBittorrent or spill
pf find-model FILE                           # which listed models hold this file (sha256)
pf keep publish|resolve                      # a model's magnet on the DHT, found by its repo id
pf origin <path...>                          # where local files came from (--index for a trust-index.jsonl.gz offline)
pf dedupe                                    # duplicate Hugging Face cache blobs (--apply to hardlink, default dry run)
```

`pf <command> --help` lists every flag.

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

### Differences from the Python client

Parity target: upstream `pirateface_cli` at commit `9c5c4e1` (0.3.2, 2026-12-15).

- `pf submit` does not add per-file swarms; only `pf seed` does.
- The in-process engine (librqbit, used by `download` and smart-seed) joins hybrid torrents by their v1
  infohash. v2-only swarms run only in an external client (qBittorrent or spill).
- Modes Python limits to qBittorrent (`--from-cache`, `--upgrade`, per-file swarms, `index --add`) also
  work with spill.
- `pf download` adds `--max-workers N` (files at once, default 8) and `-q/--quiet`.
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
  Rust callers use the library API below.

### Environment

| Variable | Meaning |
| --- | --- |
| `PF_API` | Site base URL (default `https://pirateface.co`) |
| `PF_API_BASE` | Trust lookup base for `pf origin` (default `PF_API`) |
| `PF_CACHE` | pf's own cache: swarm data, .torrent files, index |
| `HF_HUB_CACHE`, `HF_HOME` | Hugging Face cache location |
| `HF_ENDPOINT`, `HF_TOKEN` | Hugging Face endpoint and token (sent only to that host) |
| `PF_HF_FIRST` | Hugging Face before the swarm |
| `PF_DISABLE` | Skip Pirate Face entirely |
| `PF_NO_SWARM` | No in-process BitTorrent; web seed and Hugging Face only |
| `PF_NO_UPLOAD`, `PF_MAX_UPLOAD_RATE` | Share nothing; upload cap (MB/s) |
| `PF_NO_DHT` | No DHT: trackers and web seeds only |
| `PF_LISTEN`, `PF_NO_INCOMING` | Listen address (`0.0.0.0:0,[::]:0` form); loopback only |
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
| `PF_QUIET` | No progress output |

Every variable, with defaults and how each compares to the Python client: [docs/ENV.md](docs/ENV.md).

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

MSRV: Rust 1.100, whatever features are enabled (`rust-version` applies to the whole crate). If
turbospark's MSRV is older, either depend on `pirateface` only from turbospark's CLI crate, or raise
turbospark's MSRV to 1.100.

Do not call the blocking client from inside an async runtime. Use `Downloader` there.

## Other languages

[`bindings/`](bindings/README.md) has the download side of the library (plan, download, get, lookup,
cancel) for other languages. Each binding runs its own tokio runtime, so the host needs none.

| Language | Built with | Package |
| --- | --- | --- |
| Swift (macOS) | UniFFI, XCFramework | `bindings/swift` (SwiftPM) |
| Python | UniFFI, maturin | `pirateface-rs`, imported as `pirateface_rs` |
| Kotlin | UniFFI | generated sources only |
| Node / TypeScript | napi-rs | `pirateface-rs` (npm) |
| C (and Go, C#, Zig, ...) | cbindgen | `bindings/c/include/pirateface.h` + static or dynamic lib |

Seeding, submitting and restoring are not exposed: they send data to the site and stay behind the CLI's
confirmation prompts. There is no WebAssembly build: the library needs a filesystem, threads and
sockets, and browsers cannot follow Hugging Face's download redirects across origins.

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

## Development

```bash
cargo fmt --all --check && cargo clippy --all-targets --all-features && cargo test --all-features
cargo check --no-default-features && cargo check --no-default-features --features blocking
scripts/check-lines.sh && cargo deny check
cargo test --workspace   # also the shared binding layer and the C ABI
```

No source file may reach 400 lines (CI enforces this). Tests run offline against fixtures and local mock
servers. [AGENTS.md](AGENTS.md) has the layout, the rules for changes and the security invariants; it is
written for coding agents and works as a contributor guide too.

### Releasing

Pushing a tag `vX.Y.Z` that equals the version in `Cargo.toml` runs `.github/workflows/release.yml`:
format, clippy, line limit and tests (a subset of CI), release binaries and `.deb` packages for every
platform, `cargo publish`, a GitHub release with `SHA256SUMS`, and the Homebrew formula in
`whit3rabbit/homebrew-tap`. It needs a crates.io API token stored as the `CARGO_REGISTRY_TOKEN` secret
of the `crates-io` environment (or as a repository secret), and `HOMEBREW_TAP_TOKEN` (write access to
the tap) for the formula; without it the tap step is skipped.

A published version cannot be replaced, so follow [docs/RELEASE.md](docs/RELEASE.md) before tagging.

```bash
git tag vX.Y.Z && git push origin vX.Y.Z
```

## Changelog and security

[CHANGELOG.md](CHANGELOG.md) lists what each version changed. To report a vulnerability, see
[SECURITY.md](SECURITY.md).

## License

MIT, as upstream.
