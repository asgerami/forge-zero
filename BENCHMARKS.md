# Forge Zero benchmarks — real numbers, this machine

Measured 2026-12-08 on this VM (4 CPUs, ~7.8 GB RAM, Rust 1.100.1,
`cargo build --release -j1`, binary `target/release/forge`, 5.6 MB).
Numbers vary a few percent run to run; the tables below are one full
`forge demo` run and one separate `forge bench` run the same day.

## v0.2.0 — `forge demo` (final run)

```
Forge Zero 0.2.0 -- self-optimizing WASM sandbox for agents
Local only. Single binary. No cloud. No network.

== 1. WASM sandbox ==
guest hello: result=99 export=main boot=0.18 ms fuel_used=124/1000000 logs=[42] kv={3: 99}
examples/hello.wat: result=99 boot=0.08 ms
examples/hello_str.wat: str_result=Some("hello from forge") logs_str=["hello from forge"] str_kv={"greeting": "from wasm"} boot=0.12 ms
-- loop bomb (infinite loop guest, fuel=10_000) --
killed as designed: out of fuel (guest trapped: all fuel consumed by WebAssembly)

== 2. ForgeLang profiler (tree-walking interpreter) ==
function            calls          total     avg/call
fib                 65673         1.07 s      16.3 us
is_prime_from          88       13.80 ms     156.8 us
sum                     2        8.00 ms      4.00 ms
is_prime                1       296.1 us     296.1 us
gcd                     4        12.9 us       3.2 us
Hottest function: fib

== 3. Self-optimizer: proof before hot-swap (fib) ==
proof: tested=1008 inputs (1000+ deterministic + edge + large), mismatches=0
swapped: true  before=269.95 ms  after=585.9 us  speedup=460.8x  bench_arg=[25]
rust source: /tmp/forge-zero-opt/fib.rs
compiled lib: /tmp/forge-zero-opt/libfib.so
after hot-swap, fib(25) = 75025 (optimized=true)

== 4. Benchmark: interpreter vs optimized vs hand-written Rust ==
function   arg         interpreted    optimized hand-written   speedup   opt/hand
fib        [25]          282.90 ms     584.6 us     540.6 us    483.9x      1.08x
sum        [10000]         8.10 ms       3.7 us       7.3 us   2206.0x      0.50x
is_prime   [7919]         153.2 us       717 ns       616 ns    213.6x      1.16x
hand-written = same algorithm, written by hand in Rust. opt/hand near 1.0 means the generated code is as fast as hand-written Rust.
```

## v0.2.0 — `forge bench` (separate run, same day)

```
function   arg         interpreted    optimized hand-written   speedup   opt/hand
fib        [25]          284.53 ms     593.8 us     538.1 us    479.2x      1.10x
sum        [10000]         8.23 ms       3.7 us       7.4 us   2207.2x      0.51x
is_prime   [7919]         200.1 us       690 ns       617 ns    289.9x      1.12x
hand-written = same algorithm, written by hand in Rust. opt/hand near 1.0 means the generated code is as fast as hand-written Rust.
```

## What these numbers mean

- The speedup column is **interpreter vs compiled Rust**, and the
  interpreter is deliberately slow (HashMap env, boxed AST,
  per-call profiling). It is a real speedup over the system Forge
  actually runs, not a claim that Forge beats hand-written Rust.
- The new **hand-written** column is the check: the same
  algorithm (recursive fib, loop sum, trial-division prime test)
  written by hand in Rust, compiled with the same `rustc -O`.
  - fib (the only function big enough to measure reliably, ~550 us):
    opt/hand is 1.08–1.10x. The generated code is essentially as
    fast as hand-written Rust for the same algorithm.
  - sum / is_prime are sub-10 us per call, so the numbers are
    dominated by call overhead (registry Mutex + FFI for the
    optimized path, a match dispatch for the hand-written path)
    and timer noise: opt/hand wanders between 0.44x and 3.51x
    across runs (an earlier run showed is_prime at 3.51x). Do not
    read a 2x difference at 700 ns as a real algorithmic gap.
- v0.2 vs v0.1: the fib interpreter time fell from ~688 ms to
  ~283 ms, because v0.2 stopped cloning the whole function
  definition on every recursive interpreter call. The optimized
  time is unchanged (~590 us). So the headline interpreter speedup
  fell from ~1734x to ~480x — the interpreter got less slow, the
  generated code did not get slower. That is reported here rather
  than hidden.
