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
for the latest release (falling back to v0.6.0 if the Releases API is
unreachable), and installs to `$HOME/.local/bin` (no sudo). Windows:
download `forge-windows-x86_64.zip` from the Releases page and put
`forge.exe` on your PATH.

To test the installer without a real release yet:

```sh
sh install.sh --from-file ./forge-linux-x86_64.tar.gz
# or: FORGE_INSTALL_FROM_FILE=./forge-linux-x86_64.tar.gz sh install.sh
```

## v0.7.0 (2026-12-11, tag `v0.7.0` — not yet tagged)

ForgeLang accepts the code models write by habit, so fewer
`forge_eval` round trips go to fixing syntax.

- `for i in 0..n { }`, `for i in 0..=n { }`, `for x in xs { }`, and
  `for c in s { }` over the bytes of a string (as ints). The bounds
  or the array are evaluated once; one step per iteration, as for
  `while`.
- `loop { }`, `break`, `continue`, and early `return` (`return e;`,
  or `return;` for 0). A returned value is converted to the declared
  return type, as the body's value is.
- Compound assignment: `x += e`, `-=`, `*=`, `/=`, `%=`, also on
  array elements (`xs[i] += 1`). `s += t` appends in place.
- Char literals: `'a'`, `'\n'`, `'\''` and friends are ints (the byte
  value), so they compare with `code(s, i)` and `for c in s`.
- Comparing values of different kinds with `==` / `!=` (a str with a
  number, say) is now a type error with a hint, instead of `false`.
  This catches `substr(s, i, 1) == 'a'`. Such comparisons are not
  compiled.
- All of the above compile to Rust and are proven like everything
  else: same values, same step counts. `return` compiles to a labeled
  block break, so the call depth is restored after an early return.
- New hints for `i++`, `range(n)`, `s.len()` / `xs.push(x)`,
  `break 5`, and multi-character `'abc'` literals. The MCP server's
  ForgeLang cheat sheet and SKILL.md describe the new syntax.
- The demo's agent loop now stumbles on `s.len()` (attempt 1) and a
  logic bug (attempt 2) before passing.

Also in this release (cleanup for new users):

- Compiled libraries are written to the per-user cache dir
  (`~/.cache/forge-zero/opt` on Linux, `~/Library/Caches/forge-zero/opt`
  on macOS, `%LOCALAPPDATA%\forge-zero\opt` on Windows) or
  `$FORGE_OPT_DIR`, instead of `.forge/opt/` in the current directory.
- `forge eval` no longer prints an empty `proof: 0 inputs` line when
  no proof ran.
- MIT `LICENSE` file; internal docs moved to `docs/`; README rewritten
  for new users.

## v0.6.0 (2026-12-09, tag `v0.6.0`, released)

The agent loop: an agent with only `forge serve` can write a function,
test it, fix it from the errors, and get it compiled, in one tool.

- `forge_eval` MCP tool and `forge eval` CLI: define ForgeLang
  functions (they persist for the session), run them on `args` or
  `cases` (`expect` / `expect_error`), get per-case results, and have
  hot functions (20 ms interpreted, cases passing) proven and
  compiled automatically (`optimize: auto | always | never`).
- Interpreter budget: step limit, recursion depth limit, wall-clock
  timeout, string and array size limits. Runaway agent code returns
  `step_limit` / `depth_limit` / `timeout` / `size_limit` errors
  instead of hanging or overflowing the stack.
- Errors an agent can act on: compile errors with line, column, the
  source line, a caret and a hint (`+=`, `return`, `for`, `'x'`,
  unknown names with "did you mean", arity); runtime errors with kind,
  a call trace and a hint. The parser no longer turns bad syntax
  into `0`.
- Language: `xs[i] = v`, string builtins `code`, `chr`, `substr`,
  `find`, `true`/`false`, `//` comments, `let x: T`, any number of
  parameters. `s = s + t` and `xs = push(xs, x)` append in place, and
  variables are no longer copied when indexed or passed to builtins
  (linear instead of quadratic loops).
