# Forge Zero benchmarks — real numbers, this machine

Measured 2026-12-08 on this VM (4 CPUs, ~7.8 GB RAM, Rust 1.100.1,
`cargo build --release`, binary `target/release/forge`, 5.4 MB).
Commands: `./target/release/forge demo` and `./target/release/forge bench`.
Numbers vary a few percent run to run; the table below is one full
`forge demo` run, and the bench table below it is a separate
`forge bench` run the same day.

## `forge demo` (final run, 6.98 s wall)

```
== 1. WASM sandbox ==
guest hello: result=99 export=main boot=0.16 ms fuel_used=124/1000000 logs=[42] kv={3: 99}
examples/hello.wat: result=99 boot=0.03 ms
-- loop bomb (infinite loop guest, fuel=10_000) --
killed as designed: out of fuel (guest trapped: all fuel consumed by WebAssembly)

== 2. ForgeLang profiler (tree-walking interpreter) ==
function            calls          total     avg/call
fib                 65673         2.43 s      37.0 us
is_prime_from         411      708.49 ms      1.72 ms
sum                     2        4.85 ms      2.43 ms
is_prime                2        4.57 ms      2.28 ms
gcd                     4        23.4 us       5.8 us
Hottest function: fib

== 3. Self-optimizer: proof before hot-swap (fib) ==
proof: tested=1008 inputs (1000+ deterministic + edge + large), mismatches=0
swapped: true  before=688.43 ms  after=397.0 us  speedup=1734.1x  bench_arg=[25]
rust source: /tmp/forge-zero-opt/fib.rs
compiled lib: /tmp/forge-zero-opt/libfib.so
after hot-swap, fib(25) = 75025 (optimized=true)

== 4. Benchmark: interpreter vs optimized ==
function   arg               interpreted      optimized    speedup
fib        [25]                688.40 ms       398.7 us    1726.5x
sum        [10000]               4.54 ms         2.7 us    1656.4x
is_prime   [7919]               363.4 us         275 ns    1321.6x
```

## `forge bench` (separate run, same day)

```
function   arg               interpreted      optimized    speedup
fib        [25]                666.79 ms       397.2 us    1678.7x
sum        [10000]               4.87 ms         2.9 us    1687.0x
is_prime   [7919]               384.0 us         304 ns    1263.1x
```

## Individual `forge optimize` runs

```
sum:      proof tested=1008, mismatches=0, swapped=true,
          before=4.71 ms/call, after=2.8 us/call, speedup=1711.3x, sum(10000)=50005000
is_prime: proof tested=1008, mismatches=0, swapped=true,
          before=379.2 us/call, after=305 ns/call, speedup=1243.2x, is_prime(7919)=1
gcd (via MCP): proof tested=1039, mismatches=0, swapped=true,
          before=8.4 us/call, after=9 ns/call, speedup=935.4x
```

## What these numbers mean, honestly

- The speedup is **interpreter vs compiled Rust**, and the interpreter
  is deliberately slow (HashMap env, boxed AST, per-call profiling).
  It is a real speedup over the system Forge actually runs, not a
  claim that Forge beats hand-written Rust — the compiled code *is*
  plain Rust, so it is roughly as fast as hand-written Rust would be.
- Boot time is the sandbox boot (Engine + compile + instantiate +
  first call setup), measured inside `forge run`: 0.14–0.24 ms for
  the hello guest, 0.02–0.03 ms for the same guest loaded from
  `examples/hello.wat` on a warm run. Well under the 1000 ms target.
- Proof cost: the fib proof (1008 inputs) takes a few seconds in
  the debug test build and ~1–2 s in the release demo, because the
  interpreter is slow on fib. That cost is paid once per optimize,
  not per call.
- Binary size: 5.4 MB (`ls -lh target/release/forge`). Not 1.2 MB
  like sculta, but a single static-ish binary with wasmi + clap +
  serde_json inside. Shrinking it (strip, LTO, fewer deps) is on
  the roadmap, not claimed here.

## How to reproduce

```bash
export PATH="$HOME/.cargo/bin:$PATH"
cd forge-zero
cargo build --release -j1
./target/release/forge demo
./target/release/forge bench
./target/release/forge optimize --fn sum
./target/release/forge optimize --fn is_prime
```
