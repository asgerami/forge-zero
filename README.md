# Forge Zero

**A self-optimizing WASM sandbox for agents. Tiny WASM microkernel + live self-optimization + proof before hot-swap. Local only, single binary, no cloud.**

Run untrusted agent code in a sandbox that boots in milliseconds, find the hot function, rewrite it to Rust, prove the rewrite is identical on 1000+ inputs, and only then hot-swap it live — without restarting anything.

## Install (no Rust needed)

```bash
curl -fsSL https://raw.githubusercontent.com/asgerami/forge-zero/main/install.sh | sh
forge --version   # forge 0.4.0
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
./target/release/forge run examples/bridge.wat         # guest calls fib/sum/gcd via the ForgeLang bridge (v0.4)
./target/release/forge run examples/loop_bomb.wat --fuel 10000   # killed by fuel
./target/release/forge profile
./target/release/forge optimize --fn fib
./target/release/forge optimize --fn sum
./target/release/forge bench                            # now 3 columns: interpreted / optimized / hand-written Rust
./target/release/forge kv set hello world && ./target/release/forge kv get hello && ./target/release/forge kv list
./target/release/forge kv set-num 3 99 && ./target/release/forge kv get-num 3   # persistent numeric KV (v0.4)
./target/release/forge watch examples/fib.forge --once  # profile + auto-optimize once
./target/release/forge watch examples/fib.forge         # keep watching (poll 500 ms, Ctrl-C to stop)
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}' | ./target/release/forge serve
```

## What it does

- Runs untrusted WASM guests in a sandbox, with fuel limits, a 16 MiB
  memory limit, and a host allow-list. No filesystem, no network, no
  environment access by default.
- Profiles ForgeLang functions, finds the hottest one, transpiles it
  to Rust, compiles it, and tests the compiled version against the
  interpreter on 1000+ inputs.
- Hot-swaps the compiled version in live, without restarting, only
  if every test input matches exactly. If any input differs, it
  keeps the interpreter version and reports the mismatch.

## Architecture

```
forge (single binary, Rust, v0.4.0)
├── src/sandbox.rs   WASM microkernel: wasmi, wat parsing, fuel,
│                    16 MiB memory limit (StoreLimits), host allow-list.
│                    Numeric KV (host.log / kv_get / kv_put) plus
│                    string KV and string I/O (host.log_str /
│                    kv_put_str / kv_get_str, main_str return),
│                    plus the ForgeLang bridge host.forge_call
│                    (v0.4, see below). No fs, no network, no env.
├── src/kv.rs        Persistent KV: `.forge/kv.json` in the
│                    CWD (or $FORGE_KV_PATH). Plain JSON object
│                    with `strings` and `numbers` sections,
│                    keys sorted, atomic-ish save (temp + rename).
│                    Old flat string-only files migrate on load.
├── src/watch.rs     `forge watch`: poll a .forge file's mtime every
│                    500 ms, profile it, auto-optimize the hottest
│                    function over a 1 ms threshold, re-run it.
├── src/lang.rs      ForgeLang: tiny typed expression language
│                    (Int/Float/Str/Arr, fn, if, let, while,
│                    recursion, arithmetic, string concat, array
│                    literals + indexing, len/sum_arr/mean_arr).
│                    Tree-walking interpreter (deliberately slow)
│                    + typed transpiler to plain Rust.
├── src/profiler.rs  Per-function calls + inclusive wall time,
│                    hottest first.
├── src/optimizer.rs Proof + hot-swap. Transpile -> rustc -O
│                    --crate-type cdylib -> libloading -> Registry
│                    (Mutex<HashMap<String, OptimizedImpl>>). Proof:
│                    >=1000 deterministic inputs (seeded xorshift +
│                    edges) + large spot checks, exact Value
│                    equality (floats are deterministic here), plus
│                    a second independent oracle for fib/sum/
│                    is_prime (v0.4). Inputs the interpreter
│                    rejects (e.g. division by zero) are skipped
│                    and counted, never passed to the compiled
│                    function. Any mismatch => no swap, exit 2.
│                    FFI entry points return Int/Float;
│                    string/array inputs are passed as (ptr, len).
│                    Each compile gets its own work dir under
│                    `.forge/opt/` (disk, not /tmp); the cdylib
│                    is stripped (~0.3 MB) and stale dirs older
│                    than 1 hour are pruned.
├── src/app.rs       Shared ForgeApp for CLI + MCP (one registry,
│                    so an optimize in one MCP call affects the next).
│                    `bridge_fn()` builds the host.forge_call
│                    dispatcher (registry first, interpreter fallback).
├── src/mcp.rs       JSON-RPC 2.0 over stdio: initialize, tools/list,
│                    tools/call. 10 tools: forge_run, forge_profile,
│                    forge_optimize, forge_bench, forge_list_functions,
│                    forge_kv_get, forge_kv_set, forge_kv_list,
│                    forge_kv_get_num, forge_kv_set_num.
└── src/main.rs      clap CLI: run, bench, profile, optimize, demo,
                     serve, kv, watch.
```

