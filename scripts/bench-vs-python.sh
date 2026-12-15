#!/usr/bin/env bash
# Time pf and the upstream Python client on the same local workloads (docs/BENCHMARKS.md).
# Offline: downloads come from examples/fake_hf on 127.0.0.1; nothing reaches the site or Hugging Face.
#
#   UPSTREAM_PY=/path/to/venv/bin/python scripts/bench-vs-python.sh [download|hash|all] [runs]
#
# UPSTREAM_PY is a Python with the upstream client installed (`uv sync --frozen --no-dev` in a
# checkout of pirateface_cli). Results go to target/bench-vs-python/<stamp>/{download,hash}.tsv.
set -euo pipefail
WHAT=${1:-all}
RUNS=${2:-3}
ROOT=$(cd "$(dirname "$0")/.." && pwd)
PY=${UPSTREAM_PY:?set UPSTREAM_PY to the upstream client venv python}
OUT="$ROOT/target/bench-vs-python/$(date +%Y%m%d-%H%M%S)"
PORT=${PORT:-8765}
mkdir -p "$OUT"
cargo build --release --quiet --manifest-path "$ROOT/Cargo.toml" --bin pf --example fake_hf --example hash_folder
PF="$ROOT/target/release/pf"

now() { python3 -c 'import time; print(time.time())'; }

# One scenario: server args after the label; RS_ENV adds pf settings, SKIP_PY skips Python.
download() {
  local label=$1; shift
  local s; s=$(mktemp -d)
  FAKE_HF_LOG=1 "$ROOT/target/release/examples/fake_hf" "$@" --port "$PORT" >"$s/srv" 2>"$s/req" &
  local srv=$!
  for _ in $(seq 50); do grep -q ready "$s/srv" && break; sleep 0.1; done
  local base=(HOME="$s" PATH=/usr/bin:/bin XDG_CONFIG_HOME="$s/cfg" PF_API=http://127.0.0.1:9
    HF_ENDPOINT="http://127.0.0.1:$PORT" PF_DISABLE=1 PF_QUIET=1 PF_CACHE="$s/pfc"
    HF_HUB_DISABLE_TELEMETRY=1 HF_HUB_DISABLE_XET=1 HF_HUB_DISABLE_PROGRESS_BARS=1
    QBT_URL=http://127.0.0.1:9 TR_HOST=127.0.0.1:9)
  local extra=(); read -r -a extra <<<"${RS_ENV:-}"
  local who t0 t1 files reqs
  for _ in $(seq "$RUNS"); do
    for who in rust python; do
      [ "$who" = python ] && [ -n "${SKIP_PY:-}" ] && continue
      rm -rf "$s/cache"; : >"$s/req"
      t0=$(now)
      if [ "$who" = rust ]; then
        env -i "${base[@]}" HF_HUB_CACHE="$s/cache" "${extra[@]}" "$PF" download bench/model >/dev/null 2>"$s/err"
      else
        env -i "${base[@]}" HF_HUB_CACHE="$s/cache" "$PY" -I -c \
          "import sys; from pirateface.cli import main; sys.argv[0]='pf'; sys.exit(main())" \
          download bench/model >/dev/null
      fi
      t1=$(now)
      files=$(find "$s/cache" -path '*snapshots*' \( -type f -o -type l \) | wc -l | tr -d ' ')
      reqs=$(wc -l <"$s/req" | tr -d ' ')
      printf '%s\t%s%s\t%.3f\t%s\t%s\n' "$label" "$who" "${RS_ENV:+ $RS_ENV}" \
        "$(python3 -c "print($t1-$t0)")" "$files" "$reqs" | tee -a "$OUT/download.tsv"
    done
  done
  kill "$srv"; rm -rf "$s"
}

scenario() {
  download "$@"
  for e in PF_MAX_WORKERS=16 PF_MAX_WORKERS=32 PF_CONNECTIONS=4 PF_CONNECTIONS=8; do
    SKIP_PY=1 RS_ENV=$e download "$@"
  done
}

hash() {
  local d; d=$(mktemp -d)
  mkdir -p "$d/one" "$d/many"
  python3 -c "
import os, sys
d = sys.argv[1]
open(d + '/one/model.bin', 'wb').write(os.urandom(1 << 30))
for i in range(16):
    open(d + '/many/part%02d.bin' % i, 'wb').write(os.urandom(64 << 20))
" "$d"
  local code='import sys, time
from pirateface.seed import hybrid
t0 = time.time()
_, v1, v2 = hybrid.build(sys.argv[1], ["udp://tracker.invalid:1"],
    sums={} if sys.argv[3] == "sums" else None, threads=int(sys.argv[2]))
print("%.3f\t%s\t%s\t%s" % (time.time() - t0, v1, v2, sys.argv[2]))'
  local set th sums
  for set in one many; do for th in 1 4; do for sums in none sums; do
    for _ in $(seq "$RUNS"); do
      printf '%s\t%s\trust\t%s\n' "$set" "$sums" \
        "$("$ROOT/target/release/examples/hash_folder" "$d/$set" "$th" "$sums")" | tee -a "$OUT/hash.tsv"
      printf '%s\t%s\tpython\t%s\n' "$set" "$sums" \
        "$("$PY" -I -c "$code" "$d/$set" "$th" "$sums")" | tee -a "$OUT/hash.tsv"
    done
  done; done; done
  rm -rf "$d"
}

if [ "$WHAT" = download ] || [ "$WHAT" = all ]; then
  scenario small-wan --small 200 --small-kib 256 --rtt-ms 20 --conn-mbps 40
  scenario small-local --small 500 --small-kib 64
  scenario big-wan --small 0 --big-mib 512 --rtt-ms 20 --conn-mbps 40
  scenario big-local --small 0 --big-mib 1024
  scenario mixed-wan --small 50 --small-kib 256 --big-mib 256 --rtt-ms 20 --conn-mbps 40
fi
if [ "$WHAT" = hash ] || [ "$WHAT" = all ]; then
  hash
fi
echo "results: $OUT"
