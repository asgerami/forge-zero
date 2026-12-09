# Forge Zero 1.0 — what it will look like

## The promise

Forge Zero 1.0 is a local, single-binary safe code runner for agents.

An agent generates code you do not trust. You run it in Forge, safely, and get the result back. No cloud, no setup, no Rust needed to run it.

One command to try it, three lines to call it from Python.

## Who it is for

- Developers building coding agents, LLM apps, and tools that run generated code.
- Anyone running LLM-generated functions locally and wanting them sandboxed.
- Teams that need offline execution, with no data leaving the machine.

## What 1.0 does

### 1. Run untrusted code, safely

- Run `.wasm` compiled from Rust, C, C++, Go, or AssemblyScript — not just hand-written `.wat`.
- Each run gets a capability manifest: what it may touch, and nothing else.
  - Scoped filesystem: one directory, read/write only there.
  - Network: an allow-list of hostnames, or none.
  - Environment: an allow-list of variable names, or none.
  - KV, logs, time, random — through the host, never direct.
- Limits on every run: fuel, memory, wall time. A loop bomb dies, it does not hang the host.
- Multi-guest: many guests in one process, each with its own KV namespace, fuel, and memory.
- Returns: int, float, string, bytes, JSON. Not just one i32.

### 2. Call it from any agent

- `forge serve --http` — a small HTTP API on localhost, with a local token.
  - `POST /run` — run a guest, get result, logs, fuel used, time.
  - `POST /run --cases` — run a function against test cases, get pass/fail per case.
  - `/profile`, `/optimize`, `/bench`, `/kv` — the same as the CLI and MCP tools.
- Python client, so an agent does this and gets a result:
  ```python
  from forge import Forge
  forge = Forge()
  result = forge.run("guest.wasm", args=[10])
  ```
- A JavaScript / TypeScript client with the same calls.
- MCP tools match the HTTP API, so an agent using MCP gets the same behaviour as one using HTTP.

### 3. A real agent workflow, built in

- Run an LLM-generated function against test cases, safely, and return pass/fail, logs, and fuel.
- Deterministic by default: same input, same output, so a run can be replayed.
- A run log: what ran, when, how long, how much fuel, whether it was optimized.

### 4. ForgeLang, as the fast path

ForgeLang stays, but it is not the reason to use Forge. It is the fast path for hot functions.

- String and array returns from optimized functions.
- Proof with property-based inputs — randomized, seeded, reproducible — not just a fixed deterministic set.
- A second, independent check for all functions, not just fib, sum, and is_prime.
- `forge watch` via inotify, not polling every 500 ms.

## What 1.0 is not

- No Python or JavaScript interpreter inside WASM. That would make the binary huge and slow, and it is a project on its own.
- No cloud service, no multi-tenant server, no hosted execution.
- No full OS, no GPU, no bare metal.
- No auth beyond a local token. It listens on localhost by default.

## How you use it in 1.0

```bash
curl -fsSL https://raw.githubusercontent.com/asgerami/forge-zero/main/install.sh | sh
forge demo
```

Then, from Python:

```python
from forge import Forge
forge = Forge()
print(forge.run("examples/hello.wasm"))
print(forge.run_cases("fib.wasm", cases=[0, 1, 10, 25]))
```

Or from the CLI:

```bash
forge run guest.wasm --caps caps.json --fuel 100000
forge run guest.wasm --cases cases.json
forge serve --http --port 8080
```

Three examples ship with 1.0, each runnable in under a minute:

1. Run an untrusted LLM-generated function safely, against test cases.
2. Speed up a hot ForgeLang loop, with proof, and hot-swap it live.
3. Call Forge from a Python agent as its code-execution tool.

## Roadmap to 1.0

### v0.5 — Safe code runner (done, 2026-12-09, 66 tests)
- Capability manifest: scoped fs (`host.fs_read` / `host.fs_write`,
  one allowed dir, `..` and absolute paths denied), env allow-list
  (`host.env_get`), network allow-list with a minimal plain-HTTP
  fetch (`host.http_fetch`, listed hostnames only, no TLS).
  HTTPS fetch is deferred to v0.6 — v0.5 returns -2 for `https://`
  instead of faking it.
- Run compiled WASM from Rust, with an example (`examples/rust-guest`,
  prebuilt `guest.wasm`, 494 bytes) and a test. The entry point is
  `run`, not `main`: rustc generates a `(i32, i32) -> i32` shim for
  a `main` function in a `wasm32-unknown-unknown` cdylib.
- Multi-guest in one process (`forge run-multi`), each guest with
  its own KV namespace, fuel, and memory. MCP tools
  `forge_run_multi` and `forge_run_cases` added (12 tools total).
- `forge run --cases` — run against test cases, report pass/fail
  per case, exit 1 on any failure. Case args seed the guest KV.
- Flake fixed: `watch_once_optimizes` failed intermittently
  because it asserted the hottest function was `fib`, but in
  debug builds `is_prime_from` can be hotter. The test now
  asserts that *some* function was optimized. 3 consecutive
  full runs green after the fix.
- Binary 3,644,072 bytes (3.6 MB, up from 3,505,368 in v0.4).

### v0.6 — Agent API
- `forge serve --http`, with a local token.
- Python client, JavaScript client.
- MCP tools match the HTTP API.
- Examples for LLM-generated code.

### v0.7 — ForgeLang 1.0
- String and array returns from optimized functions.
- Property-based proof, seeded and reproducible.
- Second check for all functions.
- `forge watch` via inotify.

### v0.8 — Hardening and docs
- Fuzzing, determinism checks, run log and metrics.
- A 5-minute quickstart, and the three examples above, all tested.
- A real agent integration test: a Python agent running generated code through Forge end to end.

### v1.0 — Freeze and release
- API frozen: CLI, HTTP, Python, JS, and MCP all stable.
- 100+ tests, benchmarks, changelog.
- Release v1.0.0, with Linux, macOS, and Windows binaries.

## How we will know 1.0 is done

- A Python developer with no Rust can install Forge, run an untrusted function, and get a result in under 2 minutes.
- A WASM guest compiled from Rust runs, with scoped fs and no network, and a loop bomb is killed by fuel.
- An agent can run generated code against test cases through the Python client and get pass/fail back.
- The optimizer still proves before it swaps, and the proof uses property-based inputs.
- All of that works offline, in one binary, with no cloud.
