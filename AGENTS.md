# AGENTS.md

Guidance for coding agents working in this repo. The README covers what the crate does for users;
this file covers how to change it safely.

## What this is

`pirateface-rs` (imported as `pirateface`, repo github.com/whit3rabbit/pirateface-rs): one unofficial
Rust crate with a library and two binaries (`pf`, `pirateface`), a full-parity port
of the Python client at https://github.com/pirateface/pirateface_cli. It downloads Hugging Face models
from Pirate Face BitTorrent seeders, verified against Hugging Face, and seeds or submits models
through the user's own torrent client. It is published to crates.io, and turbospark uses it as a
library (often through the `blocking` feature).

The Python client is the reference for behavior: messages, exit codes, site API calls, refusal
rules. When porting or fixing a command, read the matching Python module first and keep the same
behavior unless there is a stated reason not to. Known deliberate differences:

- `pf submit` does not add per-file swarms; only `pf seed` does (`Seeder::per_file`).
- librqbit joins hybrid torrents by their v1 infohash; v2-only swarms run only in external clients
  (qBittorrent or spill). Smart-seed skips v2-only plan entries with a message.
- Site-provided paths are checked (`util/paths.rs`) before use everywhere, including `pf work` jobs
  and `pf keep` file lists; Python trusts some of them.
- Smart-seed re-adds held torrents after a restart and removes a torrent from the session before
  evicting its files.
- `pf keep` uses its own KRPC client (`src/dht/`, IPv4, read-only nodes) because librqbit has no BEP 44.
- `pf dedupe` is Unix-only (no inode or link-count API on stable Windows without new dependencies).
- Commit ids (HF `sha`, site `revision`, ref files) must be 40 hex before use (`patterns::commit_id`);
  `pf work` repo ids and library `Request.repo` must pass `is_repo`.
- Control characters in file names are refused on every OS; remote text is printed through
  `util::text::printable`. The seed skip list (`seed/package.rs`) is wider than Python's.

The README section "Differences from the Python client" is the user-facing list; keep both in step.
Every Python command and flag is ported (parity target: upstream `3470e25`).

## Commands

Run all of these before calling a change done (CI runs the same set):

```bash
cargo fmt --all --check
cargo clippy --all-targets --all-features
cargo test --all-features
cargo check --no-default-features
cargo check --no-default-features --features blocking
scripts/check-lines.sh
cargo deny check
```

CI sets `RUSTFLAGS=-D warnings`, so a warning anywhere is a failure. MSRV is 1.100 (current stable
when it was set). Raising it also turns on clippy lints for newer features, so
expect clippy fixes with any bump. CI checks it with `cargo +1.100 check --all-features`.

## Layout

| Path | What lives there |
| --- | --- |
| `src/config.rs` | `Config::from_env()`: site, HF and swarm settings, plus the `Env` lookup every environment reader takes. Client and account variables are read where they are used; `docs/ENV.md` lists every one |
| `src/error.rs` | The crate's `Error` enum; the CLI maps variants to exit codes (`cli/ask.rs`) |
| `src/util/` | Atomic writes, hashing, path safety, shared regexes, size parsing |
| `src/bencode/`, `src/torrent/` | Bencode, .torrent parsing, magnets, the hybrid v1+v2 builder |
| `src/api/` | Pirate Face site client (read and write endpoints, listing types) |
| `src/hf/` | Minimal Hugging Face client and HF cache layout |
| `src/swarm/` | librqbit session (feature `torrent`) |
| `src/download/` | The download orchestrator: swarm, web seed, Hugging Face, verify, place |
| `src/index/` | Cached magnet index: shards, sync, `index --add` |
| `src/clients/` | Transmission, qBittorrent and spill clients; `Client` wraps them |
| `src/seed/` | `pf seed` and `pf submit`; `per_file/`, `upgrade.rs`, `hf_cache.rs`, `from_cache/` |
| `src/account.rs`, `src/prompt.rs` | API key storage and the `Ask` prompt abstraction |
| `src/restore.rs` | `pf restore` |
| `src/work/` | `pf work`: lease loop, streamed Hugging Face source, resumable hashing, checkpoints |
| `src/fleet/` | Smart Seeding (`pf smart-seed`, `pf seed --budget`; feature `torrent`) |
| `src/keep/`, `src/dht/` | `pf keep` and its KRPC / BEP 44 client |
| `src/dedupe/`, `src/origin/` | `pf dedupe` and `pf origin` |
| `src/blocking.rs` | Sync facade (feature `blocking`) |
| `src/cli/` | clap definitions and command wiring (feature `cli`); keep logic in the library |
| `tests/` | Integration tests; `tests/common/mod.rs` builds a `Config` aimed at mock servers |

