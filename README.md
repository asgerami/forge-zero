# Forge Zero

**A self-optimizing WASM sandbox for agents. One binary, local only, no cloud.**

Run untrusted agent code in a sandbox. Forge finds the hot function, rewrites it to Rust, proves the rewrite matches on 1000+ inputs, and hot-swaps it live — only if the proof passes.

## Try it

```bash
curl -fsSL https://raw.githubusercontent.com/asgerami/forge-zero/main/install.sh | sh
forge demo
```

That installs `forge 0.5.0` to `$HOME/.local/bin`, no sudo, no Rust needed. Then `forge demo` runs the whole story in a few seconds: a sandbox guest, a loop-bomb killed by fuel, fib optimized with proof, a benchmark table, and an agent writing, fixing and getting a function compiled through `forge_eval`.

Or download your platform from [Releases](https://github.com/asgerami/forge-zero/releases):
`forge-linux-x86_64.tar.gz` · `forge-macos-arm64.tar.gz` · `forge-windows-x86_64.zip`

## For agents: write, test, fix, get it compiled — one tool

`forge serve` is an MCP server. Its main tool, `forge_eval`, takes ForgeLang source plus test cases and returns per-case results. If something is wrong, it tells the agent exactly what:

```jsonc
// forge_eval {"source": "fn words(s: str) -> int = { ... n += 1; ... }", "cases": [{"args": ["hello world"], "expect": 2}]}
{"ok": false, "stage": "compile", "errors": [{"line": 5, "column": 34,
  "message": "compound assignment `+=` is not supported", "hint": "write it out: x = x + 1;"}]}

// fixed, but a logic bug: each case shows result vs expect
{"ok": false, "summary": {"cases": 3, "passed": 1, "failed": 2},
 "results": [{"args": ["  spaced   out  "], "result": 8, "expect": 2, "passed": false}, ...]}

// runtime errors come with a call trace and a hint
{"error": {"kind": "depth_limit", "message": "recursion depth exceeded (limit 2000)",
  "trace": ["down(-1995)", "down(-1994)", ...], "hint": "recursion went too deep; check the base case, ..."}}

// correct, and once the function is hot (20 ms interpreted) it is proven and compiled
{"ok": true, "optimization": {"status": "swapped",
  "proof": {"passed_inputs": 838, "both_failed": 171, "mismatches": 0, "seed": 1311768467463790320},
  "benchmark": {"interpreted": "32.39 ms", "compiled": "72.7 us", "speedup": 445.4}}}
```

Functions stay defined for the server's lifetime, can call each other, and are used by WASM guests through `host.forge_call`. Nothing the agent writes can hang or crash the host: every call has a step budget, a recursion limit, a wall-clock timeout and size limits, in the interpreter and in compiled code alike. The compiled version must give identical results and step counts to the interpreter on the agent's own cases plus 1000 seeded, type-driven inputs before it is swapped in. A compiled function is dropped automatically when it, or a function it calls, is redefined.

The same thing from the shell:

```bash
forge eval examples/words.forge --cases examples/words_cases.json
forge eval -e 'fn sq(n: int) -> int = n * n' --args '[7]' --json
```

## What it does

- **Sandbox:** WASM guests run with fuel limits, a 16 MiB memory limit, and a small host allow-list. No filesystem, no network, no environment access.
- **Profile:** ForgeLang functions are timed, hottest first.
- **Prove, then swap:** the hot function is transpiled to Rust, compiled, and tested against the interpreter on 1000+ inputs. Any mismatch, no swap.
- **Bridge:** a WASM guest can call a ForgeLang function through `host.forge_call`, and get the optimized version after a hot-swap.
- **Capabilities:** a run can be given a manifest (`--caps caps.json`) allowing one directory for fs, listed hostnames for plain HTTP, and listed env vars. Without it, no fs, no network, no env.
- **Multi-guest and cases:** run several guests in one process, each with its own KV (`forge run-multi`), and run a guest against test cases (`forge run guest.wat --cases cases.json`).

```bash
forge run examples/hello.wat
forge run examples/fs.wat --caps examples/caps.json   # scoped fs: write/read ./examples/guest-data only
forge run examples/rust-guest/guest.wasm              # Rust guest compiled to wasm32
forge run-multi examples/hello.wat examples/bridge.wat
forge run examples/case_fib.wat --cases examples/fib_cases.json
forge run examples/bridge.wat        # guest calls fib(10), sum(100), gcd(1071,462)
forge profile
forge optimize --fn fib
forge bench                          # interpreted / optimized / hand-written Rust
forge kv set hello world && forge kv get hello
forge kv set-num 3 99 && forge kv get-num 3
forge watch examples/fib.forge --once
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}' | forge serve
```

Optimizing needs `rustc` on PATH (without it, `forge_eval` still runs everything in the interpreter and says optimization is unavailable). Everything else — run, demo, bench, kv, serve — works without Rust.

## ForgeLang

A small, strict language for the functions Forge runs and optimizes: `int` (64-bit, wrapping), `float`, `str`, and arrays `[T]`, any number of parameters, any of them as return values. Blocks end in their value; `if` is an expression; `while` is the loop.

```forge
fn fib(n: int) -> int = if n < 2 { n } else { fib(n - 1) + fib(n - 2) }

fn isort(xs: [int]) -> [int] = {
  let i = 1;
  while i < len(xs) {
    let x = xs[i]; let j = i - 1;
    while j >= 0 && xs[j] > x { xs[j + 1] = xs[j]; j = j - 1; }
    xs[j + 1] = x;
    i = i + 1;
  }
  xs
}

fn caesar(s: str, k: int) -> str = {
  let out = ""; let i = 0;
  while i < len(s) {
    let c = code(s, i);
    out = out + if c >= 97 && c <= 122 { chr((c - 97 + k) % 26 + 97) } else { substr(s, i, 1) };
    i = i + 1;
  }
  out
}
```

Builtins: `len`, `push`, `sum_arr`, `mean_arr`, `abs`, `min`, `max`, `int`, `float`, `str`, and for strings (byte-indexed) `code`, `chr`, `substr`, `find`. Mistakes are compile errors with a line, column and hint (unknown names come with "did you mean"), not silent zeros. See `examples/words.forge`, `examples/v03.forge` and `examples/bridge.wat`.

## Numbers

From `forge bench` on this machine (4 CPUs, Rust 1.97), current `main` branch. Binary 4.0 MB, sandbox boot 0.06 ms.

| function | interpreted | compiled | hand-written | speedup |
|---|---|---|---|---|
| fib(25) | 106 ms | 609 us | 209 us | 175x |
| sum(10000) | 2.14 ms | 7.0 us | 1.4 us | 307x |
| float_sum(1000) | 222 us | 2.2 us | 519 ns | 100x |
| `words` on 72 KB of text (from `forge demo`) | 32 ms | 73 us | — | 445x |

Speedup is interpreter vs compiled Rust; the interpreter is a plain tree-walker. The hand-written column is the same algorithm in Rust with no limits. Compiled ForgeLang is 2–5x slower than that because it counts every call and loop iteration against the step budget, which is what makes it impossible for agent code to hang the host and lets the proof compare step counts. Full output and caveats: [BENCHMARKS.md](BENCHMARKS.md).

## Build from source

```bash
curl https://sh.rustup.rs -sSf | sh -s -- -y --profile minimal
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --release   # use -j1 if memory is tight
./target/release/forge demo
```

Tests: `cargo test -j1` — 66 tests, 50 unit + 16 integration.

## Docs

- [BENCHMARKS.md](BENCHMARKS.md) — real benchmark output
- [RELEASES.md](RELEASES.md) — release notes and asset names
- [RELEASE_CHECKLIST.md](RELEASE_CHECKLIST.md) — how releases are made
- `skills/forge-zero/SKILL.md` — using Forge Zero from an agent, including its 13 MCP tools

## Roadmap

- v0.6 Agent API: `forge serve --http`, Python and JavaScript clients, MCP parity
- ForgeLang: `for` loops, maps, structs; shrinking of proof counterexamples
- `forge watch` via inotify instead of polling every 500 ms
