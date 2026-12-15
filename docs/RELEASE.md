# Releasing

How to cut a `vX.Y.Z` release of `pirateface-rs`. A pushed tag publishes to crates.io through
`.github/workflows/release.yml`, and a published version can never be replaced or reused, so do every
step below before the tag exists.

Below, `X.Y.Z` is the new version. Set it once in your shell:

```bash
V=X.Y.Z
```

## 1. Decide the version

- The crate version tracks the site's minimum client version (`/api/cli` `minVersion`). Bump it only
  when the maintainer asks for a release.
- Start from a clean `master` that matches `origin/master`, with CI green on the last push.

## 2. Update the crate

- `Cargo.toml`: set `version = "X.Y.Z"`. If the MSRV changes, set `rust-version` too, here and in every
  `bindings/*/Cargo.toml`.
- Bindings: set the same `version` in `bindings/{shared,uniffi,node,c}/Cargo.toml`,
  `bindings/node/package.json` and `bindings/python/pyproject.toml`. Then, in `bindings/node`, run
  `npm install --package-lock-only` and `npm run build:debug`, and commit `package-lock.json` and
  `index.js` (the loader hardcodes the version, and CI fails if it is stale).
- `Cargo.lock`: run `cargo check` so the lock file picks up the new version. The release workflow
  builds with `--locked`, so a stale lock file fails the publish.

## 3. Update the README

Search for the old version and the MSRV and update every hit that should move:

```bash
st -n '0\.[0-9]+\.[0-9]+|0\.[0-9]+"|1\.100' README.md
```

- Dependency snippets (`pirateface-rs = { version = "X.Y", ... }`).
- The tag example under "Releasing".
- The MSRV paragraph, if `rust-version` changed.
- "Differences from the Python client": the upstream parity commit, if it moved, plus any new
  deliberate difference. Keep `docs/ENV.md` on the same parity commit.

## 4. Update CHANGELOG.md

- Rename `## [Unreleased]` (or `## [X.Y.Z] - unreleased`) to `## [X.Y.Z] - YYYY-MM-DD` (the release
  date).
- Check that every change a user or library caller would notice has a line. Compare against the commits
  since the last tag: `git log --oneline vPREV..HEAD`.
- Add the link reference at the bottom:
  `[X.Y.Z]: https://github.com/whit3rabbit/pirateface-rs/releases/tag/vX.Y.Z`.

## 5. Check the CI workflows

- `.github/workflows/ci.yml`:
  - The `msrv` job toolchain equals `rust-version` in `Cargo.toml`.
  - The `package` job's `pf <cmd> --help` loop lists every command `pf` ships. Add any command
    ported since the last release.
- `.github/workflows/release.yml`: its checks should still match the AGENTS.md command list. It does
  not run `cargo deny`, the MSRV check, `cargo package` or the `--help` smoke run, so those are covered
  only by CI on `master` and by the local run in step 6.
- Changes to either workflow need the maintainer's approval (AGENTS.md, "Ask first").

## 6. Run the checks locally

Everything from AGENTS.md "Commands", with warnings as errors like CI, plus the release-only checks:

```bash
export RUSTFLAGS="-D warnings"
cargo fmt --all --check
cargo clippy --all-targets --all-features --locked
cargo clippy --workspace --all-targets --locked
cargo test --all-features --locked
cargo test --workspace --locked
cargo check --no-default-features --locked
cargo check --no-default-features --features blocking --locked
scripts/check-lines.sh
cargo deny check
cargo +1.100 check --all-features
cargo +1.100 check --workspace --all-targets
cargo build --release --locked
for cmd in download seed submit work smart-seed restore index find-model dedupe origin keep; do target/release/pf "$cmd" --help >/dev/null || echo "FAIL $cmd"; done
cargo package --locked
cargo publish --dry-run --locked
```

The Swift, Python, Node and C binding checks are listed in AGENTS.md "Commands"; CI runs them too.

`cargo package --list` shows what goes into the crate. Make sure no keys, `.env` files or scratch
output are in it.

## 7. Commit and push

Commit the version, README, CHANGELOG and any CI changes as one release commit, for example
`Release X.Y.Z`. Push to `master` and wait for every job in `ci.yml` (the bindings jobs included) to
pass. Do not tag a commit CI has not passed.

## 8. Tag

The tag must equal `v` plus the `Cargo.toml` version, or the workflow stops before publishing.

```bash
git tag -a "v$V" -m "v$V"
```

```bash
git push origin "v$V"
```

The `Release` workflow then runs the checks again from the tagged sources and runs `cargo publish`. It
needs `CARGO_REGISTRY_TOKEN` as a secret of the `crates-io` environment (or the repository). If the
environment has required reviewers, approve the run in the Actions tab.

## 9. Make the GitHub release

The workflow publishes to crates.io only; it does not create a GitHub release. Once the publish has
succeeded, make one from the CHANGELOG section for this version:

```bash
awk -v v="$V" 'index($0, "## [" v "]") == 1 {p=1; next} p && /^## / {exit} p' CHANGELOG.md > "/tmp/notes-$V.md"
```

```bash
gh release create "v$V" --verify-tag --title "v$V" --notes-file "/tmp/notes-$V.md"
```

`--verify-tag` stops `gh` from creating a fresh tag from the default branch if the pushed one is missing.
Add `--prerelease` for a pre-release version such as `X.Y.Z-rc.1`.

## 10. After the release

- Check the crate on crates.io and that docs.rs built it (all features).
- Open the next section at the top of CHANGELOG.md: `## [Unreleased]`, or `## [next version] -
  unreleased` once the next version is known.
- Tell downstream callers (turbospark) about any public API change.

## If something goes wrong

- **Workflow failed before `cargo publish`** (tag mismatch, failing check): nothing reached crates.io.
  Fix it on `master`, then move the tag with the maintainer's OK (`git push origin :refs/tags/vX.Y.Z`,
  retag, push again).
- **Bad version already on crates.io**: it cannot be replaced. `cargo yank --version X.Y.Z` stops new
  dependents from picking it, then release a fixed patch version. Note the yank in CHANGELOG.md.