## Rules

- **Files stay under 400 lines.** `scripts/check-lines.sh` checks `src/` and `tests/`. Split a module
  before it reaches the limit; don't compress code to fit.
- **No unsafe.** `unsafe_code = "forbid"` is set in `Cargo.toml`. No shelling out to other programs.
- **No `unwrap()` outside tests** (clippy `unwrap_used`). Return an `Error` with a message that says
  what failed and what to do.
- **Feature gates.** The library must build without `cli` and without `torrent`. Code that needs
  librqbit goes behind `#[cfg(feature = "torrent")]`; clap, indicatif and rpassword only in `src/cli/`.
- **Dependencies.** Ask before adding or upgrading one. New ones must pass `cargo deny` (licence
  allowlist in `deny.toml`).
- **Comments explain why**, not what. Match the existing tone in user-facing messages: short, plain,
  and saying what to do next.
- **Output.** `pf download` prints only result paths on stdout; progress and notes go to stderr. The
  seed and submit commands follow the Python client's output.

## Security invariants

Don't weaken these without an explicit decision from the maintainer:

- Site requests never follow redirects. The Pirate Face key is sent only to `PF_API`; the HF token only
  to the configured HF host, and it is dropped on cross-host redirects.
- Every byte from the swarm or a web seed is hashed and checked before it is placed. A mismatch is
  discarded, never kept.
- Torrent paths are validated before any piece is requested (`util/paths.rs`): no `..`, absolute paths,
  backslashes, Windows reserved names, case collisions or symlinks.
- Inputs are bounded: .torrent size, bencode depth, JSON body size. Web seeds are limited to
  pirateface.co or the `PF_API` host.
- Writes go through `util/atomic.rs` (temp file in the same folder, fsync, rename). The key file is
  0600 in a 0700 folder.
- Local model files are only read and linked, never changed. Cleanup (`seed::package::clear_links`)
  removes only symlinks and empty folders inside pf's own seed folder.
- Gated or private Hugging Face repos are never seeded or submitted.
- Commands that send data to the site (submit, restore) ask first unless `-y` is given.

## Tests

- Tests run offline: fixtures, temp folders and `wiremock` servers only. Never reach the real site,
  Hugging Face or a real torrent client from a test.
- Never touch the user's real torrent clients or real key while developing. For a manual smoke run,
  isolate everything:

  ```bash
  S=$(mktemp -d)
  env -u PIRATEFACE_KEY XDG_CONFIG_HOME=$S/cfg HF_HUB_CACHE=$S/hub OLLAMA_MODELS=$S/ollama \
      PIRATEFACE_SEEDS=$S/seeds QBT_URL=http://127.0.0.1:9 TR_HOST=127.0.0.1:9 \
      SPILL_SOCKET=$S/none.sock target/debug/pf seed --hf-cache </dev/null
  ```

- Environment variables: `std::env::set_var` is unsafe in edition 2024, so each reader has a form
  that takes a `config::Env` (the public function passes `config::process_env`), and unit tests pass
  `config::test_env(&[...])`. End to end, run `CARGO_BIN_EXE_pf` with `env_clear()` as
  `tests/env_cli.rs` does. A new variable also gets a row in `docs/ENV.md` and a test.
- Never run a command that POSTs to the live site (submit, restore, upgrade, index --add with a key)
  without the maintainer asking for it. `pf submit --dry-run` sends nothing.
- When behavior follows the Python client, a test should pin the same result (paths skipped, messages
  that callers or scripts match on, exit codes such as 75 for rate limits).

## Git

- Add a line to `CHANGELOG.md` (under the unreleased version) for every change a user or library
  caller would notice.
- Commit only when asked. Don't commit `target/`, scratch output, keys or `.env` files.
- The crate version tracks the site's minimum client version (`/api/cli` `minVersion`); bump it only
  on request.
- A pushed `vX.Y.Z` tag publishes to crates.io (`.github/workflows/release.yml`), and a published
  version cannot be replaced. Never create or push tags unless asked. Before tagging, run
  `cargo publish --dry-run --locked`.
