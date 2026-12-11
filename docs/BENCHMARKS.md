# Forge Zero benchmarks — real numbers, this machine

Measured on this VM (4 CPUs, ~7.8 GB RAM, Rust 1.100.1,
`cargo build --release -j1`, binary `target/release/forge`).
Numbers vary a few percent run to run; the tables below are one full
`forge demo` run and one separate `forge bench` run the same day.
Latest version first (v0.7.0); older versions below for comparison.

## v0.7.0 (for loops, break/continue/return, +=, char literals)

4-CPU Linux VM, Rust 1.97, binary 4,016,760 bytes (4.0 MB). Likely a
different host CPU than the v0.6.0 run: the compiled column is
unchanged, but hand-written Rust is 1.5–3x faster here, so opt/hand
went from 2–5x to 3.5–14x. The new syntax does not change the code
`forge bench` compiles.

```
function   arg                     interpreted    optimized hand-written   speedup   opt/hand
fib        25                         95.41 ms     561.8 us     155.5 us    169.8x      3.61x
sum        10000                       2.51 ms       6.9 us       660 ns    365.2x     10.41x
is_prime   7919                        19.6 us       208 ns       134 ns     94.2x      1.55x
float_sum  1000                       211.4 us       2.2 us       160 ns     97.6x     13.53x
float_mean 10, 20, 30, 40               456 ns       110 ns         0 ns      4.1x       NaNx
str_len    hello forge zero             274 ns        99 ns         0 ns      2.8x       NaNx
concat_len hello , forge                510 ns       134 ns        30 ns      3.8x      4.47x
arr_total  [1, 2, 3, 4, 5, 6, …         426 ns       254 ns         7 ns      1.7x     36.29x
arr_mean   [1.5, 2.5, 3.5, 4.5]         368 ns       180 ns        10 ns      2.0x     18.00x
arr_sum_n  10                           3.0 us        90 ns         2 ns     32.9x     45.00x
hand-written = same algorithm, written by hand in Rust, with no limits. Compiled ForgeLang counts every call and loop
iteration against its step budget (so it cannot hang, and so the proof can compare step counts), which costs
a few ns per step and blocks some loop optimizations: opt/hand is the price of that guarantee.
```

`forge demo` section 8 now writes `words` with `for c in s`: 72 KB
of text, interpreted 16 ms, compiled 97 us (191x); the proof agreed
on 838 inputs, plus 171 where both engines failed the same way.

## v0.6.0 (agent loop) — `forge bench` and `forge demo` section 8

Same VM (4 CPUs), Rust 1.97, binary 3,982,600 bytes (4.0 MB).

Compiled code now carries a step budget, a recursion-depth limit and
a wall-clock check, and reports errors instead of aborting, so it is
slower relative to hand-written Rust than in v0.5.0 (fib: about 2.9x
here, was ~1.0x). That is deliberate: compiled agent code cannot run
forever or take the process down, and the proof compares step counts
between the interpreter and the compiled code. Tiny calls
(`float_mean`, `str_len`) are dominated by the per-call ABI cost
(argument marshalling, the budget struct, `catch_unwind`), ~100 ns.

```
function   arg                     interpreted    optimized hand-written   speedup   opt/hand
fib        25                        106.43 ms     609.0 us     208.8 us    174.7x      2.92x
sum        10000                       2.14 ms       7.0 us       1.4 us    307.2x      5.15x
is_prime   7919                        33.9 us       325 ns       136 ns    104.2x      2.39x
float_sum  1000                       221.8 us       2.2 us       519 ns     99.9x      4.28x
float_mean 10, 20, 30, 40               476 ns       116 ns         6 ns      4.1x     19.33x
str_len    hello forge zero             296 ns       103 ns         2 ns      2.9x     51.50x
concat_len hello , forge                524 ns       139 ns        34 ns      3.8x      4.09x
arr_total  [1, 2, 3, 4, 5, 6, …         435 ns       261 ns        25 ns      1.7x     10.44x
arr_mean   [1.5, 2.5, 3.5, 4.5]         363 ns       184 ns        23 ns      2.0x      8.00x
arr_sum_n  10                           4.8 us       135 ns         5 ns     35.5x     27.00x
hand-written = same algorithm, written by hand in Rust, with no limits. Compiled ForgeLang counts every call and loop
iteration against its step budget (so it cannot hang, and so the proof can compare step counts), which costs
a few ns per step and blocks some loop optimizations: opt/hand is the price of that guarantee.
```

