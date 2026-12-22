# Environment variables

Every environment variable `pf` reads, checked against the Python client
([pirateface_cli](https://github.com/pirateface/pirateface_cli) at `3470e25`). Both clients read the
same names, so they can share a machine, a cache and a key file.

Flags (`PF_NO_*`, `PF_QUIET` and the like) count as set when the value is anything but empty or `0`.
An invalid number (a timeout, a rate, a thread count, `PF_LISTEN`) stops the command with an error
instead of being ignored.

Library callers: `Config::from_env()` reads the variables marked "Config" below. Build a `Config`
yourself to skip the environment. The rest are read where they are used (CLI, account, torrent
clients).

## Pirate Face site and account

| Variable | Default | Effect | Read by |
| --- | --- | --- | --- |
| `PF_API` | `https://pirateface.co` | Site base URL. The account key is only ever sent to this host. A non-`https://` value logs a warning. Web seeds are limited to pirateface.co or this host. | Config |
| `PF_API_BASE` | `PF_API` | Base URL for the trust lookup behind `pf origin`. | `pf origin` |
| `PIRATEFACE_KEY` | key file, else a hidden prompt | Account key (`pfct_...`). Never written to disk from the environment. | account |
| `PF_NO_RESCUE` | off | Do not ask the site to add a repo it does not list. `pf seed` sets it for itself, since it submits the repo anyway. | Config |
| `XDG_CONFIG_HOME` | `~/.config` | Unix: the key file is `$XDG_CONFIG_HOME/pirateface/key` (0600, folder 0700). | account |
| `APPDATA` | `~/.config` | Windows: the key file is `%APPDATA%\pirateface\key`. | account |

## Folders

| Variable | Default | Effect | Read by |
| --- | --- | --- | --- |
| `PF_CACHE` | `~/.cache/pirateface` | pf's own cache: swarm data (`swarm/`), `.torrent` files (`torrents/`), the magnet index (`index/`), and `pf smart-seed`'s folder (`fleet/`, unless `--dir` is given). | Config |
| `PIRATEFACE_SEEDS` | `~/pirateface-seeds` | Links and `.torrent` files that `pf seed` hands to the torrent client. | Config |
| `HF_HUB_CACHE` | `$HF_HOME/hub` | Hugging Face hub cache: where downloads land, what `pf seed --hf-cache`, `--from-cache` and `pf dedupe` read. | Config |
| `HUGGINGFACE_HUB_CACHE` | | Older name for `HF_HUB_CACHE`, used when that is unset. | Config |
| `HF_HOME` | `~/.cache/huggingface` | Root for the hub cache and the token file. | Config |
| `OLLAMA_MODELS` | detected store | Ollama model store for `pf seed --from-cache`. Unset: the first of `/usr/share/ollama/.ollama/models` (Linux only) and `~/.ollama/models` that holds a store, else the first that exists. A leading `~` is expanded. | `seed --from-cache` |

## Hugging Face

| Variable | Default | Effect | Read by |
| --- | --- | --- | --- |
| `HF_ENDPOINT` | `https://huggingface.co` | Hugging Face host for metadata, downloads and `pf work` streams. | Config |
| `HF_TOKEN` | | Token for gated repos you have accepted. Sent only to `HF_ENDPOINT`, dropped on a cross-host redirect. Gated and private repos are still never seeded or submitted. | Config |
| `HUGGING_FACE_HUB_TOKEN` | | Older name for `HF_TOKEN`, used when that is unset. | Config |
| `HF_TOKEN_PATH` | `$HF_HOME/token` | Token file (what `hf auth login` writes), read when neither token variable is set. | Config |

The Python client's own code reads only `HF_TOKEN`, `HF_ENDPOINT`, `HF_HUB_CACHE` and
`HUGGINGFACE_HUB_CACHE`; the `huggingface_hub` library it imports adds `HF_HOME` and the token file.
pf reads all of them itself, the same way `huggingface_hub` resolves them. Other `huggingface_hub`
settings (`HF_HUB_OFFLINE`, `HF_HUB_DISABLE_*`, `HF_XET_*` and so on) are not read.

## Download order and the swarm

| Variable | Default | Effect | Read by |
| --- | --- | --- | --- |
| `PF_HF_FIRST` | off | Hugging Face first, the swarm only when it fails. Same as `pf download --hf-first`. | Config |
| `PF_DISABLE` | off | Skip Pirate Face: plain Hugging Face downloads. Python uses it to turn off its `huggingface_hub` hook, which pf does not have. | Config |
| `PF_NO_SWARM` | off | pf only. No in-process BitTorrent engine; files come from the web seed and Hugging Face. | Config |
| `PF_METADATA_TIMEOUT` | `30` | Seconds a magnet may wait for its file list. | Config |
| `PF_STALL_TIMEOUT` | `60` | Seconds without progress before a file falls back to Hugging Face. pf only: a swarm averaging under 20 KiB/s for this long falls back too. | Config |
| `PF_ONLY_STALL_TIMEOUT` | `600` | The stall limit when only Pirate Face has the repo. | Config |
| `PF_MAX_WORKERS` | `8` | pf only. Files downloaded at once, 1 to 32, when `--max-workers` (or a library request's `concurrency`) is not given. More helps many small files on a slow round trip. | Config |
| `PF_NO_FSYNC` | off | pf only. Skip the fsync before a downloaded file is moved into the cache. Little to gain on macOS, where pf groups these flushes (about 20% for 500 small files); not measured on Linux or Windows, where each file waits for its own. Every byte is still hashed and checked first; the cost is that after a power cut or crash a cached file can have the right name and size but wrong bytes. Python never fsyncs. See README "Speed settings". | Config |
| `PF_CONNECTIONS` | `1` | pf only. HTTP connections per file for Hugging Face and web-seed downloads of 64 MiB or more, 1 to 8. Each fetches 32 MiB byte ranges; the file is still hashed and checked before it is placed. Helps when one connection is capped below your link. A partial file from an earlier single-connection run still resumes over one connection; a failed multi-connection download starts over. | Config |

## Sharing and network

| Variable | Default | Effect | Read by |
| --- | --- | --- | --- |
| `PF_NO_UPLOAD` | off | Share nothing while downloading. Same as `--no-upload`. Cannot be combined with `PF_MAX_UPLOAD_RATE`. | Config |
| `PF_MAX_UPLOAD_RATE` | unlimited | Upload cap in decimal MB/s (`5` = 5 MB/s), 1 byte/s to 2147 MB/s. Same rules as `--max-upload-rate`. | Config |
| `PF_NO_DHT` | off | No DHT: peers come from trackers and web seeds only. Same as `--no-dht`. `pf keep` asks no node and reports `not stored` each round; without `--once` it keeps looping. | Config |
| `PF_LISTEN` | `[::]:0` | Where the swarm listens, in libtorrent's `ip:port[,ip:port...]` form. Wins over `PF_NO_INCOMING`. See below. | Config |
| `PF_NO_INCOMING` | off | Listen on loopback only (`127.0.0.1:0`), so no peer can connect in. Also turns the swarm's DHT off. | Config |

The `--max-download-rate` flag has no environment variable, in either client.

`PF_LISTEN` differs from Python in one way: libtorrent listens on every address in the list, and
librqbit binds one. pf takes the first entry with a non-zero port (else the first entry). An
unspecified address (`0.0.0.0` or `[::]`) becomes `[::]`, which listens on both IPv4 and IPv6, so the
libtorrent default `0.0.0.0:0,[::]:0` behaves the same. Interface names (`eth0:6881`) are refused.

libtorrent runs the DHT on its listen sockets, so a loopback listener leaves Python with no working
DHT. librqbit's DHT has a socket of its own on every interface, so pf turns the DHT off whenever the
listen address is loopback (from `PF_NO_INCOMING` or from `PF_LISTEN`). With any other specific
address in `PF_LISTEN`, the DHT still binds every interface.

Local service discovery (LAN multicast of infohashes) is always off, as in Python. UPnP port mapping
is off.

## Seeding and submitting

| Variable | Default | Effect | Read by |
| --- | --- | --- | --- |
| `PF_HASHING_THREADS` | `1` | Files hashed at once while building a torrent, 1 to 256. `--hashing-threads` wins. | `seed`, `submit` |
| `PF_NO_BLOCK_PROOFS` | off | `pf work`, `submit` and `seed` submit without proofs of random 16 KiB blocks. | `seed`, `submit`, `work` |
| `QBT_URL` | `http://localhost:8080` | qBittorrent Web UI. | clients |
| `QBT_USER`, `QBT_PASS` | | qBittorrent login. Without `QBT_USER`, pf does not log in (for a UI with local auth off). | clients |
| `TR_HOST` | `localhost:9091` | Transmission RPC host, or a full URL. `/transmission/rpc` is added unless the value ends in `/rpc`. | clients |
| `TR_AUTH` | | Transmission login as `user:pass`. | clients |
| `SPILL_SOCKET` | platform socket | spill control socket. Default: `~/Library/Application Support/spill/spill.sock` on macOS, else `$XDG_RUNTIME_DIR/spill.sock`, else `~/.local/state/spill/spill.sock`. Needs spill 0.8.4 or later. | clients |
| `XDG_RUNTIME_DIR` | | Used only for the spill default above. | clients |

## Output

| Variable | Default | Effect | Read by |
| --- | --- | --- | --- |
| `PF_QUIET` | off | No progress output. Same as `pf download -q`. | Config |
| `PF_DEBUG` | off | Debug logs from pf and info logs from the engine, on stderr. | CLI |
| `PF_LOG` | | pf only. A `tracing` filter (`pirateface=trace,librqbit=debug`) that replaces the `PF_DEBUG` choice. | CLI |
| `NO_COLOR` | | Set to any value: no ANSI styling, and progress bars in plain ASCII. | CLI |
| `TERM` | | `dumb`: no ANSI styling, and progress bars in plain ASCII. | CLI |
| `CLICOLOR` | | pf only. `0`: no ANSI styling, and progress bars in plain ASCII (also `pf keep`'s output). Exactly `0`, as the terminal library behind the bars reads it. | CLI |
| `WT_SESSION` | | Windows only: ANSI styling and block-character bars only inside Windows Terminal, which sets it. The classic console prints escapes as text, so pf draws plain ASCII bars there. | CLI |
| `PF_NO_STAR_HINT` | | Accepted, no effect. Python prints a one-time "star the repo" line, and pf prints none. | none |

## Only in pf

`PF_NO_SWARM`, `PF_LOG`, `CLICOLOR`, `HUGGING_FACE_HUB_TOKEN`, `HF_TOKEN_PATH` and `HF_HOME` (read directly
instead of through `huggingface_hub`).
