# The magnet index

Pirate Face publishes a weekly torrent of every listed model's magnet. pf keeps a copy of it, so a
listed model can still come from the swarm while pirateface.co is down. This page covers the commands,
how a sync works, when downloads use the copy, and the rules that keep an untrusted shard from doing
harm.

Not to be confused with:

- `pf origin --index FILE`: an offline `trust-index.jsonl.gz` that says where files came from.
- `pf find-model FILE`: asks the site which listed models hold a file.

## Commands

```bash
pf index                   # what the cached copy holds, and whether the site has a newer build
pf index --sync            # mirror the newest build now (cron it weekly to stay fresh)
pf index --add [-y]        # add every magnet in the index to qBittorrent or spill
pf seed --update-trackers  # also moves clients that seed an index build to the newest one
```

`pf index` prints one row per fact:

| Row | Meaning |
| --- | --- |
| `build` | Date of the newest shard on disk |
| `models` | Models the copy lists, after removals |
| `in` | The shards folder |
| `next` | What to run: `pf index --sync` when the copy is empty or the site has a newer build |
| `mirrored` | When the last sync finished |

It exits 1 when there is no copy yet, when the copy cannot be read, or when a removals list is
unreadable (see [Trust rules](#trust-rules)). `--sync` and `--add` cannot be combined. Both need the
BitTorrent engine (the default `torrent` feature).

## What an index build is

| | |
| --- | --- |
| Repo id | `pirateface/magnet-index` |
| Torrent name | `magnet-index` |
| Files | `LICENSE`, `shards/YYYY-MM-DD.txt` (one magnet per line), and from the first build that drops something, `shards/removed-YYYY-MM-DD.txt` (one v1 infohash per line) |

Each week is a new torrent with a new infohash. A build holds every earlier shard byte for byte, so
whoever has last week's build already has most of this week's.

## How a sync works

1. **Pick the build:** the one the site lists now. If the site does not answer, the magnet from the
   last sync. With neither, the 2026-11-09 build that ships inside pf.
2. **Get its file list:** from the `.torrent` cached under `PF_CACHE/torrents/` by v1 infohash, else
   from peers (then cached, so the next outage needs no peers for it). A torrent whose hash does not
   match the magnet is refused.
3. **Fetch shards** over the in-process swarm into `PF_CACHE/index/shards/`. A shard whose size and
   recorded sha256 match is skipped. A removals file is fetched before the shard of the same date, so
   a half-finished sync never lists what that build dropped.
4. **Prune** shard files the build no longer lists, so a model only they named stops resolving.
5. **Record** the build, magnet, shard names, their sha256s and the time in
   `PF_CACHE/index/state.json`.

A sync downloads shards but never seeds them: pf exits when it is done. Run it weekly, for example from
cron:

```bash
0 4 * * 1  pf index --sync
```

## When downloads use the copy

Only when pirateface.co cannot be reached. Nothing changes while the site answers.

- **The site is down, Hugging Face is up:** Hugging Face gives the file list and fingerprints. The
  copy gives the swarm to join, and pf notes "using the cached index".
- **Both are down:** The copy stands in for the listing: the file list comes from the torrent, the
  commit from the magnet's web seed path. A repo whose entry names no commit is not served.
- **The repo is not in the copy**, or the copy lost a removals list: no stand-in. The download falls
  back as it would without an index.

With no Hugging Face fingerprints, pf relies on the infohash: it commits to every piece, and the engine
counts a piece only once its hash matches.

## Trust rules

A shard arrives from the network, then decides where the engine connects. So every line is validated,
and only validated parts are kept.

- **The repo id comes from the web seed:** The line needs exactly one `ws=`, of the form
  `/api/ws/OWNER/NAME[/COMMIT]`, on `https://pirateface.co` (port 443) or the `PF_API` host (https, or
  http on loopback only). A second `ws=`, user info in the URL, another host or another path drops the
  line.
- **The magnet is rebuilt:** the v1 hash, a well-formed v2 hash if present, the one web seed and the
  site's own trackers. A shard's trackers are never used, since they would learn your IP address and
  what you fetch.
- **Order:** builds apply oldest first. Within a shard the last line for a repo wins. Each date's
  removals apply right after its shard, so a model dropped and re-added later stays listed.
- **An unreadable removals list** makes the whole copy answer nothing until a sync replaces it. Showing
  a model the site removed would be worse than showing none.
- **An unreadable shard** costs only that build's additions.
- **Size cap:** a shard over 256 MiB is not read.

## Seeding the index

pf's own copy in `PF_CACHE/index/` is never seeded by pf. Two commands seed the index through your
torrent client (see [SEEDING.md](SEEDING.md) for why seeding goes through a client).

**`pf index --add`** mirrors the whole catalogue:

1. Needs your account's keyed seeding tracker (so the site credits your seeding) and a v2 client:
   qBittorrent or spill. Both are checked before any work.
2. Syncs the copy, then lists the magnets your client does not have yet.
3. Asks you to type `yes`, because every model downloads in full. `-y` skips the question.
4. Adds the magnets 100 at a time, each with your tracker. Ones the client already had keep their
   trackers; `pf seed --update-trackers` adds yours to those.

It exits 1 when you decline or when the copy is unusable.

**`pf seed --update-trackers`** keeps index seeders current. For each running client that already
seeds an index build (same name, Pirate Face trackers, only index files), pf adds the newest build into
the same folder. The client finds the shards it already has and downloads only the new ones. On
qBittorrent pf force-starts it, so a full queue does not leave it waiting. Older builds stay and keep
seeding. A client that has the newest build is left alone.

## Files

| Path | What |
| --- | --- |
| `PF_CACHE/index/shards/*.txt` | Mirrored shards and removals lists |
| `PF_CACHE/index/state.json` | Last sync: build date, magnet, shard names, sha256 per shard, time |
| `PF_CACHE/torrents/<v1>.torrent` | Cached file list of each index build |

`PF_CACHE` defaults to `~/.cache/pirateface`.

## Environment

| Variable | Effect on the index |
| --- | --- |
| `PF_CACHE` | Where the copy lives |
| `PF_API` | Which site lists the current build; its host is also allowed as a web seed |
| `PF_METADATA_TIMEOUT` | How long a build's file list may take to arrive from peers |
| `PF_STALL_TIMEOUT` | How long a shard fetch may go without progress |
| `PF_NO_DHT`, `PF_LISTEN`, `PF_NO_INCOMING` | How the swarm finds and reaches peers during a sync |
| `PF_DISABLE` | Skips Pirate Face entirely, the copy included |

See [ENV.md](ENV.md) for defaults.

## Compared with the Python client

Same design and the same files: `index/mirror.py` syncs, `index/seeding.py` moves index seeders to the
newest build, `index/add.py` is `--add`. Python's `--add` works with qBittorrent only; pf also accepts
spill.