The agent loop from `forge demo` (an agent's function, a 72 KB string,
auto-optimized once it got hot):

```
== 8. The agent loop (forge_eval): write, test, fix, get it compiled ==
-- attempt 1: ok=false
   compile error: 1 error in the source; nothing was defined
   error: compound assignment `+=` is not supported
    --> line 5, column 34
     |
   5 |     if c != 32 && prev == 32 { n += 1; }
     |                                  ^^
   hint: write it out: x = x + 1;
-- attempt 2: ok=false
   fn words(s: str) -> int
   PASS ("hello world") = 2 (expected 2)  [12 steps, 13.7 us, interpreter]
   FAIL ("  spaced   out  ") = 8 (expected 2)  [17 steps, 5.9 us, interpreter]
   FAIL ("") = 1 (expected 0)  [1 steps, 791 ns, interpreter]
   3 cases: 1 passed, 2 failed, 0 errors
   optimization: skipped (cases are failing; optimizing waits until they pass)
-- attempt 3: ok=true
   fn words(s: str) -> int
   PASS ("hello world") = 2 (expected 2)  [12 steps, 13.1 us, interpreter]
   PASS ("  spaced   out  ") = 2 (expected 2)  [17 steps, 8.2 us, interpreter]
   PASS ("") = 0 (expected 0)  [1 steps, 850 ns, interpreter]
   3 cases: 3 passed, 0 failed, 0 errors
   optimization: skipped (not hot yet: 22.1 us interpreted in this session, threshold 20.00 ms (use optimize: "always" to compile now))
-- big input, call 1: words(<71999 bytes>) = 12000 in 32.39 ms (interpreter); optimization: swapped
   proof: 838 inputs agreed (plus 171 where both engines failed the same way), 0 mismatches
   benchmark: interpreted 32.07 ms -> compiled 63.9 us (501.9x)
-- big input, call 2: words(<71999 bytes>) = 12000 in 168.5 us (compiled); optimization: already_optimized
```

## v0.5.0 — `forge demo` (final run, 2026-12-09)

Binary 3,644,072 bytes (3.6 MB, up from 3,505,368 in v0.4.0 — the
caps / cases / HTTP code, plus serde derive). 66 tests: 50 unit +
16 integration, all passing in 3 consecutive full runs.

