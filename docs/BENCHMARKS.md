# Benchmarks

Every speed number this crate claims, what produced it, and why the code looks the way it does.
All benchmarks are offline: local files, loopback servers and mock DHT nodes. Nothing here reaches the
site, Hugging Face or a real torrent client.

## Results at a glance

Wall-clock medians of 3 runs (pf vs Python) or criterion medians (pf before vs after). "pf" is this
crate; "Python" is the upstream client, [pirateface_cli](https://github.com/pirateface/pirateface_cli).

| Date | Benchmark | Compared | Commit and version | Before / other | After / pf | Result |
| --- | --- | --- | --- | ---: | ---: | ---: |
| 2026-12-15 | 200 x 256 KiB download, 20 ms RTT, 40 MB/s per connection | Python vs pf defaults | Python `3470e25` (0.3.0) / pf `013af40`+group flush (0.3.0) | 1.67 s | 0.73 s | 2.3x |
| 2026-12-15 | same, pf `PF_NO_FSYNC=1 PF_MAX_WORKERS=32` | Python vs pf | same | 1.67 s | 0.24 s | 7.0x |
| 2026-12-15 | 500 x 64 KiB download, loopback | Python vs pf defaults (fsync on) | same | 0.66 s | 0.26 s | 2.5x |
| 2026-12-15 | same, pf `PF_NO_FSYNC=1 PF_MAX_WORKERS=32` | Python vs pf | same | 0.66 s | 0.17 s | 3.9x |
| 2026-12-15 | 1 x 512 MiB download, 20 ms RTT, 40 MB/s per connection | Python vs pf defaults | same | 13.71 s | 13.52 s | 1.0x |
| 2026-12-15 | same, pf `PF_CONNECTIONS=8` | Python vs pf | same | 13.71 s | 2.00 s | 6.9x |
| 2026-12-15 | 1 x 1 GiB download, loopback | Python vs pf defaults | same | 0.60 s | 0.55 s | 1.1x |
| 2026-12-15 | 50 x 256 KiB + 1 x 256 MiB, 20 ms RTT, 40 MB/s per connection | Python vs pf defaults | same | 6.96 s | 6.80 s | 1.0x |
| 2026-12-15 | same, pf `PF_CONNECTIONS=8` | Python vs pf | same | 6.96 s | 1.14 s | 6.1x |
| 2026-12-15 | Hybrid torrent build, 1 x 1 GiB, with sha256 | Python vs pf | same | 1.09 s | 0.43 s | 2.5x |
| 2026-12-15 | Hybrid torrent build, 16 x 64 MiB, 4 threads, with sha256 | Python vs pf | same | 0.77 s | 0.12 s | 6.4x |
| 2026-12-14 | `build_from` 1 x 256 MiB, 1 thread | pf before vs after | `612f10a` (0.3.0) vs `612f10a`+changes | 800 MiB/s | 2.29 GiB/s | 2.9x |
| 2026-12-14 | `build_from` 16 x 16 MiB, 4 threads | pf before vs after | same | 2.98 GiB/s | 6.93 GiB/s | 2.3x |
| 2026-12-14 | Download then verify, 256 MiB | pf before vs after | same | 0.91 GiB/s | 1.53 GiB/s | 1.7x |
| 2026-12-14 | Index lookup, one repo in 100k lines | pf before vs after | same | 98 ms | 12.3 ms | 8x |
| 2026-12-14 | Trust index load, 200k rows | pf before vs after | same | 154 ms | 71 ms | 2.2x |
| 2026-12-14 | Dedupe scan, hardlinked cache | pf before vs after | same | 235 ms | 53.5 ms | 4.4x |
| 2026-12-14 | DHT put, one node never acknowledges (bench timeouts) | pf before vs after | same | 5.00 s | 0.31 s | 16x |
| 2026-12-14 | 500 x 64 KiB download, loopback, pf defaults (fsync on), macOS | pf before vs after | `013af40` (0.3.0) vs `013af40`+group flush | 1.71 s | 0.26 s | 6.6x |
| 2026-12-14 | 200 x 256 KiB download, 20 ms RTT, pf defaults (fsync on), macOS | pf before vs after | same | 1.35 s | 0.74 s | 1.8x |

Notes on the columns:

- `612f10a`+changes is the uncommitted change set this document describes, on top of `612f10a` (crate
  version 0.3.0). Replace it with the commit id once it is committed.
- Python `3470e25` is 0.3.0. The README's parity target, `9c5c4e1` (0.3.2), changes only its version
  number in the files these benchmarks run (`seed/hybrid.py`, `cli.py`, `huggingface/`, `uv.lock`), so
  the numbers stand for it too.
- `013af40`+group flush is the group flush described below (`src/util/durable.rs`), uncommitted, on
  top of `013af40`. Every Python vs pf row is from one run of `scripts/bench-vs-python.sh all 3` on
  that tree (2026-12-15). The script does not time `PF_NO_FSYNC`; those columns were timed right after
  with the same binary and a copy of its download step.
- Before the group flush, pf at defaults took 1.28 s on small-wan and 1.94 s on small-local (run of
  2026-12-14), and lost small-local to Python (0.71 s).
- Machine: Apple M4 Max (14 cores), 36 GiB, APFS on SSD, macOS 27.2, rustc 1.100.1, release builds.
  Python 3.12.11, huggingface_hub 2.2.0, hf_xet 1.7.0, libtorrent 2.1.1. Absolute numbers will differ
  on other machines; compare ratios.

## How to rerun

| What | Command | Output |
| --- | --- | --- |
| Library micro-benchmarks | `cargo bench --bench hashing` (also `parsing`, `io`, `latency`) | `target/criterion/` |
| Save, then compare a baseline | `cargo bench --bench io -- --save-baseline base`, later `-- --baseline base` | change per bench |
| pf vs the Python client | `UPSTREAM_PY=<venv>/bin/python scripts/bench-vs-python.sh [download\|hash\|all] [runs]` | `target/bench-vs-python/<stamp>/{download,hash}.tsv` |

To get `UPSTREAM_PY`: clone pirateface_cli, check out the commit you want, run
`UV_PROJECT_ENVIRONMENT=<venv> uv sync --frozen --no-dev`, then use `<venv>/bin/python`.

### Scripts and tools

| File | What it does |
| --- | --- |
| `benches/hashing.rs` | Raw sha256/sha1; `hash_file` on 256 MiB (4 and 32 MiB pieces, with and without sha256); `build_from` 1 x 256 MiB and 16 x 16 MiB at 1 and 4 threads; `sha256_file` |
| `benches/io.rs` | A loopback HTTP server streaming 256 MiB in 16 KiB writes: `fetch_to`, fetch then `verify_file`, `fetch_hashed`; local `verify_file` and `copy_with` + sha256 |
| `benches/parsing.rs` | `TorrentMeta::parse` on the real fixture and a 5,000-file torrent; bencode decode, `info_span`, encode; index lookup and full parse over 100k shard lines; trust index of 200k rows; dedupe scan (Unix) |
| `benches/latency.rs` | DHT `get_peers` with half the nodes silent; DHT put with nodes that never acknowledge (`tests/dht_node` mock, behaviour `DropPut`) |
| `benches/common/mod.rs` | Seeded test bytes and files shared by the benches (a folder, so criterion does not run it as a bench) |
| `examples/fake_hf.rs` | A local Hugging Face for timing: model info, `/tree` listing, HEAD and GET with Range on `resolve/`. `--rtt-ms` waits before every response, `--conn-mbps` paces each connection (a CDN-style per-flow cap), keep-alive kept. `FAKE_HF_LOG=1` logs each request |
| `examples/hash_folder.rs` | Times `hybrid::build` on a folder and prints both infohashes, for checking against Python |
| `scripts/bench-vs-python.sh` | Builds the above, runs both clients on the five download workloads (pf also with `PF_MAX_WORKERS=16/32` and `PF_CONNECTIONS=4/8`), then the hashing comparison. Clients run under `env -i` with temp caches, `PF_DISABLE=1`, `HF_HUB_DISABLE_XET=1`, and dead ports for the site and torrent clients |

## Download workloads in full

`wan` = 20 ms before every response and 40 MB/s per connection; `local` = raw loopback.

| Workload | Python | pf | `PF_MAX_WORKERS=16` | `=32` | `PF_CONNECTIONS=4` | `=8` | `PF_NO_FSYNC=1` | `PF_NO_FSYNC=1 PF_MAX_WORKERS=32` |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| small-wan: 200 x 256 KiB | 1.67 s | 0.73 s | 0.41 s | 0.25 s | 0.75 s | 0.73 s | 0.77 s | **0.24 s** |
| small-local: 500 x 64 KiB | 0.66 s | 0.26 s | 0.24 s | 0.23 s | 0.27 s | 0.27 s | 0.21 s | **0.17 s** |
| big-wan: 1 x 512 MiB | 13.71 s | 13.52 s | 13.52 s | 13.50 s | 3.62 s | **2.00 s** | | |
| big-local: 1 x 1 GiB | 0.60 s | 0.55 s | 0.52 s | **0.51 s** | 0.72 s | 0.96 s | | |
| mixed-wan: 50 x 256 KiB + 256 MiB | 6.96 s | 6.80 s | 6.80 s | 6.80 s | 1.93 s | **1.14 s** | | |

Before the group flush the pf columns of the two small rows read 1.28, 0.97, 0.65, 1.27, 1.32, 0.76,
0.24 s and 1.94, 1.57, 1.21, 1.88, 1.40, 0.22, 0.16 s (run of 2026-12-14). The big rows did not move.

HTTP requests per run (from `FAKE_HF_LOG`): small-wan 402 (Python) vs 201 (pf); big-wan 4 vs 2, or 17
with `PF_CONNECTIONS` (16 ranges of 32 MiB plus the model info).

## Hashing workloads in full

The same folders through Python's `hybrid.build` and pf's `hybrid::build`. Every run printed the same v1
and v2 infohashes from both clients (1 GiB folder, random bytes each run: `c0e1fabfddb0...` / `8fd94263923a...`).

| Folder | Threads | sha256 too | Python | pf | pf faster |
| --- | ---: | --- | ---: | ---: | ---: |
| 1 x 1 GiB | 1 | no | 0.77 s | 0.40 s | 1.9x |
| 1 x 1 GiB | 1 | yes | 1.09 s | 0.43 s | 2.5x |
| 1 x 1 GiB | 4 | no | 0.77 s | 0.40 s | 1.9x |
| 1 x 1 GiB | 4 | yes | 1.08 s | 0.43 s | 2.5x |
| 16 x 64 MiB | 1 | no | 0.77 s | 0.40 s | 1.9x |
| 16 x 64 MiB | 1 | yes | 1.08 s | 0.43 s | 2.5x |
| 16 x 64 MiB | 4 | no | 0.67 s | 0.11 s | 6.1x |
| 16 x 64 MiB | 4 | yes | 0.77 s | 0.12 s | 6.4x |

## Library micro-benchmarks in full

Before = `612f10a` (0.3.0), after = `612f10a`+changes. Criterion, 10 to 100 samples.

| Bench | Before | After | Change |
| --- | ---: | ---: | ---: |
| `hash_file` 256 MiB, 4 MiB pieces, with sha256 | 875 MiB/s | 2.28 GiB/s | 2.6x |
| `hash_file` 256 MiB, without sha256 | 1.29 GiB/s | 2.28 GiB/s | 1.8x |
| `build_from` 1 x 256 MiB, 1 thread | 800 MiB/s | 2.29 GiB/s | 2.9x |
| `build_from` 1 x 256 MiB, 4 threads | 822 MiB/s | 2.27 GiB/s | 2.8x |
| `build_from` 16 x 16 MiB, 1 thread | 820 MiB/s | 2.18 GiB/s | 2.7x |
| `build_from` 16 x 16 MiB, 4 threads | 2.98 GiB/s | 6.93 GiB/s | 2.3x |
| raw sha256 / sha1 (ceiling, unchanged) | 2.43 / 2.69 GiB/s | same | |
| `fetch_to` 256 MiB | 1.30 GiB/s | 1.54 to 1.61 GiB/s | 1.2x |
| fetch then verify, 256 MiB | 0.91 GiB/s | 1.53 GiB/s (`fetch_hashed`) | 1.7x |
| index `lookup_one_of_100k` | 98 ms | 12.3 ms | 8x |
| index `parse_all_100k` | 209 ms | 194 ms | 1.1x |
| `trust_index` 200k rows | 154 ms | 71 ms | 2.2x |
| dedupe scan, 8 blobs x 6 links + a copy | 235 ms | 53.5 ms | 4.4x |
| DHT put, one node never acknowledges | 5.00 s | 0.31 s | 16x |
| DHT `get_peers`, half the nodes silent | 1.21 s | 1.21 s | none |
| `TorrentMeta::parse`, real fixture | 41 us | 41 us | none |

Loopback I/O benches vary about 10% run to run. The DHT benches use a 300 ms query timeout and a 5 s
put timeout; with the real 3 s and 60 s, a silent node now costs 3 s instead of 60 s.

## Findings and reasoning

1. **Many small files are bound by round trips, then by the drive.** With latency, time goes to
   waiting on responses, so more files at once (`PF_MAX_WORKERS`) is what helps; with no latency, the
   fsync per file dominated (2.0 s of fsync vs 0.2 s of everything else for 500 files). Python was
   faster than default pf only in that second case, and only because it never fsyncs.
   On macOS that fsync is a full drive flush (`F_FULLFSYNC`, the only flush Rust's std has there):
   about 4 ms each, and flushes made at once do not share one (500 files: 2.3 to 2.6 s on 1 thread,
   1.4 to 1.5 s on 128). A plain fsync(2) per file and then one full flush for all of them takes 0.05 s and stores the
   same bytes, so pf now does that (group flush): 0.26 s with fsync on, against 0.21 s without.
2. **pf sends half the requests per file.** huggingface_hub sends a HEAD for each file's metadata
   before the GET; pf already has sizes and hashes from the model info call. That alone is most of the
   1.3x pf had on small-wan at equal worker counts before the group flush (2.3x with it).
3. **Splitting a file only helps when one connection is capped.** On the 40 MB/s per-connection link,
   8 connections are 6.8x faster; on loopback they are 1.7x slower (more requests, writes out of order,
   and a read-back for hashing). So `PF_CONNECTIONS` is off by default and documented as "when one
   connection is capped below your link".
4. **Hashing was bound by one thread, not by SHA.** Raw sha256 runs at 2.4 GiB/s here, but hashing a
   file computed SHA-1 pieces, SHA-256 leaves and the whole-file SHA-256 one after another, so it got
   about a third of that. Running the three on their own threads brings one file to the speed of raw
   sha256. Python hashes them in sequence too, which is why pf is 1.9x to 2.5x faster even at 1 thread.
5. **Checking a download used to read it twice.** Hashing while the bytes arrive (and buffering writes
   in 4 MiB) removes the second read: 1.7x on a fast link.
6. **Offline lookups parsed everything to find one thing.** The index lookup parsed every URL; the
   trust index built a full JSON value per row. Skipping lines that cannot match, and reading only the
   `sha256` field, gave 8x and 2.2x. Dedupe hashed every hardlink of a blob separately; it now hashes
   each inode once.
7. **One silent DHT node held a publish for the whole put timeout.** The put now waits at most one
   query timeout after sending.
8. **Not measured offline:** Xet. On the real Hub, huggingface_hub fetches Xet-backed files with hf_xet
   (parallel chunk downloads); pf downloads every file through its resolve URL. For a large Xet-backed
   file on a fast link, Python may beat pf at `PF_CONNECTIONS=1`. The swarm (BitTorrent) path is not
   compared either: it depends on live peers.

## Design decisions and the files involved

### Hashing a torrent: `src/torrent/hybrid/hash.rs`

- Reads in 4 MiB batches (`BATCH`). For each batch, v1 piece hashes (SHA-1), v2 16 KiB leaf hashes
  (SHA-256) and the whole-file SHA-256 each run on a scoped thread, while the main thread reads the next
  batch. Batches under 256 KiB (`PARALLEL_MIN`) run inline: thread start-up would cost more.
- The output is byte-identical to hashing block by block; `hash_tests.rs` checks that against a plain
  reference, including readers that return odd-sized reads.
- With a `pf work` checkpoint callback, there is no read-ahead and a batch never crosses a piece edge.
  A checkpoint saves the stream's resumable SHA-256 state at the piece edge, so the stream must not be
  past it. The first version did read ahead and the `work_build` tests caught it; the test
  `on_piece_never_sees_the_stream_ahead` now fails if read-ahead comes back.

### Downloading one file: `src/hf/fetch.rs`, `src/hf/ranged.rs`, `src/download/http.rs`, `src/download/file.rs`

- `fetch_hashed` streams to the temp file through a 4 MiB buffer and sends about 1 MiB at a time to a
  hashing thread over a bounded channel (8 batches), so hashing never holds up the network and memory
  stays bounded. A resumed download hashes the part already on disk first; a file already complete on
  disk is hashed from disk, never trusted.
- `fetch_ranged` (only with `PF_CONNECTIONS` > 1, a known size of 64 MiB or more, and no partial file to
  resume) fetches 32 MiB ranges at once and writes each at its offset. A hashing thread reads finished
  ranges back in file order while later ones download, so the digest covers exactly what is on disk.
  Each response must be 206 with the exact `Content-Range` asked for and no extra bytes. A 200 means the
  server ignores ranges: pf falls back to one stream. Any other failure deletes the temp file, because
  a file with holes must never be resumed as if it were a prefix. Each range gets 2 attempts.
- `Downloader::fetch` in `download/http.rs` picks between the two. `verified` (in `download/file.rs`) compares the digest with
  Hugging Face's sha256 (or git blob id) and deletes the file on a mismatch: the "every byte is hashed
  before it is placed" rule is unchanged by all of the above.
- `PF_NO_FSYNC` passes `fsync: false` down to both. The check above still runs; only the wait for the
  drive before the rename is skipped. Reasoning and the risk are in the README's "Speed settings".

### Storing a download before it is placed: `src/util/durable.rs`, `src/download/file.rs`

- The order is unchanged: download, hash check, wait for the drive, rename into place.
- On Apple systems each checked file gets a plain fsync(2) (`rustix::fs::fsync`; std has none there),
  which hands its bytes to the drive, and then waits for a full flush (`sync_all`) that began after
  that. A drive empties its whole write cache at once, so one full flush covers every file handed over
  before it began. git's `core.fsyncMethod=batch` works the same way. Flushes are grouped per device
  (`st_dev`), so a file on another drive never rides on this one's flush.
- A caller never returns on the strength of a flush that was already running when it arrived, and a
  failed flush covers nobody: the tests in `src/util/durable_tests.rs` check both.
- A full flush waits 5 ms before it begins (`LINGER`). While one runs, file creates and renames on the
  volume stall, so fewer and fuller flushes are faster: 0.42 s with no wait, 0.27 s with 5 ms, 0.38 s
  with 20 ms (500 files).
- A file waiting for the drive gives its download slot away first (Apple only), so up to 64 files
  (`SETTLING`) wait while `PF_MAX_WORKERS` others download.
- Linux and Windows are unchanged: one `sync_all` per file, holding its download slot. Not measured
  there.

### Settings: `src/config.rs`, `src/download/mod.rs`, `src/cli/download.rs`

- `PF_CONNECTIONS` (1 to 8, default 1), `PF_MAX_WORKERS` (1 to 32, default 8) and `PF_NO_FSYNC` are read
  once into `Config`. Out-of-range values are errors that name the variable, not silent defaults.
- `--max-workers` now defaults to `PF_MAX_WORKERS`; a library `Request` with `concurrency: 0` does too,
  so the bindings pick it up without changes.
- All three default to the previous behaviour, so nothing changes unless someone opts in.

### Offline lookups

- `src/index/shards.rs`: `ws_mentions` skips a line only when its web seed cannot contain the repo's
  name, after percent-decoding and the URL parser's tab and newline removal. Anything ambiguous goes
  through the full parse; `tests/index_shards.rs` checks lookup finds everything parse finds.
- `src/origin/probe.rs`: reads only `sha256` from each trust-index row through the same serde_json
  path as a full parse, so bad lines are refused with the same error text (test `agrees_with_json`).
- `src/index/mirror.rs`: copy and hash in one pass on a blocking thread.
- `src/dedupe/compare.rs`: digests are memoized by (device, inode, size, mtime); only successes are kept.

### Network waits

- `src/dht/put.rs`: after sending puts, wait at most one query timeout for acknowledgements.
- `src/clients/mod.rs`: Transmission, qBittorrent and spill are probed at once (`tokio::join!`).
  Not timed: it needs a client that hangs.

### Tests added with this work

`tests/fetch_hashed.rs`, `tests/fetch_ranged.rs` (honest ranges, a server without ranges, a wrong
range, a corrupted range), `tests/download_mock.rs` (`no_fsync_still_checks_every_byte`),
`tests/index_shards.rs` (prefilter), `tests/dht_mock.rs` (silent put), `src/origin/probe.rs` and
`src/torrent/hybrid/hash_tests.rs` (unit), `src/config/tests.rs` (the three variables), and
`src/util/durable_tests.rs` (group flush).

## Tried and dropped

| Change | Result |
| --- | --- |
| DHT lookup width (ALPHA) 4 to 8 | No change on `get_peers` with silent nodes; reverted |
| Index by path for `TorrentMeta::file` | About 4 us per lookup at 5,000 files; would add a field to a public struct |
| Read-ahead while `pf work` checkpoints | Wrong saved state; read-ahead is off when checkpoints are on |
| Range requests by default | Slower on an uncapped link (big-local); opt-in `PF_CONNECTIONS` instead |
| Drop the download fsync by default | 9x faster for many tiny files, but less crash safe; opt-in `PF_NO_FSYNC` instead (the group flush later closed most of that gap on macOS) |
| Give the download slot away before the fsync, with one full flush per file still | Slower on macOS: 2.3 s vs 1.75 s for 500 files. More full flushes at once only queue at the drive |
| Full flushes on more threads (8, 32, 128) | 1.4 to 2.0 s for 500 files at any count: they do not share a flush |

## Ideas not yet measured

- Group flush on Linux and Windows. A plain fsync there already groups in the filesystem's journal,
  so the gain may be small; giving the download slot away first is the part to measure.
- Several connections by default for a large file on a capped link (big-wan and mixed-wan only tie
  Python at defaults; `PF_CONNECTIONS=8` is 6x faster). Needs: start on one stream and add ranges only
  when it is slow, keep a resumable prefix on cancel instead of deleting the partial file, and the
  CDN link reuse below.
- Reuse the CDN link for later ranges (as `pf work` does) instead of resolving each 32 MiB range.
- Plan `pf seed --hf-cache` repos and the per-file adder's site calls concurrently (needs a rate-limit
  decision with the site).
- DHT lookups for several torrents at once on a `pf smart-seed` restart.
