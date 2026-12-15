#!/usr/bin/env bash
# Live smoke run: the release `pf` against the real site, swarm and Hugging Face, on the smallest
# seeded model. Not part of `cargo test` or CI. Every step runs isolated (temp HOME, caches, key
# folder; dead torrent-client addresses; no key), so nothing real on this machine is read or changed.
#
# Sends: GETs, the sha256 lookups behind find-model and origin, DHT reads, and swarm traffic (a
# download uploads while it runs, as it does for users). Never: submit, restore, upgrade, index --add.
#
# Per step it records exit code, wall/user/sys seconds, peak RSS and throughput into
# target/live-smoke/<stamp>/summary.tsv, with each step's stdout/stderr (debug logs) beside it.
#
#   scripts/live-smoke.sh                  pick the smallest seeded model and run every step
#   PF_SMOKE_REPO=org/model scripts/live-smoke.sh      skip the pick
#   PF_SMOKE_CANDIDATES="a/b c/d" ...      repos the pick chooses from
#   PF_SMOKE_STEPS="swarm cached" ...      only these steps (names below)
#   PF_SMOKE_TIMEOUT=600 ...               seconds per step (default 900)
#   PF_SMOKE_PROFILE=1 ...                 also record each step with samply (if installed)
#   PF_SMOKE_ENV="PF_NO_DHT=1 PF_NO_UPLOAD=1"  extra variables for every step
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
stamp=$(date +%Y%m%d-%H%M%S)
logs="$root/target/live-smoke/$stamp"
work=$(mktemp -d)
step_pid=""
# Stop a running step's pf before deleting its folders: an orphaned pf goes on downloading into
# files that are gone and reports them missing.
# shellcheck disable=SC2329 # run by the EXIT trap
cleanup() {
  if [ -n "$step_pid" ]; then
    pkill -TERM -P "$step_pid" 2>/dev/null || true
    kill -TERM "$step_pid" 2>/dev/null || true
    wait "$step_pid" 2>/dev/null || true
  fi
  rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
mkdir -p "$logs"
limit=${PF_SMOKE_TIMEOUT:-900}
all_steps="swarm cached webseed magnet find-model origin submit-dry-run keep-resolve dedupe index-sync"
steps=${PF_SMOKE_STEPS:-$all_steps}
pf="$root/target/release/pf"

case "$(uname)" in
  Darwin) time_cmd=(/usr/bin/time -l) ;;
  *) time_cmd=(/usr/bin/time -f 'SMOKE %e %U %S %M') ;;
esac

say() { printf '%s\n' "$*" >&2; }

say "==> building release (pf, smoke_pick)"
(cd "$root" && cargo build --release --quiet --bin pf --example smoke_pick)

# Everything a step needs, and nothing from the caller's environment but PATH.
iso_env() {
  local home=$1
  printf '%s\n' "HOME=$home" "PATH=$PATH" "XDG_CONFIG_HOME=$home/cfg" \
    "PF_CACHE=$home/cache" "HF_HOME=$home/hf" "HF_HUB_CACHE=$home/hub" \
    "PIRATEFACE_SEEDS=$home/seeds" "OLLAMA_MODELS=$home/ollama" \
    "QBT_URL=http://127.0.0.1:9" "TR_HOST=127.0.0.1:9" "SPILL_SOCKET=$home/none.sock" \
    "PF_LOG=${PF_LOG:-info,pirateface=debug}"
  local kv old_f=$-
  set -f
  for kv in ${PF_SMOKE_ENV:-} ${step_env:-}; do printf '%s\n' "$kv"; done
  case $old_f in *f*) ;; *) set +f ;; esac
}

if [ -n "${PF_SMOKE_REPO:-}" ]; then
  repo=$PF_SMOKE_REPO
  pick=$(env -i HOME="$work/pick" PATH="$PATH" "$root/target/release/examples/smoke_pick" -- "$repo" \
    2>"$logs/pick.err") || { say "error: $repo is not seeded (see $logs/pick.err)"; exit 1; }
else
  say "==> picking the smallest seeded model"
  set -f
  # shellcheck disable=SC2086 # candidates are whitespace-separated repo ids
  pick=$(env -i HOME="$work/pick" PATH="$PATH" "$root/target/release/examples/smoke_pick" \
    -- ${PF_SMOKE_CANDIDATES:-} 2>"$logs/pick.err") || { set +f; cat "$logs/pick.err" >&2; exit 1; }
  set +f
  cat "$logs/pick.err" >&2
fi
IFS=$'\t' read -r repo bytes seeders infohash nfiles <<<"$pick"
say "==> $repo: $bytes bytes, $nfiles files, $seeders seeders, $infohash"
printf 'repo\t%s\nbytes\t%s\nseeders\t%s\ninfohash\t%s\nfiles\t%s\npf\t%s\nhost\t%s\n' \
  "$repo" "$bytes" "$seeders" "$infohash" "$nfiles" "$("$pf" --version)" "$(uname -sm)" \
  >"$logs/model.tsv"

