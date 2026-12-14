#!/usr/bin/env bash
# Every Rust source file stays under 400 lines: split modules instead of growing them.
set -euo pipefail
limit=400
status=0
while IFS= read -r -d '' f; do
  n=$(wc -l < "$f")
  if [ "$n" -ge "$limit" ]; then
    echo "$f: $n lines (limit $limit)"
    status=1
  fi
done < <(find src tests bindings -name '*.rs' -not -path '*/node_modules/*' -print0)
exit $status
