# Forge Zero skill

Use Forge Zero when an agent needs to run untrusted code safely, or to
make a hot function faster without changing what it computes.

## What it is

Forge Zero is a single local binary (`forge`, v0.3.0). It has three
halves:

1. A WASM microkernel sandbox (wasmi, pure Rust). Guests run with
   fuel metering, a 16 MiB memory limit, and no filesystem, network,
   or env access. Host allow-list only: `host.log`, `host.kv_get`,
   `host.kv_put` (numeric, in-memory, per-guest), plus string I/O
   (`host.log_str`, `host.kv_put_str`, `host.kv_get_str`) and a
   `main_str` string return (see below).
2. A self-optimizer for ForgeLang, a tiny typed expression language
   (Int/Float/Str/Arr, up to 4 args, typed annotations).
   It profiles functions, transpiles hot ones to Rust, compiles them
   with `rustc -O` to a cdylib, proves them by differential testing
   on 1000+ inputs, and only then hot-swaps them in live.
3. Persistent string KV (`.forge/kv.json` in the CWD, or
   `$FORGE_KV_PATH`) and `forge watch`, which polls a ForgeLang
   file and auto-optimizes hot functions on change.

## Install

No Rust needed for install or for most commands:

```sh
curl -fsSL https://raw.githubusercontent.com/asgerami/forge-zero/main/install.sh | sh
forge --version   # forge 0.3.0
```

Installs to `$HOME/.local/bin` (no sudo). Windows: download
`forge-windows-x86_64.zip` from GitHub Releases and put `forge.exe`
on PATH. `forge optimize` / `forge watch` still need `rustc` on PATH
at optimize time; `forge run`, `forge demo`, `forge bench`, `forge kv`,
and `forge serve` do not. To test the installer without a real
release: `sh install.sh --from-file ./forge-linux-x86_64.tar.gz`.
Build from source instead: `cargo build --release -j1`, then
`./target/release/forge demo`. Release notes: `RELEASES.md`.

## When to use it

- Run a `.wat` / `.wasm` guest you do not trust: `forge run examples/hello.wat`
- Run a string guest: `forge run examples/hello_str.wat`
- Find the hot function: `forge profile`
- Make it fast, with proof: `forge optimize --fn fib`
- Float / string / array functions, with proof: `forge optimize --fn float_sum`, `--fn str_len`, `--fn arr_total`, `--fn float_mean` (4 args), `--fn arr_mean`
- v0.3 demo program: `forge profile --file examples/v03.forge`, `forge optimize --fn float_sum --file examples/v03.forge`
- See the whole story: `forge demo`
- Compare against hand-written Rust: `forge bench`
- Remember a string across runs: `forge kv set hello world`,
  `forge kv get hello`, `forge kv list`
- Let a guest use the persistent store: `forge run guest.wat --persistent-kv`
- Auto-optimize on file change: `forge watch examples/fib.forge --once`
  (or without `--once` to keep watching; poll 500 ms, Ctrl-C to stop)
- Drive it from another agent over stdio MCP: `forge serve`

## String I/O protocol

Strings live in the guest's linear memory (exported as `"memory"`).
Pass a string to a host function as `(ptr, len)`; max 1 MiB, UTF-8
lossy, bounds-checked by the host. To return a string, export
`main_str` as `() -> i64` packing `(len << 32) | ptr`; the host
reads `memory[ptr..ptr+len]`. `host.kv_get_str` returns bytes
written, `-1` if the key is missing, `-2` if the output buffer is
too small. See `examples/hello_str.wat`.

## Safety rules (do not skip these)

- NEVER run untrusted WASM outside the sandbox. `forge run` is the
  only entry point. Do not use wasmtime, node, or a raw WASM runtime
  to run the same guest.
- NEVER hot-swap without proof. `forge optimize` already refuses to
  swap on any mismatch. If it reports `swapped: false`, keep the
  interpreter version and investigate the mismatch examples.
- NEVER widen the host allow-list for a guest. No filesystem, no
  network, no env. If a guest needs a new host call, that is a design
  change, not a quick edit.
- Treat optimized code as untrusted until the proof passes, even
  though Forge generated it. The proof is the trust boundary.
- Persistent KV is host-side only. A guest can only touch it through
  `kv_put_str` / `kv_get_str`, and only when the host enabled
  persistent mode. A guest never sees the file path.

## ForgeLang cheat sheet

```
fn fib(n) = if n < 2 { n } else { fib(n-1) + fib(n-2) }
fn sum(n) = { let s = 0; let i = 1; while i <= n { s = s + i; i = i + 1; } s }
fn is_prime(n) = if n < 2 { 0 } else { is_prime_from(n, 2) }
fn gcd(a, b) = if b == 0 { a } else { gcd(b, a % b) }
```

i64 only. Operators: `+ - * / % < <= > >= == != && || !`.
`if cond { a } else { b }`, `let x = e;`, assignment, `while`.
No strings, no I/O, no heap. That is intentional: it is what makes
transpilation and proof tractable.

## MCP tools

`forge_run`, `forge_profile`, `forge_optimize`, `forge_bench`,
`forge_list_functions`, `forge_kv_get`, `forge_kv_set`,
`forge_kv_list`. All take JSON args and return real data
from the sandbox / profiler / optimizer / KV store, not canned
strings.

## Limitations (v0.2)

- Numeric KV keys are i32 and in-memory only; only string KV is persistent.
- Optimizer supports functions of arity 1-2 only.
- ForgeLang has no floats, strings, or arrays.
- Proof inputs are mostly small (0..20 for fib) plus a few large
  spot checks; that is documented in the optimizer, not hidden.
- `forge watch` polls mtime every 500 ms; changes faster than that
  are coalesced into one cycle.
- Bench opt/hand ratios for sub-10 us functions (sum, is_prime) are
  noisy and dominated by call overhead; fib (~550 us) is the
  reliable comparison, at ~1.1x.