- Boot time is the sandbox boot (Engine + compile + instantiate +
  first call setup), measured inside `forge run`: 0.12–0.27 ms for
  the hello / hello_str guests. Well under the 1000 ms target.
- Proof cost: the fib proof (1008 inputs) takes ~1–2 s in the
  release demo, because the interpreter is slow on fib. That cost
  is paid once per optimize, not per call.
- Binary size: 5.6 MB (`ls -lh target/release/forge`), up from
  5.4 MB in v0.1 (new KV/watch/bench code). A single binary with
  wasmi + clap + serde_json inside. Shrinking it (strip, LTO,
  fewer deps) is on the roadmap.

## v0.1.0 numbers (for comparison, same machine, 2026-12-08)

`forge demo` (6.98 s wall): fib(25) 688 ms interpreted -> 397 us
optimized, 1734x, proof 1008 inputs, 0 mismatches, swapped.
sum(10000): 1656x. is_prime(7919): 1322x. Binary 5.4 MB, sandbox
boot 0.16 ms. No hand-written column existed in v0.1.

## How to reproduce

```bash
export PATH="$HOME/.cargo/bin:$PATH"
cd forge-zero
cargo build --release -j1
./target/release/forge demo
./target/release/forge bench
./target/release/forge optimize --fn sum
./target/release/forge optimize --fn is_prime
./target/release/forge watch examples/fib.forge --once
```

## v0.3.0 — `forge demo` (final run, 2026-12-09)

```
Forge Zero 0.3.0 -- self-optimizing WASM sandbox for agents
Local only. Single binary. No cloud. No network.

== 1. WASM sandbox ==
guest hello: result=99 export=main boot=0.32 ms fuel_used=124/1000000 logs=[42] kv={3: 99}
examples/hello.wat: result=99 boot=0.04 ms
examples/hello_str.wat: str_result=Some("hello from forge") logs_str=["hello from forge"] str_kv={"greeting": "from wasm"} boot=0.17 ms
-- loop bomb (infinite loop guest, fuel=10_000) --
killed as designed: out of fuel (guest trapped: all fuel consumed by WebAssembly)

== 2. ForgeLang profiler (tree-walking interpreter) ==
function            calls          total     avg/call
fib                 65673      734.22 ms      11.2 us
sum                     2        6.54 ms      3.27 ms
float_sum               1       666.2 us     666.2 us
is_prime                2       295.7 us     147.8 us
gcd                     4        15.0 us       3.7 us
arr_sum_n               1        12.4 us      12.4 us
arr_total               1         2.2 us       2.2 us
float_mean              1         1.9 us       1.9 us
str_len                 1         982 ns       982 ns
Hottest function: fib

== 3. Self-optimizer: proof before hot-swap (fib) ==
proof: tested=1008 inputs (1000+ deterministic + edge + large), mismatches=0
swapped: true  before=190.85 ms  after=342.9 us  speedup=556.6x  bench_arg=[Int(25)]
rust source: /tmp/forge-zero-opt/fib.rs
compiled lib: /tmp/forge-zero-opt/libfib.so
after hot-swap, fib(25) = 75025 (optimized=true)

== 3b. v0.3: float / string / array optimization ==
float_sum: proof tested=1008 mismatches=0 swapped=true speedup=375.5x  float_sum(1000) = 500500.0 (optimized=true)
str_len: proof tested=1006 mismatches=0 swapped=true speedup=4.6x  str_len(hello forge zero) = 16 (optimized=true)
arr_total: proof tested=1003 mismatches=0 swapped=true speedup=2.4x  arr_total([1, 2, 3, 4, 5, 6, …) = 55 (optimized=true)

== 4. Benchmark: interpreter vs optimized ==
function   arg                     interpreted    optimized hand-written   speedup   opt/hand
fib        25                        227.01 ms     371.6 us     405.6 us    610.8x      0.92x
sum        10000                       6.83 ms       2.8 us       4.4 us   2447.3x      0.64x
is_prime   7919                        65.0 us       340 ns       275 ns    191.1x      1.24x
float_sum  1000                       692.6 us       2.1 us       1.6 us    325.8x      1.33x
float_mean 10, 20, 30, 40               1.3 us        73 ns         6 ns     18.2x     12.17x
str_len    hello forge zero             550 ns       150 ns         5 ns      3.7x     30.00x
concat_len hello , forge                789 ns       279 ns        90 ns      2.8x      3.10x
arr_total  [1, 2, 3, 4, 5, 6, …         693 ns       555 ns        42 ns      1.2x     13.21x
arr_mean   [1.5, 2.5, 3.5, 4.5]         572 ns       231 ns        48 ns      2.5x      4.81x
arr_sum_n  10                          11.4 us        86 ns        11 ns    132.5x      7.82x
hand-written = same algorithm, written by hand in Rust. opt/hand near 1.0 means the generated code is as fast as hand-written Rust.

== 5. MCP + KV + watch (v0.3) ==
Run `forge serve` and send JSON-RPC over stdio.
Tools: forge_run, forge_profile, forge_optimize, forge_bench, forge_list_functions, forge_kv_get, forge_kv_set, forge_kv_list
Try: forge kv set hello world && forge kv get hello && forge kv list
Try: forge watch examples/fib.forge --once

Demo done. Try: forge run examples/hello_str.wat | forge bench | forge optimize --fn sum
```