- Compiled code: any signature, including str and array parameters
  and returns, through a generic C ABI; errors (division by zero,
  out of bounds, budget) unwind inside the library and come back as
  errors instead of aborting the host; step counts match the
  interpreter exactly. Nested calls from interpreted code use
  compiled callees.
- Proof: the caller's cases plus 1000 seeded, type-driven inputs
  (edge values, random values, mutations of the caller's inputs);
  values and step counts must match, and errors in both engines
  count as agreement. Reproducible with `seed`. A failed attempt is
  not retried until the code changes. Compiled functions are dropped
  when they or a callee are redefined.
- MCP: tool failures are results with `isError: true`; `forge_run`,
  `forge_run_multi`, `forge_run_cases` take inline WAT (`source`) and
  call the session's functions through the bridge; `forge_profile`
  reports session usage; `forge_list_functions` gives signatures;
  `initialize` returns usage instructions.
- Generated Rust is compiled as edition 2021.

## v0.5.0 (2026-12-09, tag `v0.5.0`, released)

- Capability manifest: `forge run guest.wat --caps caps.json` — scoped fs (`host.fs_read` / `host.fs_write`, one allowed dir), env allow-list (`host.env_get`), plain-HTTP fetch for listed hostnames only (`host.http_fetch`, no TLS yet).
- Compiled WASM from Rust: `examples/rust-guest` builds to `wasm32-unknown-unknown` and runs (result 99, logs [42]).
- Multi-guest: `forge run-multi a.wat b.wat`, each guest isolated (own KV, fuel, memory).
- Test cases: `forge run guest.wat --cases cases.json`, pass/fail per case, exit 1 on failure.
- 66 tests passing (50 unit + 16 integration). Binary 3.6 MB.
- The `watch_once_optimizes` flake is fixed (see docs/V1_PLAN.md).

## v0.4.0 (2026-12-09, tag `v0.4.0`, released — Latest at the time)

What changed vs v0.3.0 (numbers copied from docs/BENCHMARKS.md, same machine):

- Persistent numeric KV: `forge kv set-num 3 99` / `forge kv get-num 3`,
  same `.forge/kv.json` as string KV (two-section format; old flat
  files migrate on load). Sandbox numeric KV is persistent with
  `--persistent-kv`, in-memory otherwise.
- WASM → ForgeLang bridge: guests import `host.forge_call` to call
  ForgeLang functions (compiled if hot-swapped, interpreted
  otherwise). `examples/bridge.wat` logs `[55, 5050, 21]`; `forge
  demo` section 6 covers it.
- Smaller binary: 5,944,600 -> 3,505,368 bytes (41% smaller) from
  `strip = true`, `lto = "fat"`, `codegen-units = 1`. No
  dependencies removed. Clean build 2m21s (was 2m38s).
- Second proof oracle for fib/sum/is_prime (independent iterative
  Rust reference). Proof now reports skipped inputs: `forge optimize
  --fn is_prime_from` gives tested=1030, skipped=6, mismatches=0.
- 10 MCP tools (added `forge_kv_get_num`, `forge_kv_set_num`).
- 50 tests passing (39 unit + 11 integration). `forge bench`:
  fib 193 ms -> 412 us, 468x, opt/hand 1.02x.

## v0.2.0 (2026-12-08, tag `v0.2.0`)

What changed vs v0.1.0 (numbers copied from docs/BENCHMARKS.md, same machine):

- String support for guests and KV: `host.log_str`, `kv_put_str`,
  `kv_get_str`, `main_str` string return. New example
  `examples/hello_str.wat` returns `"hello from forge"`.
- Persistent file-backed KV: `.forge/kv.json`, `forge kv set/get/list`,
  `forge run --persistent-kv` / `FORGE_PERSISTENT_KV=1`.
- `forge watch` with auto-optimization (`--once` for a single cycle).
- Benchmarks: `forge bench` now has a hand-written Rust column.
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
