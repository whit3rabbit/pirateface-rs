# Changelog

All notable changes to `pirateface-rs`. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
and the crate uses [Semantic Versioning](https://semver.org/). The version tracks the minimum client
version the Pirate Face site accepts (`/api/cli`).

## [Unreleased]

## [0.5.0] - 2026-12-22

### Changed

- Library: `download::context::SwarmContext` has a `seeders` field, the site's seeder count.

### Fixed

- Downloads no longer wait on BitTorrent when nobody seeds the repo. When the site counts 0 seeders and
  Hugging Face has the files, pf says so and goes on without the swarm, instead of waiting out
  `PF_STALL_TIMEOUT` (60 s) and a peer lookup for every file. Not with `--hf-first`, and not for repos
  only Pirate Face has.
- A peer sending a few KB/s no longer holds a file for as long as its pieces take. When Hugging Face can
  take over, a swarm that averages under 20 KiB/s for `PF_STALL_TIMEOUT` is left like a stalled one.

## [0.4.0] - 2026-12-15

### Added

- `PF_CONNECTIONS` (1 to 8, default 1): fetch one large Hugging Face or web-seed file (64 MiB or more)
  over several HTTP range requests at once. Off by default; see `docs/BENCHMARKS.md` for when it helps.
- `PF_NO_FSYNC`: skip the fsync before a Hugging Face or web-seed download is placed (still hashed and
  checked first). Less crash safe, and little to gain on macOS, where the flushes are now grouped. See
  README "Speed settings".
- `PF_MAX_WORKERS` (1 to 32, default 8): the default for `pf download --max-workers` and for library
  requests with `concurrency` 0.
- `docs/BENCHMARKS.md`: every benchmark, how to rerun it, and a comparison with the Python client.
- Library: `hf::ranged::fetch_ranged`, `Config::connections`, `Config::max_workers` and
  `Config::no_fsync`; `hf::fetch::fetch_hashed` takes an `fsync` flag.
- `pf download` now shows a dashboard by default on interactive terminals. Use `--no-tui` for
  individual progress bars or `pf preview` for an offline demo. Result paths still go to stdout.
- `pf seed`, `pf submit` and `pf seed --upgrade` show a byte progress bar on stderr while they hash the
  torrent (only on a terminal, and not under `PF_QUIET`).
- `pf download --no-tui` shows a `total` bar above the per-file bars: bytes left to fetch and files done. Files
  already in the cache count as done without counting as downloaded, so the rate and ETA stay honest.
- Library: `hybrid::Options::on_bytes` reports bytes as they are hashed, and `Seeder::progress` takes a
  `work::WorkProgress` for the torrent builds it runs.

### Changed

- Hashing a large file (`pf seed`, `pf submit`, `pf work`) runs its v1 pieces, v2 leaves and sha256 on
  separate threads: about 2.9x faster for one big file, about 2.3x for many files at once. The torrent
  and its infohashes are unchanged.
- Hugging Face and web-seed downloads are hashed while they arrive instead of read back afterwards, and
  written through a 4 MiB buffer: download plus check is about 1.7x faster on a fast link.
- Faster offline lookups: one repo in the cached index (about 8x), `pf origin --index` (about 2x), and
  `pf dedupe` on an already hardlinked cache (each inode is read once, about 4x).
- `pf keep` publish stops waiting for a node that has not acknowledged its put after one query timeout
  (3 s), instead of the full 60 s.
- macOS: downloading many small files no longer waits for a full drive flush per file. Each finished
  file is handed to the drive, and one full flush covers every file handed over before it began; files
  are still stored on the drive before they are placed. 500 files of 64 KiB: 1.7 s to 0.26 s. Linux
  and Windows are unchanged. `rustix` (already in the tree) is now a direct dependency on Apple targets.
- Torrent clients are probed at once, so one that does not answer no longer delays the others.
- Library: `hf::fetch::fetch_hashed` downloads and returns the file's digest in the same pass.
- Progress bars draw a colored fill bar (per-file download bars had only numbers), and each file's
  label takes its source's color: swarm green, web seed cyan, Hugging Face yellow, cache dim. Where ANSI
  styling is off (`NO_COLOR`, `TERM=dumb`, `CLICOLOR=0`, the classic Windows console) bars are plain
  ASCII.
- `CLICOLOR=0` turns off ANSI styling everywhere pf uses it (progress, note labels, `pf keep`), as
  `NO_COLOR` does.
- Library: `seed::submit::build_torrent` takes a `&dyn WorkProgress` (pass `&work::NoProgress` for none).

## [0.3.0] - 2026-12-14

### Added

- Prebuilt release binaries for macOS (Apple silicon, Intel), Linux (x86_64, arm64; static, any
  distribution) and Windows (x64), with `SHA256SUMS` and build provenance on each GitHub release.
- Install with Homebrew (`brew install whit3rabbit/tap/pirateface`), a `.deb` package (amd64, arm64),
  `install.sh` for Linux and macOS (`curl ... | sh`) or `install.ps1` for Windows. Both scripts check the
  download against `SHA256SUMS` before installing.

### Changed

- Torrents of a repo at a commit are now named `<org>--<repo>@<commit_12>` (Canonical Packing Standard
  v1.1, upstream 0.3.2): `pf work` always, and `pf seed`/`pf submit` when given a full commit and no
  `--name`. Same-named repos of different orgs, and pinned commits of one repo, no longer share a
  folder. Existing torrents and their infohashes are unchanged.
- Library: `work::Job::model_name` is replaced by `Job::torrent_name`, which returns that packing
  name. New: `util::paths::packing_name`, `util::skip`, `work::validate_name` and
  `seed::package::link_under`.

### Fixed

- `pf smart-seed`: listings of one name (same-named repos of different orgs, revisions packed apart)
  no longer share a folder and overwrite each other's files. New torrents write `<v1 infohash>/<name>`
  in the Smart Seeding directory; files already held stay where they are (upstream #400).
- `pf smart-seed`: files already on disk are no longer recorded as partials when the engine's hash
  check (one torrent at a time) outlasts the stall timer. The stall and rate limits start once the
  check is done; the 12-hour deadline still counts it. The manifest is saved after each fetch, so a
  restart mid-cycle keeps what earlier fetches placed (upstream #401).
- `pf smart-seed`: after a restart, held files are seeded before the cycle's fetches instead of after
  them, which could take hours (upstream #405).
- `pf work`: a finished job whose submission fails for a reason worth retrying (the site cooling down,
  an outage) keeps its lease through the pause, instead of losing it to the 10-minute lapse and the
  hashed work with it. The message names the job and, when the site gave no error text, the HTTP
  status (upstream #410).
- `pf work` leaves out the paths `pf submit` leaves out (dotfiles such as `.gitattributes`, keys,
  partial downloads), so a rescue torrent no longer splits the swarm; a lease of only such files is
  given back (upstream 0.3.1).
- `pf smart-seed` no longer evicts a complete file of a model ranked at or above the one being fetched;
  only partials and lower-priority files make room (upstream 0.3.1).
- Security hardening across bencode/torrent parsing, download verification, `--local-dir`
  metadata isolation, gated/private Hugging Face repo checks, per-file/proof/quant validation,
  `pf work`/`pf smart-seed`/`pf origin`/`pf dedupe`/`pf keep`/DHT bounds, CLI terminal output
  escaping, and language bindings input validation.
- Bindings: the options' `Debug` (Rust), Python `str`/`repr`, Swift `description` and Kotlin
  `toString` no longer show the Hugging Face token; it prints as `<redacted>`.
- Bindings: requests and options have limits, refused with `invalid`: concurrency at most 64,
  10,000 files, 4096-byte paths, 1024-byte repo/revision/quant/token, timeouts up to one day, and
  1 MiB request / 64 KiB options JSON in C. A huge `concurrency` used to open that many downloads at once.
- Bindings: `progress` events come at most about 10 a second per file instead of once per received
  chunk. Listeners now run on a delivery thread per download call instead of inside the download, so
  a slow listener (a busy JS event loop, a paused debugger, a slow C or Swift callback) no longer
  stalls the download or the client, or trips stall timeouts. Pending progress is merged per file,
  so the queue stays small, and a call returns only after its listener has had every event. Node's
  queue to the JS thread is bounded (256) instead of unlimited.
- C: every `out` pointer is set to NULL when a call fails, instead of keeping the caller's old value.
  The header now spells out which strings to free and that they must not be modified.
- Documentation: the 0.2.0 bindings docs wrongly said that
  cancelling a Swift `Task` cancels the download: pass a `CancelToken` instead.
- `pf seed REPO FOLDER` no longer removes a torrent qBittorrent already had when its add or recheck
  fails, and no longer relinks the seed folder under a torrent a client is already seeding.
- Seed folders: hard links pf made (Windows without Developer Mode) are now cleared like symlinks when
  a recheck fails, so a client can't later write into the model file through them. Staging a folder
  onto itself no longer deletes that folder's own links first.
- `pf submit`/`pf seed` accept a Hugging Face snapshot whose blob links on to the cache-wide store
  (huggingface_hub 1.32+), which was refused as "links outside the model folder".
- `pf seed --upgrade` adds a replacement stopped and rechecks it; the old torrent is removed only
  when the replacement fully matches the files on disk.
- Smart Seeding: evicting one torrent keeps a file another held torrent (same name, other revision)
  still seeds, and a torrent opened under its v2 hash leaves the session when the plan names its v1.
- Ctrl-C during a `pf seed` recheck removes the stopped torrent pf added and clears its links, instead
  of leaving it in the client pointing at links to model files. A second Ctrl-C quits without waiting.
- Web seeds may redirect only within their own origin, never to another host.
- qBittorrent: every session cookie from the login is kept (newer builds name it after the port),
  and a lapsed session is renewed once. A recheck is not read as finished until the client showed
  a check or 10 seconds passed, so good files are no longer removed as incomplete.
- Swarm: after a stalled or cancelled fetch, the engine stops fetching that file; the DHT lookup for
  a new torrent no longer holds up fetches of torrents already open.
- DHT: when no bootstrap router resolves, the client reports it and is created again on the next
  use, instead of silently finding nothing for the whole run. `pf keep publish` retries each round.
- The index mirror deletes shards the current build no longer lists.
- A timeout environment variable too large for a duration (`PF_STALL_TIMEOUT=1e20`) is refused
  instead of crashing.
- Swift, Kotlin, Python: an exception thrown by an `EventListener` no longer panics inside Rust and
  aborts the download; it is dropped. `onEvent` is now declared as throwing `ListenerError`.

## [0.2.0] - 2026-12-14

First version for crates.io. Package `pirateface-rs`; the library is imported as `pirateface`; the
binaries are `pf` and `pirateface`.

### Added

- The swarm finds peers with pf's own DHT client (BEP 5 `get_peers`, IPv4, read-only) instead of
  librqbit's, which stopped for the whole run on the first "host unreachable" reply outside Windows.
  Magnets and bare infohashes then found no peers, and listed downloads waited out the stall timeout
  before falling back. A magnet's file list is retried with a fresh lookup until `PF_METADATA_TIMEOUT`.
- `scripts/live-smoke.sh`: a manual run of the read-only commands against the live site on the smallest
  seeded model, logging time and peak memory per step. Not part of CI.

- Bindings for other languages, built from one shared layer (`bindings/`): Swift, Kotlin and Python
  through UniFFI, Node/TypeScript through napi-rs, and a C ABI with a generated header. They cover
  plan, download, get, lookup and cancel, with progress events and stable error codes. Not published
  to crates.io; the `pirateface-rs` crate is unchanged.
- `pf download`: a repo, single files, a revision, `--local-dir`, or any magnet or infohash. Each file
  comes from the swarm, then the Pirate Face web seed, then Hugging Face (`--hf-first` reverses it),
  and is checked against Hugging Face's fingerprint before it is placed in the Hugging Face cache.
- Fallbacks when Hugging Face is down (the site's listing) or both are down (the cached magnet index).
- `pf index [--sync|--add]` for the cached magnet index, and `pf find-model` to find which listed models
  hold a local file.
- `index::summary` (a model count) and `index::load_one` (one repo) answer from the cached index
  without holding every model: `index::load` needs over 100 MB for a full index. `pf index` and the
  outage fallback of `pf download` use them.
- `pf seed`: seed a listed model, or package, submit and seed one that is not listed, through
  Transmission, qBittorrent or spill. Modes: `--hf-cache`, `--from-cache` (Hugging Face cache, Ollama
  store, `--comfyui DIR`), `--update-per-file`, `--upgrade [REPO | --mine]` and `--update-trackers`.
- Per-file swarms: each shared file of 1 MiB or more also seeds in its own BitTorrent v2 swarm
  (qBittorrent or spill). On by default for `pf seed`; `--no-per-file` turns it off.
- `pf submit` (with `--dry-run`) and `pf restore`.
- Hybrid v1+v2 torrent builder matching the site's packing spec.
- `blocking` feature: a synchronous client for callers without an async runtime.
- Hidden prompt for the Pirate Face key (rpassword); the key file is saved with mode 0600.
- `PF_NO_INCOMING`: listen on loopback only, which also turns the swarm's DHT off. `PF_LISTEN` now binds
  the address it names (it used only the port), and an unusable value is an error. `Config::listen_port`
  is now `Config::listen_addr`.
- `Config::debug` is gone: nothing read it. `PF_DEBUG` and `PF_LOG` set the CLI's log filter; library
  callers set up their own `tracing` subscriber.
- ANSI styling on Windows only inside Windows Terminal (`WT_SESSION`), as in the Python client.
- The swarm no longer announces torrents by local service discovery (LAN multicast), as in the Python
  client.
- `docs/ENV.md`: every environment variable, with defaults and Python parity.
- Downloads into the Hugging Face cache lock each blob (`.locks/<repo>/<etag>.lock`, as
  huggingface_hub does). Two paths with the same content no longer share one `.incomplete` file: the
  blob is fetched once and linked twice, and pf and huggingface_hub no longer write the same blob at once.
- Ctrl-C ends `pf` within 2 s, even while a long hash (seed, submit, origin, find-model) is running.
- `pf work`: lookahead spans are shared by all hashing threads. Peak memory is about
  (2 x threads + connections) x 32 MiB, not threads x (connections + 1) x 32 MiB. One thread is unchanged.
- A swarm download no longer holds up other files while a torrent re-checks its data, and cancel
  stops that wait.
- `pf smart-seed` keeps a file it was told to evict when its torrent cannot leave the session.
  `fleet::Engine::release` now returns `Result<()>`.
- MSRV is Rust 1.100 (`atoi` 3.1, pulled in through librqbit, needs at least 1.86).
- `pf work`: lease a queued model, stream it from Hugging Face through memory, build and submit the
  hybrid torrent. Resumable checkpoints are compatible with the Python client's.
- `pf smart-seed --budget SIZE` (also `pf seed --budget SIZE`): download and seed the most-needed
  model files in a dedicated folder, with `--dir`, `--max-down` and `--max-up`.
- `pf keep publish|resolve`: a repo id's magnet pointer on the DHT (BEP 44), over a built-in KRPC
  client.
- `pf origin`: where local files came from, via the site's trust API or an offline
  `trust-index.jsonl.gz` (`--index`).
- `pf dedupe`: find Hugging Face cache blobs duplicated in the shared store; `--apply` hardlinks them.
  Unix only.
- Cargo features `cli` and `torrent` (both default). Without `torrent`, downloads use the Pirate Face
  web seed and Hugging Face only.
- `pf seed --per-file` (the explicit form of the default), matching the Python flag.
- Every command and flag of the Python client now exists; README lists the deliberate differences.
- Commit ids from Hugging Face, the site's listing or a hub-cache ref file must be 40 hex characters
  before they name a snapshot folder; anything else is refused (`Error::Unsafe`) or ignored, so a
  hostile answer can no longer place or delete files outside the cache.
- Library and `blocking` callers, and `pf work` jobs, get repo ids checked as the CLI does (`owner/name`,
  no `..`, slashes or backslashes beyond the one separator).
- Torrents whose file sizes add up past 64 bits are refused instead of wrapping their offsets.
- `pf origin --index` skips lines longer than 4 MiB with a warning instead of reading them whole.
- `pf seed` and `pf submit` also leave out SSH keys of every type, `.p12`/`.pfx` files, and files named
  `credentials.json` or `token`.
- Torrent and Hugging Face file names with control characters are refused on every platform, and site
  error text in `pf work`, `pf seed --upgrade` and `error:` lines has its control characters escaped.
- `pf work` takes its lane lock before `--clear-progress` deletes anything, so it can no longer remove the
  checkpoint of a worker still running on that lane.
- `pf work`: a 429, 5xx or redirect answer to a direct lease renewal (before streaming, or the last one
  before submitting) no longer counts as a lost lease. The lease and finished hashes are kept and the job
  resumes after the usual pause.
- `pf work` library callers: a `max_download_rate` that is not a positive number is refused with
  `Error::Invalid` instead of panicking.
- `pf work`: the "Not listed (unexpected 200 body)" line shows the site's object keys in the order sent.
- `pf keep resolve` shows control characters and bidi overrides in DHT and site text as `\u{..}`, so a
  pointer's name or note cannot add lines or restyle the terminal.
- `pf dedupe --apply` skips any blob or target that changed or gained a hardlink since the scan, and never
  deletes an existing `.dedupe-tmp` file.
- Smart-seed: evicting a partly downloaded file frees the bytes it was counted as (its size on disk), and
  the heartbeat's response is read with a size limit.
- `pf download` fetches 8 files at a time by default, as the Python client does (`--max-workers` still
  sets it). Library callers that leave `Request::concurrency` at 0 also get 8 (it was 1); the default is
  `download::DEFAULT_CONCURRENCY`.
- `pf download`: `pirateface/` repos are asked of Pirate Face first, so Hugging Face is never asked about
  one Pirate Face has.
- `pf download`: when the site's .torrent for a listed repo is missing or cannot be read, the file list
  comes from peers through the magnet (within `PF_METADATA_TIMEOUT`) instead of dropping the swarm.
- Swarm stall timers (`pf download`, smart-seed's stall and 20 KiB/s checks) count bytes received from
  peers, not only verified pieces, so a slow swarm with large pieces is no longer called stalled. At most
  256 MiB received without a verified piece counts, so bad data cannot keep a fetch alive.
- `pf restore` finds `.TORRENT` (any case) in folders, and an answer it cannot read counts as one failed
  file instead of stopping the batch. `restore::Outcome` gains `Unreadable` and `Unexpected`.
- `pf seed`: the v1-only partial-folder warning ends with the `pf seed --upgrade REPO` hint.
- `--budget` accepts a space between number and unit (`200 G`).

## 0.1.0

Development version, never published.

[Unreleased]: https://github.com/whit3rabbit/pirateface-rs/compare/v0.5.0...HEAD
[0.5.0]: https://github.com/whit3rabbit/pirateface-rs/releases/tag/v0.5.0
[0.4.0]: https://github.com/whit3rabbit/pirateface-rs/releases/tag/v0.4.0
[0.3.0]: https://github.com/whit3rabbit/pirateface-rs/releases/tag/v0.3.0
[0.2.0]: https://github.com/whit3rabbit/pirateface-rs/releases/tag/v0.2.0