## v0.3.0 — `forge bench` (separate run, same day)

```
function   arg                     interpreted    optimized hand-written   speedup   opt/hand
fib        25                        193.26 ms     349.6 us     411.7 us    552.8x      0.85x
sum        10000                       6.57 ms       2.7 us       2.8 us   2395.2x      1.00x
is_prime   7919                        64.9 us       333 ns       304 ns    194.9x      1.10x
float_sum  1000                       646.0 us       1.7 us       1.6 us    373.4x      1.08x
float_mean 10, 20, 30, 40               1.1 us        72 ns         6 ns     14.6x     12.00x
str_len    hello forge zero             526 ns       116 ns         5 ns      4.5x     23.20x
concat_len hello , forge                787 ns       340 ns        88 ns      2.3x      3.86x
arr_total  [1, 2, 3, 4, 5, 6, …         571 ns       262 ns        42 ns      2.2x      6.24x
arr_mean   [1.5, 2.5, 3.5, 4.5]         3.1 us       224 ns        48 ns     13.7x      4.67x
arr_sum_n  10                           9.7 us        86 ns        11 ns    113.2x      7.82x
hand-written = same algorithm, written by hand in Rust. opt/hand near 1.0 means the generated code is as fast as hand-written Rust.
```

## What v0.3 changed

- ForgeLang is now typed: floats, strings, arrays, up to 4 args.
  New functions in the bench: float_sum(1000) 693 us -> 2.1 us,
  326x, opt/hand 1.33x; float_mean 18x (but see the noise note
  below); str_len 3.7x; concat_len 2.8x; arr_total 1.2x;
  arr_mean 2.5x; arr_sum_n 133x.
- The reliable opt/hand comparisons are the ones big enough to
  measure: fib 0.92x and float_sum 1.33x. The sub-microsecond
  functions (float_mean ~73 ns, str_len ~150 ns, arr_total
  ~555 ns, arr_mean ~231 ns optimized) are dominated by
  registry Mutex + FFI + string/array buffer-copy overhead and
  by timer noise — their hand-written times (5–90 ns) are
  below what `Instant` measures reliably at 1000 reps. Their
  opt/hand of 5–30x does NOT mean the generated code is 30x
  slower; it means the measurement is mostly overhead. The
  speedup column (interpreter vs optimized) for those functions
  is likewise small (1–5x) because the interpreter is already
  fast on a trivial operation. Do not quote those rows as
  performance claims.
- is_prime(104729) is back: v0.3 made is_prime iterative, so
  the default profile set includes it again (2 calls, ~300 us
  total in the demo), and the optimizer proof still spot-checks
  it. The recursive is_prime_from helper still recurses ~324
  levels, and is exercised in tests on a 64 MiB stack thread.
- Binary grew 5.6 MB -> 5.7 MB (new types/codegen). Sandbox boot
  0.32 ms in this run (0.12–0.27 ms in v0.2; run-to-run noise,
  still far under the 1000 ms target).
- Proof is exact Value equality, including floats: every float
  the language computes from the tested inputs is deterministic
  (integer-valued sums, quarters, means of .5 fractions), so
  `==` is the right check. A function whose float result
  differed in the last bit would be rejected, not swapped.
