# Seeding

How pf shares models over BitTorrent, why most of it goes through your own torrent client, and what
that costs. For the flags in one place see [Commands](#commands); for every variable see
[ENV.md](ENV.md).

## Two ways pf seeds

| Mode | Commands | Who uploads | Runs until |
| --- | --- | --- | --- |
| Handoff | `pf seed`, `pf submit`, and the `pf seed` modes below | Your client: Transmission, qBittorrent or spill | You remove the torrent from the client |
| In-process | `pf seed --budget SIZE` (same as `pf smart-seed`) | pf itself (librqbit) | You press Ctrl-C |

`pf download` also uploads to peers while it downloads (unless `PF_NO_UPLOAD` is set), but that stops
when the command exits. It is not seeding.

## The handoff

`pf seed REPO [FOLDER]` prepares a torrent, gives it to your client, and exits. The client does the
seeding from then on.

1. **Look the repo up.** If Pirate Face lists it, pf seeds the listed torrent with whatever files you
   have. If not, pf packages your copy, hashes it into a hybrid (v1 + v2) torrent, checks it against
   Hugging Face, and submits it (the same path as `pf submit`). Gated and private repos are never
   seeded or submitted.
2. **Link, don't copy.** pf links your model files into `~/pirateface-seeds` (`PIRATEFACE_SEEDS`):
   symlinks, or hard links where symlinks need extra rights (Windows). Your files are only read, never
   changed, and pf can clear every link it made.
3. **Write the `.torrent`** with the site's trackers plus your account's keyed seeding tracker, so the
   site can credit your seeding.
4. **Verify linked files.** When you hold some of a listed torrent's files, qBittorrent adds it stopped
   and rechecks it. The links stay only at 100%; anything less removes the torrent and clears the
   links, so a mismatched file is never rewritten through a link.
5. **Hand it over.** pf asks Transmission, qBittorrent and spill at the same time which ones are
   running. When per-file swarms are on, a v2 client (qBittorrent or spill) is tried first. A client
   that already has the torrent is left alone (or rechecked if it was stuck).
6. **No client answered?** pf prints a magnet link and the `.torrent` path to open by hand, and waits
   for Enter where it needs to. With `-y` it stops with an error instead, since nobody is there to open
   it.
7. **Per-file swarms.** `pf seed` also seeds each file of 1 MiB or more that another upload shares, in
   its own v2 swarm (`--no-per-file` turns this off; `pf submit` never adds them).

pf then exits. "Keep it running" in its output means the client.

## Why the handoff

- **Seeding outlives the command:** A torrent client already runs as a background service: it
  restarts with the machine, has a UI, and handles ports, schedules and ratio limits. pf stays a
  command that finishes, not a daemon you have to supervise.
- **v2 swarms:** pf's engine (librqbit) joins hybrid torrents by their v1 infohash only. Per-file swarms
  are v2 only, so they need qBittorrent or spill.
- **One copy on disk:** The client reads the same bytes your other tools use, through links. Nothing is
  duplicated.
- **The client checks the bytes:** Before anything seeds, the client's own recheck compares the files
  against the torrent's piece hashes.
- **Parity:** The Python client splits seeding the same way (`seed/clients/` for the handoff, an
  in-process libtorrent session only for Smart Seeding).

## Tradeoffs

| | Handoff | In-process (Smart Seeding) |
| --- | --- | --- |
| Setup | A client with remote access on (RPC, Web UI or spill socket), credentials in the environment | None beyond pf |
| Keeps seeding after pf exits | Yes | No |
| BitTorrent v2, per-file swarms | Yes, with qBittorrent or spill | No (v1 infohash only; v2-only plan entries are skipped) |
| What gets seeded | Models you choose | Files the site's plan asks for |
| Upload limits, schedules, queue | The client's settings | `--max-up`, `--max-down` |
| Where files live | Your folders, linked from `~/pirateface-seeds` | Only inside the Smart Seeding folder |

Costs of the handoff to know about:

- **Links point at your files:** Moving or deleting a model folder breaks its seeding until you seed it
  again from the new place.
- **Paths are local:** pf gives the client a folder path on this machine. A client on another machine
  (`QBT_URL=http://nas.local:8080`) has to see the files at that same path.
- **Your IP address is visible** to peers, as with any BitTorrent client. pf says so after each handoff.
- **Client differences:** Transmission covers the basics only; see the table below.

## What each client supports

| Feature | Transmission | qBittorrent | spill |
| --- | --- | --- | --- |
| `pf seed`, `pf submit` (new torrent from your files) | yes | yes | yes |
| Seed a listed torrent from files you already have (recheck first) | no | yes | no |
| Seed a listed torrent you have none of (the client downloads it) | yes | yes | yes |
| `--from-cache`, `--comfyui` | no | yes | yes |
| Per-file swarms, `--update-per-file` | no (no v2) | yes | yes |
| `pf seed MAGNET FOLDER` | no | yes | yes |
| `--upgrade` | no | yes | yes |
| `--update-trackers` | yes | yes | yes |
| `pf index --add` | no | yes | yes |

spill runs on Unix only (macOS, Linux). The Python client limits `--from-cache`, `--upgrade`,
per-file swarms and `pf index --add` to qBittorrent.

## Smart Seeding (in-process)

`pf seed --budget 200G` pledges disk space. pf asks the site which individual model files the network
needs most, downloads them into its own folder, and seeds them itself for as long as it runs. This is
the one mode that has to stay in-process: pf rotates files as the site's plan changes, which a client
handed a fixed list of torrents cannot do.

- **Folder:** `PF_CACHE/fleet` (`~/.cache/pirateface/fleet`), or `--dir PATH`. Files are only placed
  there; your other folders are never touched.
- **Plan:** asked about every 45 minutes, plus or minus 25%. pf evicts only files the plan names, and
  only when higher-priority files need the space.
- **Failures:** the first plan fetch must succeed or the command ends. After that, a failed fetch
  backs off from 60 seconds up to 30 minutes. pf keeps every file it holds and deletes nothing.
- **Heartbeat:** pf tells the site what it holds. It beats on start, after every rotation, and every 5
  minutes. The beat carries your account key when one is saved.
- **Limits:** `--max-down` and `--max-up` in decimal MB/s. Fetches use the swarm only, never web seeds.
- **Restart:** pf re-adds the files it already holds before fetching anything new.
- **Stop:** Ctrl-C. Seeding stops with it.

## Commands

```bash
pf seed Qwen/Qwen3-0.6B ~/models/Qwen3-0.6B    # seed a model; submit it first if it is not listed
pf seed Qwen/Qwen3-0.6B                        # same, from the Hugging Face cache (see below)
pf seed --hf-cache                             # every complete model in the Hugging Face cache, asking per model
pf seed --from-cache [--comfyui DIR]           # listed torrents your HF cache, Ollama or ComfyUI files match
pf seed MAGNET|INFOHASH FOLDER                 # a raw torrent from files you have (no submit)
pf seed --update-per-file                      # per-file swarms for models you already seed
pf seed --update-trackers                      # put your seeding tracker on torrents already seeding
pf seed --upgrade REPO | --upgrade --mine      # relist your v1 torrents as hybrid
pf seed --upgrade                              # switch replaced v1 torrents to their replacements
pf submit --repo org/model FOLDER              # package and list a model without per-file swarms
pf seed --budget 200G [--dir P] [--max-up 10]  # Smart Seeding, until Ctrl-C
```

Without a folder, pf uses the Hugging Face cache. A listed model the cache lacks is fetched by your
client; an unlisted one is downloaded first, then submitted.

Common flags: `--hashing-threads N` (or `PF_HASHING_THREADS`) hashes several files at once,
`--revision` names the commit your files came from, and `-y` skips prompts. Submitting needs a Pirate
Face account key (`PIRATEFACE_KEY`, or pf asks once and saves it).

## Environment

| Variable | Effect |
| --- | --- |
| `QBT_URL`, `QBT_USER`, `QBT_PASS` | qBittorrent Web UI and login |
| `TR_HOST`, `TR_AUTH` | Transmission RPC and login |
| `SPILL_SOCKET` | spill control socket |
| `PIRATEFACE_SEEDS` | Where links and `.torrent` files go (default `~/pirateface-seeds`) |
| `PF_CACHE` | Holds Smart Seeding's default folder |
| `PF_HASHING_THREADS` | Files hashed at once while building a torrent |
| `PF_NO_BLOCK_PROOFS` | Submit without block proofs |

Defaults and details are in [ENV.md](ENV.md).