printf 'step\texit\twall_s\tuser_s\tsys_s\tmax_rss_mb\tMB_per_s\n' >"$logs/summary.tsv"
failed=0

# run_step NAME HOME BYTES pf-args...: one timed, isolated, time-limited pf run.
run_step() {
  local name=$1 home=$2 moved=$3; shift 3
  case " $steps " in *" $name "*) ;; *) return 0 ;; esac
  mkdir -p "$home"
  local -a env_args cmd
  mapfile -t env_args < <(iso_env "$home")
  cmd=("$pf" "$@")
  if [ -n "${PF_SMOKE_PROFILE:-}" ] && command -v samply >/dev/null; then
    cmd=(samply record --save-only -o "$logs/$name.profile.json.gz" -- "${cmd[@]}")
  fi
  say "==> $name: pf $*"
  local timing="$logs/$name.time" code=0
  # exec down the chain, so $! is the time process and pf is its child.
  (cd "$home" && exec env -i "${env_args[@]}" "${time_cmd[@]}" -o "$timing" "${cmd[@]}" \
    </dev/null >"$logs/$name.out" 2>"$logs/$name.err") &
  local pid=$!
  step_pid=$pid
  # Stop pf itself (time's child), then time; signalling only the wrapper leaves pf running.
  ( sleep "$limit" && pkill -TERM -P "$pid" && kill -TERM "$pid" 2>/dev/null &&
    echo "timed out after ${limit}s" >>"$logs/$name.err" ) &
  local dog=$!
  wait "$pid" || code=$?
  step_pid=""
  kill "$dog" 2>/dev/null || true
  wait "$dog" 2>/dev/null || true

  # A step killed by the watchdog leaves no timing: record "-" rather than stop the run.
  local wall="" user="" sys="" rss=""
  if [ "$(uname)" = Darwin ]; then
    read -r wall user sys < <(awk '/ real /{print $1, $3, $5}' "$timing") || true
    rss=$(awk '/maximum resident set size/{printf "%.1f", $1/1048576}' "$timing")
  else
    read -r wall user sys rss < <(awk '/^SMOKE /{printf "%s %s %s %.1f\n", $2, $3, $4, $5/1024}' "$timing") || true
  fi
  local rate=-
  if [ "$moved" -gt 0 ] && [ -n "$wall" ]; then
    rate=$(awk -v b="$moved" -v s="$wall" 'BEGIN { printf "%.2f", (s > 0 ? b / 1e6 / s : 0) }')
  fi
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$name" "$code" "${wall:--}" "${user:--}" "${sys:--}" \
    "${rss:--}" "$rate" >>"$logs/summary.tsv"
  # A step may name other exits that are answers, not failures (keep resolve: 1 = no pointer).
  if [ "$code" -ne 0 ] && [[ " ${ok_codes:-} " != *" $code "* ]]; then
    failed=1
    say "    FAILED (exit $code), last lines of $logs/$name.err:"
    tail -5 "$logs/$name.err" >&2
  fi
}

a="$work/a"       # swarm download, then the cache hit, then the read-only checks on its files
run_step swarm "$a" "$bytes" download -- "$repo"
run_step cached "$a" 0 download -- "$repo"
# The web seed and Hugging Face only: no in-process swarm.
step_env="PF_NO_SWARM=1" run_step webseed "$work/b" "$bytes" download -- "$repo"
run_step magnet "$work/c" "$bytes" download --local-dir out -- "$infohash"

snap=$(head -1 "$logs/swarm.out" 2>/dev/null || true)
if [ -n "$snap" ] && [ -d "$snap" ]; then
  if [ "$(uname)" = Darwin ]; then
    biggest=$(find -L "$snap" -type f -exec stat -f $'%z\t%N' {} + | sort -n | tail -1 | cut -f2-)
  else
    biggest=$(find -L "$snap" -type f -exec stat -c $'%s\t%n' {} + | sort -n | tail -1 | cut -f2-)
  fi
  run_step find-model "$a" 0 find-model -- "$biggest"
  run_step origin "$a" 0 origin -- "$snap"
  run_step submit-dry-run "$a" 0 submit --repo "$repo" --dry-run --out "$a/pkg" -- "$snap"
  run_step dedupe "$a" 0 dedupe
else
  say "    no snapshot from the swarm step: skipping find-model, origin, submit-dry-run, dedupe"
fi
ok_codes=1 run_step keep-resolve "$work/d" 0 keep resolve -- "$repo"
run_step index-sync "$work/e" 0 index --sync

say ""
column -t -s $'\t' "$logs/summary.tsv" >&2
say ""
say "logs: $logs"
exit "$failed"
