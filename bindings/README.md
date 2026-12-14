# pirateface bindings

The download side of `pirateface` for other languages: plan, download, get (one file), lookup, cancel.
Settings come from the same environment variables as `pf` ([docs/ENV.md](../docs/ENV.md)), with
per-client overrides on top. The Pirate Face API and Hugging Face endpoint can only be set through the
environment (`PF_API`, `HF_ENDPOINT`), because they decide where the key and HF token are sent.

| Crate | What it is |
| --- | --- |
| `shared` | `Core` (a client that owns its tokio runtime), options, plain data, error codes. No unsafe |
| `uniffi` | Swift, Kotlin and Python through UniFFI |
| `node` | Node.js / TypeScript through napi-rs |
| `c` | C ABI, JSON in and out, header in `c/include/pirateface.h` |

None of these crates is published to crates.io.

## Errors

Every binding reports the same codes: `invalid`, `cancelled`, `unreachable`, `license_required`,
`not_found`, `verify`, `timeout`, `io`, `unreadable`, `unsafe`, `not_in_torrent`, `unavailable`,
`http`, `refused`, `rate_limited`, `other`. Codes are stable; new ones may be added.

- Swift / Kotlin / Python: `PirateFaceError` with a case per common code, and `Other(code, message)`.
- Node: the error message starts with `code: `; cancellations also have `err.code === 'Cancelled'`.
- C: `PF_ERROR`, then `pf_last_error()` returns `{"code": ..., "message": ...}`.

## Events

Downloads report `plan`, `file_start`, `progress`, `fallback`, `file_done` and `note` events (the
`kind` field) on a background thread. Keep listeners quick and hop to your UI thread yourself.

## Swift

```bash
scripts/build-xcframework.sh   # release, arm64 + x86_64; PROFILE=debug ARCHS=arm64 for a quick build
cd bindings/swift && swift test
```

```swift
import Pirateface

let pf = try Client(options: Options(hfFirst: false))
let out = try await pf.download(request: DownloadRequest(repo: "Qwen/Qwen3-0.6B"))
print(out.root)  // the snapshot folder in the Hugging Face cache
```

Cancelling the Swift `Task` cancels the download; so does a `CancelToken` passed as `cancel:`.

## Python

```bash
python3 -m venv .venv && . .venv/bin/activate && pip install maturin pytest
scripts/build-python.sh develop     # or: scripts/build-python.sh build --release
pytest bindings/python/tests
```

```python
import asyncio
from pirateface_rs import Client, DownloadRequest, Options

pf = Client(Options())
out = asyncio.run(pf.download(DownloadRequest(repo="Qwen/Qwen3-0.6B")))
print(out.root)
```

The import name is `pirateface_rs`, so it never shadows the official Python client.

## Kotlin

Sources only for now:

```bash
cargo build -p pirateface-uniffi
cargo run -p pirateface-uniffi --features bindgen --bin pirateface-uniffi-bindgen -- \
  generate --library target/debug/libpirateface_ffi.dylib --language kotlin --out-dir out/kotlin
```

## Node / TypeScript

```bash
cd bindings/node && npm install && npm run build && npm test
```

```ts
import { Client } from 'pirateface-rs'

const pf = new Client()
const out = await pf.download({ repo: 'Qwen/Qwen3-0.6B' }, (e) => console.error(e.kind, e.path ?? ''))
console.log(out.root)
```

## C

```bash
scripts/gen-c-header.sh             # after changing bindings/c/src (cbindgen on PATH)
bindings/c/tests/run-smoke.sh       # compile tests/smoke.c against the header and static lib
```

Link `libpirateface_c.a` (or the dynamic library). On macOS also link the Security,
SystemConfiguration and CoreFoundation frameworks. Calls block the calling thread; the event callback
runs on background threads and must not call back into the client.
