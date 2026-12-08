# Forge Zero

**A self-optimizing WASM sandbox for agents. Tiny WASM microkernel + live self-optimization + proof before hot-swap. Local only, single binary, no cloud.**

Run untrusted agent code in a sandbox that boots in milliseconds, find the hot function, rewrite it to Rust, prove the rewrite is identical on 1000+ inputs, and only then hot-swap it live — without restarting anything.

## Quickstart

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
./target/release/forge run examples/loop_bomb.wat --fuel 10000   # killed by fuel
./target/release/forge profile
./target/release/forge optimize --fn fib
./target/release/forge optimize --fn sum
./target/release/forge bench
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
forge (single binary, Rust)
├── src/sandbox.rs   WASM microkernel: wasmi, wat parsing, fuel,
│                    16 MiB memory limit (StoreLimits), host allow-list
│                    host.log / host.kv_get / host.kv_put only.
│                    No fs, no network, no env.
├── src/lang.rs      ForgeLang: tiny i64 expression language
│                    (fn, if, let, while, recursion, arithmetic).
│                    Tree-walking interpreter (deliberately slow)
│                    + transpiler to plain Rust.
├── src/profiler.rs  Per-function calls + inclusive wall time,
│                    hottest first.
├── src/optimizer.rs Proof + hot-swap. Transpile -> rustc -O
│                    --crate-type cdylib -> libloading -> Registry
│                    (Mutex<HashMap>). Proof: >=1000 deterministic
│                    inputs (seeded xorshift + edges) + large spot
│                    checks. Any mismatch => no swap, exit 2.
├── src/app.rs       Shared ForgeApp for CLI + MCP (one registry,
│                    so an optimize in one MCP call affects the next).
├── src/mcp.rs       JSON-RPC 2.0 over stdio: initialize, tools/list,
│                    tools/call. Tools: forge_run, forge_profile,
│                    forge_optimize, forge_bench, forge_list_functions.
└── src/main.rs      clap CLI: run, bench, profile, optimize, demo, serve.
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
`run` as `() -> i32`. Only these host imports exist:

```wat
(import "host" "log"    (func (param i32)))
(import "host" "kv_put" (func (param i32 i32)))
(import "host" "kv_get" (func (param i32) (result i32)))
```

KV keys are numeric (i32) in v0.1, namespaced per guest (fresh
HashMap per run). A guest importing anything else fails to
instantiate. See `examples/hello.wat`, `examples/counter.wat`,
`examples/loop_bomb.wat`.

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
  hand-written Rust. That is stated here so nobody misreads it.

## Benchmarks

See [BENCHMARKS.md](BENCHMARKS.md) for the full real output from this
machine. Summary from the final `forge demo` run, 2026-12-08:
binary 5.4 MB, sandbox boot 0.16 ms, demo wall 6.98 s.
fib(25): 688 ms interpreted -> 397 us optimized, 1734x, proof 1008 inputs,
0 mismatches, swapped. sum(10000): 1656x. is_prime(7919): 1322x.
Speedup is interpreter-vs-compiled-Rust (the interpreter is deliberately
slow); see BENCHMARKS.md for the honest caveat.

## Agent skill

`skills/forge-zero/SKILL.md` — when to use Forge Zero, how to run
guests, how to profile/optimize, and the safety rules: never run
untrusted WASM outside the sandbox, never swap without proof, never
widen the host allow-list for a guest.

## Limitations (v0.1, stated plainly)

- KV keys are numeric, not strings.
- Optimizer supports functions of arity 1–2 only.
- ForgeLang has no floats, strings, or arrays.
- Proof inputs are mostly small (see above); large inputs are spot
  checks, not exhaustive.
- `rustc` must be on PATH at optimize time: Forge shells out to
  `rustc -O --crate-type cdylib` to compile the generated Rust.
  That is a deliberate, documented dependency, not a hidden one.
- WASM guests are `() -> i32` only; no string passing through
  linear memory yet.
- The sandbox is a single-guest, single-process sandbox. No
  multi-tenant scheduling, no persistent KV across runs.
- Binary size and boot time are measured in BENCHMARKS.md; the
  sandbox boot itself is a few ms, the *process* start is dominated
  by the binary loading wasmi.

## Roadmap

- String KV keys via guest linear memory (with bounds checks).
- Arity N optimizer + float support in ForgeLang.
- Persistent, namespaced KV (SQLite, per-guest file, still no guest fs).
- `forge watch`: continuous profiling in a long-running process,
  auto-optimize when a function crosses a hot threshold.
- WASM guest → ForgeLang bridge: let a guest call an optimized
  ForgeLang function as a host function.
- Formal-ish proof: property-based inputs + a second, independent
  interpreter as a cross-check, not just one interpreter vs Rust.
