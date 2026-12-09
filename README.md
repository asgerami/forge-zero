# Forge Zero

**A self-optimizing WASM sandbox for agents. One binary, local only, no cloud.**

Run untrusted agent code in a sandbox. Forge finds the hot function, rewrites it to Rust, proves the rewrite matches on 1000+ inputs, and hot-swaps it live — only if the proof passes.

## Try it

```bash
curl -fsSL https://raw.githubusercontent.com/asgerami/forge-zero/main/install.sh | sh
forge demo
```

That installs `forge 0.4.0` to `$HOME/.local/bin`, no sudo, no Rust needed. Then `forge demo` runs the whole story in a few seconds: a sandbox guest, a loop-bomb killed by fuel, fib optimized with proof, and a benchmark table.

Or download your platform from [Releases](https://github.com/asgerami/forge-zero/releases):
`forge-linux-x86_64.tar.gz` · `forge-macos-arm64.tar.gz` · `forge-windows-x86_64.zip`

## What it does

- **Sandbox:** WASM guests run with fuel limits, a 16 MiB memory limit, and a small host allow-list. No filesystem, no network, no environment access.
- **Profile:** ForgeLang functions are timed, hottest first.
- **Prove, then swap:** the hot function is transpiled to Rust, compiled, and tested against the interpreter on 1000+ inputs. Any mismatch, no swap.
- **Bridge:** a WASM guest can call a ForgeLang function through `host.forge_call`, and get the optimized version after a hot-swap.

```bash
forge run examples/hello.wat
forge run examples/bridge.wat        # guest calls fib(10), sum(100), gcd(1071,462)
forge profile
forge optimize --fn fib
forge bench                          # interpreted / optimized / hand-written Rust
forge kv set hello world && forge kv get hello
forge kv set-num 3 99 && forge kv get-num 3
forge watch examples/fib.forge --once
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}' | forge serve
```

Optimizing needs `rustc` on PATH. Everything else — run, demo, bench, kv, serve — works without Rust.

## ForgeLang

A small typed language for the functions Forge optimizes. Ints, floats, strings, arrays, up to 4 args.

```forge
fn fib(n) = if n < 2 { n } else { fib(n-1) + fib(n-2) }
fn sum(n) = { let s = 0; let i = 1; while i <= n { s = s + i; i = i + 1; } s }
fn float_sum(n: int) -> float = { let s = 0.0; let i = 1; while i <= n { s = s + i; i = i + 1; } s }
fn str_len(s: str) -> int = len(s)
fn arr_total(a: [int]) -> int = sum_arr(a)
```

See `examples/v03.forge` and `examples/bridge.wat`.

## Numbers

From `forge demo`, v0.4.0, this machine. Binary 3.5 MB, sandbox boot 0.17 ms.

| function | interpreted | optimized | hand-written | speedup |
|---|---|---|---|---|
| fib(25) | 198 ms | 411 us | 410 us | 483x |
| float_sum(1000) | 665 us | 1.8 us | 1.6 us | 367x |

Speedup is interpreter vs compiled Rust — the interpreter is deliberately slow. The hand-written column is there so you can see the generated code is about as fast as hand-written Rust for the same algorithm. Full output and caveats: [BENCHMARKS.md](BENCHMARKS.md).

## Build from source

```bash
curl https://sh.rustup.rs -sSf | sh -s -- -y --profile minimal
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --release   # use -j1 if memory is tight
./target/release/forge demo
```

Tests: `cargo test -j1` — 50 tests, 39 unit + 11 integration.

## Docs

- [BENCHMARKS.md](BENCHMARKS.md) — real benchmark output
- [RELEASES.md](RELEASES.md) — release notes and asset names
- [RELEASE_CHECKLIST.md](RELEASE_CHECKLIST.md) — how releases are made
- `skills/forge-zero/SKILL.md` — using Forge Zero from an agent, including its 10 MCP tools

## Roadmap

- Property-based proof, with a second independent interpreter as a cross-check
- `forge watch` via inotify instead of polling every 500 ms
