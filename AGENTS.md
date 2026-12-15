# AGENTS.md

Guidance for coding agents working in this repo. The README covers what the crate does for users;
this file covers how to change it safely.

## What this is

`pirateface-rs` (imported as `pirateface`): a library and two binaries (`pf`, `pirateface`) porting
the Python client at https://github.com/pirateface/pirateface_cli. turbospark uses the library, often
through the `blocking` feature, so public API changes have a downstream caller.

The Python client is the reference for behavior: messages, exit codes, site API calls, refusal
rules. When porting or fixing a command, read the matching Python module first and keep the same
behavior unless there is a stated reason not to. README "Differences from the Python client" lists
the deliberate differences (parity target: upstream `9c5c4e1`). Don't "fix" them back to Python, and
add any new one there. Reasons the README leaves out:

- `pf keep` has its own KRPC client (`src/dht/`, IPv4, read-only nodes) because librqbit has no BEP 44.
  The swarm uses it too (`swarm/peers.rs`): librqbit-dht 9.1.0 shuts down on the first UDP receive
  error outside Windows (an ICMP "unreachable", common behind VPNs), and librqbit takes extra peers
  only when a torrent is added. Re-check both before turning librqbit's DHT back on.
- `pf dedupe` is Unix-only: stable Windows has no inode or link-count API without new dependencies.
- Smart-seed removes a torrent from the session before evicting its files.

## Commands

Run all of these before calling a change done:

```bash
cargo fmt --all --check
cargo clippy --all-targets --all-features
cargo clippy --workspace --all-targets
cargo test --all-features
cargo check --no-default-features
cargo check --no-default-features --features blocking
scripts/check-lines.sh
cargo deny check
```

For a change under `bindings/` (or to a type they mirror, such as `EventData`, `OutcomeData`, `PlanData`, `BindError` in `bindings/shared`):

```bash
cargo test --workspace
scripts/gen-c-header.sh --check
bindings/c/tests/run-smoke.sh
PROFILE=debug ARCHS=arm64 scripts/build-xcframework.sh && (cd bindings/swift && swift test)
scripts/build-python.sh develop && pytest bindings/python/tests   # inside a virtualenv with maturin
(cd bindings/node && npm install && npm run build:debug && npm test)
```

CI runs these with `RUSTFLAGS=-D warnings` (a warning anywhere fails), plus `cargo package --locked`,
a `pf <cmd> --help` smoke run and an MSRV job. MSRV is 1.100: check it with
`cargo +1.100 check --all-features`. Raising it enables newer clippy lints, so expect fixes.

## Layout

| Path | What lives there |
| --- | --- |
| `src/config.rs` | `Config::from_env()`: site, HF and swarm settings, plus the `Env` lookup every environment reader takes. Client and account variables are read where they are used; `docs/ENV.md` lists every one |
| `src/error.rs` | The crate's `Error` enum. The CLI exits 75 on `RateLimited` (`cli/ask.rs`), 1 on other errors |
| `src/util/` | Atomic writes, hashing, path safety, shared regexes (`patterns.rs`), size parsing |
| `src/swarm/`, `src/fleet/` | librqbit session and Smart Seeding (feature `torrent`) |
| `src/blocking.rs` | Sync facade (feature `blocking`) |
| `src/cli/` | clap definitions and command wiring (feature `cli`). Keep logic in the library |
| `bindings/` | Workspace crates for other languages (`shared`, `uniffi`, `node`, `c`). See `bindings/README.md` |
| `tests/` | Integration tests. `tests/common/mod.rs` builds a `Config` aimed at mock servers |
| `packaging/`, `install.sh`, `install.ps1` | Homebrew formula template, `.deb` builder, and the install scripts that fetch release binaries (`.github/workflows/release.yml` builds them) |

## Rules

- **Files stay under 400 lines.** `scripts/check-lines.sh` checks every `.rs` under `src/`, `tests/` and `bindings/`. Split a module
  before it reaches the limit; don't compress code to fit.
- **No shelling out** to other programs. (`unsafe` is already forbidden in `Cargo.toml`.)
- **No `unwrap()` outside tests** (clippy `unwrap_used`). Return an `Error` with a message that says
  what failed and what to do.
- **Feature gates.** The library must build without `cli` and without `torrent`. Code that needs
  librqbit goes behind `#[cfg(feature = "torrent")]`; clap, indicatif and rpassword only in `src/cli/`.
- **Dependencies.** Ask before adding or upgrading one. New ones must pass `cargo deny` (licence
  allowlist in `deny.toml`).
- **User-facing messages** are short, plain, and say what to do next. Match the existing tone.
- **Output.** `pf download` prints only result paths on stdout; progress and notes go to stderr. The
  seed and submit commands follow the Python client's output.

### Bindings

- Mapping to plain data lives once, in `bindings/shared`. The other binding crates only mirror its types
  for their language; a new field goes in `shared` first, then in all three.
- Bindings expose download-side calls only. Commands that send data to the site stay CLI-only.
- Input limits (`bindings/shared/src/limits.rs`) and token redaction (`ClientOptions::fmt_redacted`)
  live in `shared`. A new input field gets a limit there; a new secret field is redacted there.
- `unsafe` is allowed only in `bindings/uniffi`, `bindings/node` and `bindings/c`. Every C entry point
  that runs library code goes through `guard` (`catch_unwind` if it returns nothing; no panic crosses
  `extern "C"`), with a `// SAFETY:` note per block.
- Error codes (`bindings/shared/src/error.rs`) are a public contract: add codes, never rename them.

## Security invariants

Don't weaken these without an explicit decision from the maintainer:

- Site requests never follow redirects. The Pirate Face key is sent only to `PF_API`; the HF token only
  to the configured HF host, and it is dropped on cross-host redirects.
- Every byte from the swarm or a web seed is hashed and checked before it is placed. A mismatch is
  discarded, never kept.
- Torrent paths are validated before any piece is requested (`util/paths.rs`): no `..`, absolute paths,
  backslashes, Windows reserved names or case collisions; symlinks are refused in `torrent/meta.rs`.
  Site-provided `pf work` job paths go through the same checks. `pf keep` only prints its file list and
  never writes those paths.
- Commit ids (HF `sha`, site `revision`, ref files) must be 40 hex before use (`patterns::commit_id`).
  `pf work` repo ids and library `Request.repo` must pass `is_repo`.
- File names with control characters are refused on every OS. Remote text is printed through
  `util::text::printable` (`pf keep`: `keep::show::printable`).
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
- Live smoke run (manual, never in CI): `scripts/live-smoke.sh` picks the smallest seeded model
  (`examples/smoke_pick.rs`), runs the read-only commands isolated, and writes time, peak RSS and
  logs per step to `target/live-smoke/<stamp>/`. Keep it free of anything that writes to the site.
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
- A pushed `vX.Y.Z` tag publishes to crates.io, the GitHub release and the Homebrew tap
  (`.github/workflows/release.yml`), and a published version cannot be replaced. Never create or push
  tags unless asked. **Read
  [docs/RELEASE.md](docs/RELEASE.md) before bumping the version, tagging or making a GitHub release**:
  it covers the crate, README, CHANGELOG and CI updates, the checks (including
  `cargo publish --dry-run --locked`) and the GitHub release.