### ForgeLang

```forge
fn fib(n) = if n < 2 { n } else { fib(n-1) + fib(n-2) }
fn sum(n) = { let s = 0; let i = 1; while i <= n { s = s + i; i = i + 1; } s }
fn is_prime(n) = if n < 2 { 0 } else { let d = 2; let p = 1; while d * d <= n { if n % d == 0 { p = 0; } d = d + 1; } p }
fn gcd(a, b) = if b == 0 { a } else { gcd(b, a % b) }
fn float_sum(n: int) -> float = { let s = 0.0; let i = 1; while i <= n { s = s + i; i = i + 1; } s }
fn float_mean(a: int, b: int, c: int, d: int) -> float = (a + b + c + d) / 4.0
fn str_len(s: str) -> int = len(s)
fn concat_len(a: str, b: str) -> int = len(a + b)
fn arr_total(a: [int]) -> int = sum_arr(a)
fn arr_mean(a: [float]) -> float = mean_arr(a)
fn arr_sum_n(n: int) -> int = { let a = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]; let s = 0; let i = 0; while i < n { s = s + a[i]; i = i + 1; } s }
```

Values are `Int(i64) | Float(f64) | Str(String) | Arr(Vec<Value>)`.
Operators `+ - * / % < <= > >= == != && || !`, with Int-to-Float
promotion when either side is Float. Strings support `+`
(concat) and `len` (bytes). Arrays support literals `[1, 2, 3]`,
indexing `a[i]`, `len`, and the builtins `sum_arr` / `mean_arr`.
Types can be annotated (`fn f(n: int) -> float = ...`, params
`int | float | str | [int] | [float] | [str]`); unannotated
params/returns default to `int`, so v0.1/v0.2 programs still run.
No I/O or heap allocation by the language itself, except the
values above. That is intentional: it is what makes transpilation
and differential proof tractable.

Functions can take up to 4 arguments (v0.3; v0.2 was 1–2).
Optimized entry points return Int or Float only — a function
returning a String or an array has no C-ABI entry point, and the
optimizer reports that instead of swapping it. `is_prime` is
iterative in v0.3 (see below), and profiling runs on a 64 MiB
stack thread so deep recursion does not overflow debug test
threads. See `examples/v03.forge`.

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
(import "host" "forge_call" (func (param i32 i32 i32 i32) (result i64)))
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

### Persistent KV (v0.2 strings, v0.4 numbers)

String and numeric KV can outlive the process:

```bash
forge kv set hello world
forge kv get hello        # prints "world", exit 1 + "key not found" if missing
forge kv set-num 3 99
forge kv get-num 3        # prints "99", exit 1 + "key not found" if missing
forge kv list             # "hello = world" and "3 = 99", sorted, with a count line
```

Storage is `.forge/kv.json` in the current working directory (a
plain JSON object with two sections, `{"numbers": {"3": 99},
"strings": {"hello": "world"}}`, keys sorted), or `$FORGE_KV_PATH`
if set (tests use that for hermeticity). `.forge/` is gitignored.
Files written by v0.2/v0.3 (a flat `{"key": "value"}` object of
strings only) load as the strings section and are rewritten in
the new format on the next save; a file that is neither format
is an error, not silently emptied. A guest's KV uses the same
store when persistent mode is on:

```bash
forge run examples/hello_str.wat --persistent-kv   # or FORGE_PERSISTENT_KV=1
```

The store is loaded at guest start and flushed back when the guest
finishes cleanly — both the string and the numeric KV (v0.4; in
v0.2/v0.3 the numeric KV stayed in-memory even in persistent
mode). By default (`forge run` without the flag) all sandbox KV is
in-memory and per-guest, so tests stay hermetic.

### WASM → ForgeLang bridge (v0.4)

A guest can call a ForgeLang function as a host function, through
the compiled version if that function was hot-swapped, otherwise
through the interpreter. Every `forge run` (and `forge_run` over
MCP, and `forge demo` section 6) wires the bridge in; a guest
that does not import it is unaffected.

```wat
(import "host" "forge_call" (func $call (param i32 i32 i32 i32) (result i64)))
;;  name_ptr, name_len, args_ptr, args_count
```

Protocol:

- **Name**: a UTF-8 string in guest memory, `(name_ptr, name_len)`,
  max 1 MiB like other host strings.
- **Args**: `args_count` little-endian i64 values in guest memory
  at `args_ptr` (8 bytes each, max 1024 args). Only int args in
  v0.4 — no string/array args through the bridge.
- **Return**: the i64 result, or the bit pattern of an f64 result
  (`f64::to_bits` as i64) — the guest knows which from the function
  it called. A function returning a string or an array has no
  numeric result.
- **Failure**: `i64::MIN` (-9223372036854775808) and an error line
  in the host's `logs_str` — unknown function, wrong arg count,
  non-numeric result, or no bridge registered. The guest can check
  for the sentinel, or just log the result and read the host log.

