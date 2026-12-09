# Forge Zero

**A self-optimizing WASM sandbox for agents. Tiny WASM microkernel + live self-optimization + proof before hot-swap. Local only, single binary, no cloud.**

Run untrusted agent code in a sandbox that boots in milliseconds, find the hot function, rewrite it to Rust, prove the rewrite is identical on 1000+ inputs, and only then hot-swap it live — without restarting anything.

## Install (no Rust needed)

```bash
curl -fsSL https://raw.githubusercontent.com/asgerami/forge-zero/main/install.sh | sh
forge --version   # forge 0.2.0
forge demo
```

That detects Linux/macOS + x86_64/arm64, downloads the matching
prebuilt binary from the latest GitHub Release (falling back to
v0.2.0 if the Releases API is unreachable), and installs to
`$HOME/.local/bin` — no sudo, no Rust. If that directory is not on
your PATH, the script prints the `export PATH=...` line to add.

Manual download instead: get the asset for your platform from
[Releases](https://github.com/asgerami/forge-zero/releases) and put
`forge` (or `forge.exe` on Windows) on your PATH.

- `forge-linux-x86_64.tar.gz` — Linux x86_64
- `forge-macos-arm64.tar.gz` — macOS Apple Silicon
- `forge-windows-x86_64.zip` — Windows x86_64 (`forge.exe` inside)

Release notes and asset names are in [RELEASES.md](RELEASES.md).
Note: optimizing still shells out to `rustc` at optimize time, so
`forge optimize` / `forge watch` need Rust installed; `forge run`,
`forge demo`, `forge bench`, `forge kv`, and `forge serve` do not.

## Build from source

### Quickstart

```bash
# Install Rust (minimal profile)
curl https://sh.rustup.rs -sSf | sh -s -- -y --profile minimal --default-toolchain stable
export PATH="$HOME/.cargo/bin:$PATH"

cd forge-zero
cargo build --release   # use -j1 if memory is tight
./target/release/forge demo
```

That one command runs the whole story: sandbox hello guest, loop-bomb
killed by fuel, profiler, fib optimized with proof, benchmark table, MCP hint.

Other commands:

```bash
./target/release/forge --help
./target/release/forge run examples/hello.wat
./target/release/forge run examples/hello_str.wat      # string guest, see below
./target/release/forge run examples/loop_bomb.wat --fuel 10000   # killed by fuel
./target/release/forge profile
./target/release/forge optimize --fn fib
./target/release/forge optimize --fn sum
./target/release/forge bench                            # now 3 columns: interpreted / optimized / hand-written Rust
./target/release/forge kv set hello world && ./target/release/forge kv get hello && ./target/release/forge kv list
./target/release/forge watch examples/fib.forge --once  # profile + auto-optimize once
./target/release/forge watch examples/fib.forge         # keep watching (poll 500 ms, Ctrl-C to stop)
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}' | ./target/release/forge serve
```

## What is novel

Forge Zero is not a copy of the viral repos it learned from. It is the
combination nobody shipped:

| Project | What it does | What Forge Zero does differently |
|---|---|---|
| rust-anything / fast-anything | Rewrite an app (or its slow 5%) in Rust, checked against the original, offline, one-off | Forge rewrites **live, in production, continuously**: profile real calls, compile, prove, hot-swap without restart. The rewrite is a runtime behaviour, not a migration tool. |
| sculta | 1.2 MB pure-Rust headless Blender for agents, MCP server | Forge is not a 3D engine. It is the **sandbox the agent runs in**, with fuel, memory limits and a host allow-list. sculta could run *inside* Forge as a guest. |
| unkernel | Real Linux kernel compiled to WASM, boots to a shell in <1s | Forge does not boot an OS. It boots a **microkernel sandbox in milliseconds** for a single untrusted guest, with no kernel, no filesystem, no network. |
| llm.asm | Bare-metal UEFI AI OS running a model on one GPU | Forge runs on any laptop, in user space, as one binary. No bare metal, no GPU, no ring-0. |
| microsoft/FreeHand | Agent harness: one bash tool, model manages its own context | Forge is the **execution layer underneath** a harness like that: the safe, fast place where the agent's code actually runs. |

The novel combo, in one sentence: **a WASM sandbox that gets faster
while it runs, and refuses to get faster if the proof fails.**

## Architecture

```
forge (single binary, Rust, v0.2.0)
├── src/sandbox.rs   WASM microkernel: wasmi, wat parsing, fuel,
│                    16 MiB memory limit (StoreLimits), host allow-list.
│                    Numeric KV (host.log / kv_get / kv_put) plus
│                    string KV and string I/O (host.log_str /
│                    kv_put_str / kv_get_str, main_str return).
│                    No fs, no network, no env.
├── src/kv.rs        Persistent string KV: `.forge/kv.json` in the
│                    CWD (or $FORGE_KV_PATH). Plain JSON object,
│                    keys sorted, atomic-ish save (temp + rename).
├── src/watch.rs     `forge watch`: poll a .forge file's mtime every
│                    500 ms, profile it, auto-optimize the hottest
│                    function over a 1 ms threshold, re-run it.
├── src/lang.rs      ForgeLang: tiny i64 expression language
│                    (fn, if, let, while, recursion, arithmetic).
│                    Tree-walking interpreter (deliberately slow)
│                    + transpiler to plain Rust.
├── src/profiler.rs  Per-function calls + inclusive wall time,
│                    hottest first.
├── src/optimizer.rs Proof + hot-swap. Transpile -> rustc -O
│                    --crate-type cdylib -> libloading -> Registry
│                    (Mutex<HashMap<String, OptimizedImpl>>). Proof:
│                    >=1000 deterministic inputs (seeded xorshift +
│                    edges) + large spot checks. Any mismatch =>
│                    no swap, exit 2.
├── src/app.rs       Shared ForgeApp for CLI + MCP (one registry,
│                    so an optimize in one MCP call affects the next).
├── src/mcp.rs       JSON-RPC 2.0 over stdio: initialize, tools/list,
│                    tools/call. Tools: forge_run, forge_profile,
│                    forge_optimize, forge_bench, forge_list_functions,
│                    forge_kv_get, forge_kv_set, forge_kv_list.
└── src/main.rs      clap CLI: run, bench, profile, optimize, demo,
                     serve, kv, watch.
```

### ForgeLang

```forge
fn fib(n) = if n < 2 { n } else { fib(n-1) + fib(n-2) }
fn sum(n) = { let s = 0; let i = 1; while i <= n { s = s + i; i = i + 1; } s }
fn is_prime(n) = if n < 2 { 0 } else { is_prime_from(n, 2) }
fn gcd(a, b) = if b == 0 { a } else { gcd(b, a % b) }
```

i64 only. Operators `+ - * / % < <= > >= == != && || !`.
No strings, floats, arrays, I/O or heap. That is intentional: it is
what makes transpilation and differential proof tractable in v0.1.

### Sandbox guests

Guests are `.wat` (readable) or `.wasm`. They must export `main` or
`run` as `() -> i32`, or `main_str` as `() -> i64` (string result,
below). Only these host imports exist:

```wat
(import "host" "log"        (func (param i32)))
(import "host" "kv_put"     (func (param i32 i32)))
(import "host" "kv_get"     (func (param i32) (result i32)))
(import "host" "log_str"    (func (param i32 i32)))
(import "host" "kv_put_str" (func (param i32 i32 i32 i32)))
(import "host" "kv_get_str" (func (param i32 i32 i32 i32) (result i32)))
```

Numeric KV keys are i32, namespaced per guest (fresh HashMap per
run). A guest importing anything else fails to instantiate. See
`examples/hello.wat`, `examples/counter.wat`,
`examples/loop_bomb.wat`.

### String I/O protocol (v0.2)

Strings live in the guest's linear memory, exported as `"memory"`.
A guest passes a string to a host function as `(ptr, len)`, and the
host reads it bounds-checked (max 1 MiB per string, UTF-8 lossy).

To *return* a string, a guest exports `main_str` as `() -> i64`
packing `(len << 32) | ptr`. The host reads
`memory[ptr..ptr+len]` and prints it as `str_result`. See
`examples/hello_str.wat` (`"hello from forge"`, 16 bytes at offset
0, returns `(16 << 32) | 0`).

`host.kv_get_str(key_ptr, key_len, out_ptr, out_cap)` returns bytes
written, `-1` if the key is missing, `-2` if the output buffer is
too small. `host.log_str(ptr, len)` appends to `logs_str`.

### Persistent KV (v0.2)

String KV can outlive the process:

```bash
forge kv set hello world
forge kv get hello        # prints "world", exit 1 + "key not found" if missing
forge kv list             # "hello = world", sorted, with a count line
```

Storage is `.forge/kv.json` in the current working directory (a
plain JSON object, keys sorted), or `$FORGE_KV_PATH` if set (tests
use that for hermeticity). `.forge/` is gitignored. A guest's
string KV uses the same store when persistent mode is on:

```bash
forge run examples/hello_str.wat --persistent-kv   # or FORGE_PERSISTENT_KV=1
```

The store is loaded at guest start and flushed back when the guest
finishes cleanly. Numeric KV stays in-memory even in persistent
mode. By default (`forge run` without the flag) all sandbox KV is
in-memory and per-guest, so tests stay hermetic.

### `forge watch` (v0.2)

```bash
forge watch examples/fib.forge --once   # one cycle, for testing
forge watch examples/fib.forge          # loop until Ctrl-C
```

Each cycle: read the file, profile its functions, find the hottest,
and if its total profile time is at or over 1 ms, optimize it
(proof first, same as `forge optimize`) and re-run it to show the
optimized result. Watching polls the file's mtime every 500 ms —
no new dependency, and polling is honest about what it costs.
Ctrl-C stops the loop (default SIGINT handling).

### Proof, honestly

- 1000 deterministic pseudo-random inputs per function (seeded
  xorshift, seed `0x12345678_9abcdef0`), plus edge cases 0,1,2,3,5,10.
- Distribution is function-dependent, because the interpreter is
  exponential for fib: fib proof inputs are 0..12, plus large spot
  checks fib(22) and fib(25). sum uses 0..200 plus sum(1000),
  sum(5000). is_prime uses 0..5000 plus 7919 and 104729.
- If any input differs, `optimize` prints the mismatches, does not
  swap, and exits with code 2. The test suite includes a case where
  a deliberately broken candidate (`x*2+1` vs `x*2`) is rejected.
- Speedup is measured as per-call wall time: interpreter (3 reps
  for fib(25), 20 for the others) vs compiled cdylib (1000 reps).
  The interpreter is deliberately slow, so the speedup is real but
  it is a speedup **over the tree-walking interpreter**, not over
  hand-written Rust. Since v0.2 `forge bench` also measures
  hand-written Rust for the same algorithm, so you can see the
  generated code is roughly as fast as hand-written Rust (opt/hand
  near 1.0 for fib, the only function big enough to measure
  reliably; sum/is_prime are sub-10 us and dominated by call
  overhead and noise — see BENCHMARKS.md).
- v0.2 made the interpreter faster (it no longer clones the whole
  function definition on every recursive call — that also fixed a
  debug-build stack overflow on deep recursion), so the
  interpreter-vs-optimized speedup for fib fell from ~1734x in
  v0.1 to ~480x in v0.2. The optimized time is unchanged (~590 us);
  the interpreter just got less slow. That is a good trade and it
  is reported honestly here.

## Benchmarks

See [BENCHMARKS.md](BENCHMARKS.md) for the full real output from this
machine. Summary from the final v0.2.0 `forge demo` run, 2026-12-08:
binary 5.6 MB, sandbox boot 0.18 ms.
fib(25): 283 ms interpreted -> 585 us optimized -> 541 us
hand-written Rust, 484x, opt/hand 1.08x, proof 1008 inputs,
0 mismatches, swapped. sum(10000): 2206x, opt/hand 0.50x.
is_prime(7919): 214x, opt/hand 1.16x.
Speedup is interpreter-vs-compiled-Rust (the interpreter is deliberately
slow); see BENCHMARKS.md for the honest caveat.

## Agent skill

`skills/forge-zero/SKILL.md` — when to use Forge Zero, how to run
guests, how to profile/optimize, string I/O, persistent KV, and
`forge watch`, and the safety rules: never run untrusted WASM
outside the sandbox, never swap without proof, never widen the host
allow-list for a guest.

## Limitations (v0.2, stated plainly)

- Numeric KV keys are i32 and in-memory only; string KV is
  persistent (see above), numeric KV is not.
- Optimizer supports functions of arity 1–2 only.
- ForgeLang has no floats, strings, or arrays.
- Proof inputs are mostly small (see above); large inputs are spot
  checks, not exhaustive.
- `rustc` must be on PATH at optimize time: Forge shells out to
  `rustc -O --crate-type cdylib` to compile the generated Rust.
  That is a deliberate, documented dependency, not a hidden one.
- WASM guests return one i32, or one string via `main_str`. No
  multi-value returns, no guest-to-guest calls.
- The sandbox is a single-guest, single-process sandbox. No
  multi-tenant scheduling.
- `forge watch` polls mtime every 500 ms (no inotify/notify dep);
  changes faster than that are coalesced into one cycle, and the
  default profile set no longer includes `is_prime(104729)` — it
  recursed ~324 levels and overflowed the 2 MiB stack of debug
  test threads (the 8 MiB main thread was fine). It is still
  spot-checked by the optimizer proof.
- Binary size and boot time are measured in BENCHMARKS.md; the
  sandbox boot itself is a fraction of a millisecond, the *process*
  start is dominated by the binary loading wasmi.
- v0.1's integration tests silently skipped: `forge_bin()` guessed
  the binary path from `current_exe`, which was wrong in this
  toolchain layout. Fixed in v0.2 with `CARGO_BIN_EXE_forge`,
  and the skip guards were removed so a missing binary fails
  loudly instead of passing vacuously.

## Roadmap

- Arity N optimizer + float support in ForgeLang.
- Persistent numeric KV (same store as string KV).
- WASM guest → ForgeLang bridge: let a guest call an optimized
  ForgeLang function as a host function.
- Formal-ish proof: property-based inputs + a second, independent
  interpreter as a cross-check, not just one interpreter vs Rust.
- Smaller binary (strip, LTO, fewer deps); watch via inotify
  instead of polling, if a light dependency justifies it.