```
Forge Zero 0.5.0 -- self-optimizing WASM sandbox for agents
Local only. Single binary. No cloud. No network.

== 1. WASM sandbox ==
guest hello: result=99 export=main boot=0.15 ms fuel_used=124/1000000 logs=[42] kv={3: 99}
examples/hello.wat: result=99 boot=0.02 ms
examples/hello_str.wat: str_result=Some("hello from forge") logs_str=["hello from forge"] str_kv={"greeting": "from wasm"} boot=0.12 ms
-- loop bomb (infinite loop guest, fuel=10_000) --
killed as designed: out of fuel (guest trapped: all fuel consumed by WebAssembly)

== 2. ForgeLang profiler (tree-walking interpreter) ==
function            calls          total     avg/call
fib                 65673      694.55 ms      10.6 us
sum                     2        6.41 ms      3.21 ms
float_sum               1       651.7 us     651.7 us
is_prime                2       307.4 us     153.7 us
gcd                     4        13.5 us       3.4 us
arr_sum_n               1        11.3 us      11.3 us
arr_total               1         1.8 us       1.8 us
float_mean              1         1.6 us       1.6 us
str_len                 1         902 ns       902 ns
Hottest function: fib

== 3. Self-optimizer: proof before hot-swap (fib) ==
proof: tested=1008 inputs (1000+ deterministic + edge + large), mismatches=0
swapped: true  before=198.01 ms  after=404.5 us  speedup=489.5x  bench_arg=[25]
rust source: /home/hatch/workspace/forge-zero/.forge/opt/forge-zero-opt-11816-0/fib.rs
compiled lib: /home/hatch/workspace/forge-zero/.forge/opt/forge-zero-opt-11816-0/libfib.so
after hot-swap, fib(25) = 75025 (optimized=true)

== 3b. v0.3: float / string / array optimization ==
float_sum: proof tested=1008 mismatches=0 swapped=true speedup=376.0x  float_sum(1000) = 500500.0 (optimized=true)
str_len: proof tested=1006 mismatches=0 swapped=true speedup=4.2x  str_len(hello forge zero) = 16 (optimized=true)
arr_total: proof tested=1003 mismatches=0 swapped=true speedup=1.9x  arr_total([1, 2, 3, 4, 5, 6, …) = 55 (optimized=true)

== 4. Benchmark: interpreter vs optimized ==
function   arg                     interpreted    optimized hand-written   speedup   opt/hand
fib        25                        217.04 ms     405.2 us     395.7 us    535.7x      1.02x
sum        10000                       7.08 ms       2.8 us       2.7 us   2548.0x      1.02x
is_prime   7919                        70.9 us       330 ns       348 ns    215.0x      0.95x
float_sum  1000                       727.0 us       1.8 us       2.1 us    406.2x      0.86x
float_mean 10, 20, 30, 40               1.5 us       158 ns         6 ns      9.4x     26.33x
str_len    hello forge zero             607 ns       132 ns         5 ns      4.6x     26.40x
concat_len hello , forge                788 ns       277 ns        80 ns      2.8x      3.46x
arr_total  [1, 2, 3, 4, 5, 6, …         685 ns       518 ns        34 ns      1.3x     15.24x
arr_mean   [1.5, 2.5, 3.5, 4.5]         588 ns       249 ns        25 ns      2.4x      9.96x
arr_sum_n  10                           9.8 us        90 ns        11 ns    108.6x      8.18x
hand-written = same algorithm, written by hand in Rust. opt/hand near 1.0 means the generated code is as fast as hand-written Rust.

== 5. MCP + KV + watch (v0.4) ==
Run `forge serve` and send JSON-RPC over stdio.
Tools: forge_run, forge_run_multi, forge_run_cases, forge_profile, forge_optimize, forge_bench, forge_list_functions, forge_kv_get, forge_kv_set, forge_kv_list, forge_kv_get_num, forge_kv_set_num
Try: forge kv set hello world && forge kv get hello && forge kv list
Try: forge kv set-num 3 99 && forge kv get-num 3
Try: forge watch examples/fib.forge --once

== 6. WASM -> ForgeLang bridge (v0.4) ==
bridge: fib optimized, proof tested=1008 mismatches=0 swapped=true
bridge guest: result=0 logs=[55, 5050, 21] logs_str=[] (fib(10)=55, sum(100)=5050, gcd(1071,462)=21)

== 7. Safe code runner (v0.5): caps, multi-guest, cases ==
cases: 4 passed, 0 failed (fib cases via WASM guest)
Try: forge run examples/fs.wat --caps examples/caps.json
Try: forge run-multi examples/hello.wat examples/bridge.wat
Try: forge run examples/case_runner.wat --cases examples/bridge_cases.json

Demo done. Try: forge run examples/bridge.wat | forge bench | forge optimize --fn sum
```

Separate `forge bench` run the same day:

```
function   arg                     interpreted    optimized hand-written   speedup   opt/hand
fib        25                        203.85 ms     403.4 us     340.1 us    505.3x      1.19x
sum        10000                       8.33 ms       2.8 us       2.8 us   3007.8x      1.00x
is_prime   7919                        65.5 us       344 ns       283 ns    190.5x      1.22x
float_sum  1000                       754.9 us       1.7 us       1.7 us    436.8x      1.02x
float_mean 10, 20, 30, 40               1.1 us        76 ns         6 ns     14.5x     12.67x
str_len    hello forge zero             2.2 us       110 ns         5 ns     20.2x     22.00x
concat_len hello , forge                836 ns       271 ns        79 ns      3.1x      3.43x
arr_total  [1, 2, 3, 4, 5, 6, …         617 ns       211 ns        34 ns      2.9x      6.21x
arr_mean   [1.5, 2.5, 3.5, 4.5]         578 ns       201 ns        24 ns      2.9x      8.38x
arr_sum_n  10                          10.6 us        91 ns        11 ns    116.9x      8.27x
hand-written = same algorithm, written by hand in Rust. opt/hand near 1.0 means the generated code is as fast as hand-written Rust.
```

v0.5 demos, same day, release binary:

- `forge run examples/fs.wat --caps examples/caps.json`:
  result 16, logs [16], logs_str ["hello from guest"], file
  `examples/guest-data/out.txt` contains "hello from guest".
  Without `--caps` the same guest returns -1.