Example — `examples/bridge.wat` calls `fib(10)`, `sum(100)`,
`gcd(1071, 462)` and logs the results:

```bash
forge run examples/bridge.wat
# result: 0, logs: [55, 5050, 21]
```

`forge demo` section 6 optimizes `fib` first, then runs the
bridge guest, so its `fib(10)` goes through the compiled version;
the result is the same either way, which is the point of the
proof. The test suite covers the bridge with a stub dispatcher
(interpreted and optimized paths) and end-to-end via the CLI.

### `forge watch` (v0.2)

```bash
forge watch examples/fib.forge --once   # one cycle, for testing
forge watch examples/fib.forge          # loop until Ctrl-C
```

Each cycle: read the file, profile its functions, find the hottest,
and if its total profile time is at or over 1 ms, optimize it
(proof first, same as `forge optimize`) and re-run it to show the
optimized result. Watching polls the file's mtime every 500 ms —
no new dependency.
Ctrl-C stops the loop (default SIGINT handling).

### Proof

- 1000 deterministic pseudo-random inputs per function (seeded
  xorshift, seed `0x12345678_9abcdef0`), plus edge cases 0,1,2,3,5,10.
- Distribution is function-dependent, because the interpreter is
  exponential for fib: fib proof inputs are 0..12, plus large spot
  checks fib(22) and fib(25). sum uses 0..200 plus sum(1000),
  sum(5000). is_prime uses 0..5000 plus 7919 and 104729.
- If any input differs, `optimize` prints the mismatches, does not
  swap, and exits with code 2. The test suite includes a case where
  a deliberately broken candidate (`x*2+1` vs `x*2`) is rejected.
- v0.4 second oracle: for `fib`, `sum`, and `is_prime`, the compiled
  version must also match a second, independent implementation —
  a small iterative Rust reference written by hand in the
  optimizer, sharing no code with the interpreter or the generated
  Rust. Other functions have no oracle and are proven against the
  interpreter only. This is a step toward property-based proof,
  not the whole thing: the inputs are still the same deterministic
  set, only the checker is now two independent implementations.
- v0.4 proof domain: inputs where the interpreter errors (for
  example `is_prime_from(n, 0)`, division by zero) are skipped
  before the compiled function is called, and counted as
  `skipped` in the report. The compiled code is plain Rust behind
  an `extern "C"` entry point, so calling it on such an input
  would panic and abort the process instead of returning an
  error. `forge optimize` prints the skipped count, so the proof
  domain is explicit. `call_native` also rejects a wrong arg
  count with an error instead of indexing out of bounds.
- v0.4 proof/benchmark stack: the proof loop and the interpreter
  benchmark run on a 64 MiB stack thread (same helper as
  profiling), because `is_prime_from` recurses ~90–324 frames
  deep and overflowed the 2 MiB debug test-thread stack.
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
  is reported here.

## Benchmarks

See [BENCHMARKS.md](BENCHMARKS.md) for the full real output from this
machine. Summary from the final v0.4.0 `forge demo` run, 2026-12-09:
binary 3,505,368 bytes (3.5 MB, down from 5,944,600 in v0.3.0 via
strip + fat LTO), sandbox boot 0.17 ms.
fib(25): 198 ms interpreted -> 411 us optimized -> 410 us
hand-written Rust, 483x, opt/hand 1.00x, proof 1008 inputs,
0 mismatches, swapped. float_sum(1000): 665 us -> 1.8 us, 367x,
opt/hand 1.11x. Bridge guest logs [55, 5050, 21] (fib(10),
sum(100), gcd(1071,462)). is_prime_from: proof tested=1030,
skipped=6, swapped, 431x.
Speedup is interpreter-vs-compiled-Rust (the interpreter is deliberately
slow); see BENCHMARKS.md for the caveat.

## Agent skill

`skills/forge-zero/SKILL.md` — when to use Forge Zero, how to run
guests, how to profile/optimize, string I/O, persistent KV, and
`forge watch`, and the safety rules: never run untrusted WASM
outside the sandbox, never swap without proof, never widen the host
allow-list for a guest.

## Roadmap

- ~~Arity N optimizer + float support in ForgeLang~~ — done in v0.3.
- ~~Persistent numeric KV (same store as string KV)~~ — done in v0.4.
- ~~WASM guest → ForgeLang bridge: let a guest call an optimized
  ForgeLang function as a host function~~ — done in v0.4.
- ~~Smaller binary (strip, LTO)~~ — done in v0.4 (see BENCHMARKS.md).
- ~~Second proof oracle for fib/sum/is_prime~~ — done in v0.4
  (independent iterative Rust reference; not full property-based
  testing — the inputs are still the same deterministic set).
- Formal-ish proof: property-based inputs + a second, independent
  interpreter as a cross-check, not just one interpreter vs Rust.
- Watch via inotify instead of polling, if a light dependency
  justifies it.
