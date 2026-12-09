# Releases

Prebuilt `forge` binaries are published as GitHub Release assets when a
`v*` tag is pushed (see `.github/workflows/release.yml`).

## Asset names (exact)

| Asset | Platform |
|---|---|
| `forge-linux-x86_64.tar.gz` | Linux x86_64 — contains `forge` at the tarball top level |
| `forge-macos-arm64.tar.gz` | macOS Apple Silicon — contains `forge` at the tarball top level |
| `forge-windows-x86_64.zip` | Windows x86_64 — contains `forge.exe` at the zip top level |

Install with no Rust needed:

```sh
curl -fsSL https://raw.githubusercontent.com/asgerami/forge-zero/main/install.sh | sh
```

That detects Linux/macOS + x86_64/arm64, downloads the matching asset
for the latest release (falling back to v0.2.0 if the Releases API is
unreachable), and installs to `$HOME/.local/bin` (no sudo). Windows:
download `forge-windows-x86_64.zip` from the Releases page and put
`forge.exe` on your PATH.

To test the installer without a real release yet:

```sh
sh install.sh --from-file ./forge-linux-x86_64.tar.gz
# or: FORGE_INSTALL_FROM_FILE=./forge-linux-x86_64.tar.gz sh install.sh
```

## v0.2.0 (2026-12-08, tag `v0.2.0` — pending, see RELEASE_CHECKLIST.md)

What changed vs v0.1.0 (numbers copied from BENCHMARKS.md, same machine):

- String support for guests and KV: `host.log_str`, `kv_put_str`,
  `kv_get_str`, `main_str` string return. New example
  `examples/hello_str.wat` returns `"hello from forge"`.
- Persistent file-backed KV: `.forge/kv.json`, `forge kv set/get/list`,
  `forge run --persistent-kv` / `FORGE_PERSISTENT_KV=1`.
- `forge watch` with auto-optimization (`--once` for a single cycle).
- Honest benchmarks: `forge bench` now has a hand-written Rust column.
  fib(25): 283 ms interpreted -> 585 us optimized -> 541 us
  hand-written, speedup 484x, opt/hand 1.08x, proof 1008 inputs,
  0 mismatches. sum(10000): 2206x, opt/hand 0.50x. is_prime(7919):
  214x, opt/hand 1.16x. The speedup is interpreter-vs-compiled-Rust;
  the interpreter is deliberately slow, so read opt/hand, not the
  headline speedup, as the claim about generated code quality.
- 22 tests passing (16 unit + 6 integration). v0.1's integration
  tests were silently skipping; fixed in v0.2 so they actually run.
- Clean build: 0 warnings, `cargo fmt --check` and
  `cargo clippy --all-targets -- -D warnings` clean, wasmi migrated
  to `instantiate_and_start`.
- CI via GitHub Actions (`.github/workflows/ci.yml`).
- 8 MCP tools (added `forge_kv_get`, `forge_kv_set`, `forge_kv_list`).
- Binary 5.6 MB (was 5.4 MB in v0.1), sandbox boot 0.12–0.27 ms.
- The fib headline speedup fell from ~1734x in v0.1 to ~480x in
  v0.2 because the interpreter got ~2.4x faster (no-clone fix);
  the optimized time is unchanged (~590 us).

## v0.1.0 (2026-12-08, commit 6064e48)

First working version: WASM microkernel sandbox (wasmi, fuel,
16 MiB limit, host allow-list), ForgeLang interpreter + Rust
transpiler, proof-before-hot-swap (1008 inputs), MCP server,
`forge demo / bench / profile / optimize / run / serve`.
fib(25): 688 ms interpreted -> 397 us optimized, 1734x, proof
1008 inputs, 0 mismatches. Binary 5.4 MB, sandbox boot 0.16 ms.
11 tests (6 integration tests were silently skipping — see v0.2.0).