- `forge run-multi examples/hello.wat examples/bridge.wat`:
  guest 0 result 99 logs [42] kv {3: 99}; guest 1 logs
  [55, 5050, 21]; "2 guests, 0 failed".
- `forge run examples/case_fib.wat --cases examples/fib_cases.json`:
  4 passed, 0 failed. Bridge cases: 4 passed, 0 failed. A
  deliberately wrong expectation (fib(10) = 56) fails with
  exit code 1.
- `forge run examples/rust-guest/guest.wasm`: result 99,
  logs [42], kv {3: 99}, export `run`, 494-byte wasm.

## v0.4.0 — `forge demo` (final run, 2026-12-09)

```
Forge Zero 0.4.0 -- self-optimizing WASM sandbox for agents
Local only. Single binary. No cloud. No network.

== 1. WASM sandbox ==
guest hello: result=99 export=main boot=0.17 ms fuel_used=124/1000000 logs=[42] kv={3: 99}
examples/hello.wat: result=99 boot=0.03 ms
examples/hello_str.wat: str_result=Some("hello from forge") logs_str=["hello from forge"] str_kv={"greeting": "from wasm"} boot=0.12 ms
-- loop bomb (infinite loop guest, fuel=10_000) --
killed as designed: out of fuel (guest trapped: all fuel consumed by WebAssembly)

== 2. ForgeLang profiler (tree-walking interpreter) ==
function            calls          total     avg/call
fib                 65673      936.11 ms      14.3 us
sum                     2        9.33 ms      4.66 ms
float_sum               1       941.4 us     941.4 us
is_prime                2       425.5 us     212.8 us
gcd                     4        24.1 us       6.0 us
arr_sum_n               1        15.2 us      15.2 us
float_mean              1         2.5 us       2.5 us
arr_total               1         2.2 us       2.2 us
str_len                 1         962 ns       962 ns
Hottest function: fib

== 3. Self-optimizer: proof before hot-swap (fib) ==
proof: tested=1008 inputs (1000+ deterministic + edge + large), mismatches=0
swapped: true  before=194.63 ms  after=409.5 us  speedup=475.3x  bench_arg=[25]
rust source: /home/hatch/workspace/forge-zero/.forge/opt/forge-zero-opt-20204-0/fib.rs
compiled lib: /home/hatch/workspace/forge-zero/.forge/opt/forge-zero-opt-20204-0/libfib.so
after hot-swap, fib(25) = 75025 (optimized=true)

== 3b. v0.3: float / string / array optimization ==
float_sum: proof tested=1008 mismatches=0 swapped=true speedup=403.0x  float_sum(1000) = 500500.0 (optimized=true)
str_len: proof tested=1006 mismatches=0 swapped=true speedup=4.7x  str_len(hello forge zero) = 16 (optimized=true)
arr_total: proof tested=1003 mismatches=0 swapped=true speedup=3.1x  arr_total([1, 2, 3, 4, 5, 6, …) = 55 (optimized=true)

== 4. Benchmark: interpreter vs optimized ==
function   arg                     interpreted    optimized hand-written   speedup   opt/hand
fib        25                        198.38 ms     411.2 us     409.9 us    482.5x      1.00x
sum        10000                       7.20 ms       2.8 us       2.7 us   2550.1x      1.05x
is_prime   7919                        66.3 us       383 ns       352 ns    173.2x      1.09x
float_sum  1000                       664.9 us       1.8 us       1.6 us    367.4x      1.11x
float_mean 10, 20, 30, 40               1.1 us        76 ns         6 ns     14.2x     12.67x
str_len    hello forge zero             626 ns       132 ns         5 ns      4.7x     26.40x
concat_len hello , forge                768 ns       261 ns        79 ns      2.9x      3.30x
arr_total  [1, 2, 3, 4, 5, 6, …         739 ns       819 ns        33 ns      0.9x     24.82x
arr_mean   [1.5, 2.5, 3.5, 4.5]         576 ns       202 ns       124 ns      2.9x      1.63x
arr_sum_n  10                          10.3 us        91 ns        11 ns    113.1x      8.27x
hand-written = same algorithm, written by hand in Rust. opt/hand near 1.0 means the generated code is as fast as hand-written Rust.

== 5. MCP + KV + watch (v0.4) ==
Run `forge serve` and send JSON-RPC over stdio.
Tools: forge_run, forge_profile, forge_optimize, forge_bench, forge_list_functions, forge_kv_get, forge_kv_set, forge_kv_list, forge_kv_get_num, forge_kv_set_num
Try: forge kv set hello world && forge kv get hello && forge kv list
Try: forge kv set-num 3 99 && forge kv get-num 3
Try: forge watch examples/fib.forge --once

== 6. WASM -> ForgeLang bridge (v0.4) ==
bridge: fib optimized, proof tested=1008 mismatches=0 swapped=true
bridge guest: result=0 logs=[55, 5050, 21] logs_str=[] (fib(10)=55, sum(100)=5050, gcd(1071,462)=21)

Demo done. Try: forge run examples/bridge.wat | forge bench | forge optimize --fn sum
```

## v0.4.0 — `forge bench` (separate run, same day)

```
function   arg                     interpreted    optimized hand-written   speedup   opt/hand
fib        25                        192.78 ms     412.3 us     406.1 us    467.6x      1.02x
sum        10000                       7.31 ms       2.9 us       2.8 us   2517.3x      1.05x
is_prime   7919                        69.7 us       344 ns       331 ns    202.8x      1.04x
float_sum  1000                       732.2 us       1.9 us       1.6 us    392.8x      1.13x
float_mean 10, 20, 30, 40               1.1 us       220 ns         6 ns      4.8x     36.67x
str_len    hello forge zero             513 ns       109 ns         5 ns      4.7x     21.80x
concat_len hello , forge                1.1 us       493 ns        79 ns      2.3x      6.24x
arr_total  [1, 2, 3, 4, 5, 6, …         612 ns       219 ns        33 ns      2.8x      6.64x
arr_mean   [1.5, 2.5, 3.5, 4.5]         577 ns       202 ns        26 ns      2.9x      7.77x
arr_sum_n  10                          11.8 us        91 ns        11 ns    129.7x      8.27x
hand-written = same algorithm, written by hand in Rust. opt/hand near 1.0 means the generated code is as fast as hand-written Rust.
```

## What v0.4 changed

- **Binary size**: 5,944,600 bytes (v0.3.0, clean build 2m38s) ->
  3,505,368 bytes (v0.4.0, clean build 2m21s), a 41% reduction
  (2,439,232 bytes saved), from profile changes only. The final
  incremental rebuild after the last source change is 3,505,432
  bytes (64 bytes of added strings); both are ~3.5 MB:
  `strip = true`, `lto = "fat"`, `codegen-units = 1` in
  `Cargo.toml`. No dependencies removed. The fat-LTO build did not
  get slower on this VM (2m21s vs 2m38s; run-to-run variance
  dominates at this size). The 6 MiB budget in the test suite
  (`release_binary_stays_under_6mb`) now has real headroom.
- **Bridge**: `forge run examples/bridge.wat` logs `[55, 5050, 21]`
  (fib(10), sum(100), gcd(1071,462)); demo section 6 optimizes
  fib first (proof 1008/0, swapped) and the guest's fib(10) then
  goes through the compiled version with the same result.
- **Second oracle**: fib/sum/is_prime proofs now also check the
  compiled version against an independent iterative Rust reference.
  Same deterministic inputs, two checkers. No change to the
  headline numbers — the oracle agrees with the interpreter on
  every proof input.
- **Proof domain**: `forge optimize --fn is_prime_from` reports
  `tested=1030, skipped=6, mismatches=0, swapped=true`, before
  175.7 us -> after 408 ns, 430.6x. The 6 skipped inputs are the
  d=0 edge cases where the interpreter returns "division by zero";
  they are counted, not silently dropped.
- Sandbox boot is unchanged (0.12–0.17 ms in this run). The
  interpreter and generated-code times are unchanged within noise
  vs v0.3 (fib ~195 ms -> ~410 us, opt/hand 1.00–1.02x). The
  sub-microsecond rows are still noise-dominated (see the v0.3
  note below); arr_total's 0.9x speedup and 24.82x opt/hand in
  this demo run are timer noise at ~800 ns, not a regression —
  the separate bench run the same day shows arr_total at 2.8x /
  6.64x.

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
- Binary size: 5.6 MB in v0.2 (`ls -lh target/release/forge`), up
  from 5.4 MB in v0.1 (new KV/watch/bench code). A single binary
  with wasmi + clap + serde_json inside. v0.4 shrank it to
  3,505,368 bytes with strip + fat LTO (see "What v0.4 changed"
  above); no dependencies were removed.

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
