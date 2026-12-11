# Forge Zero skill

Use Forge Zero when an agent needs to run untrusted code safely, or to
make a hot function faster without changing what it computes.

## What it is

Forge Zero is a single local binary (`forge`, v0.7.0). It has three
halves:

1. A WASM microkernel sandbox (wasmi, pure Rust). Guests run with
   fuel metering, a 16 MiB memory limit, and no filesystem, network,
   or env access. Host allow-list only: `host.log`, `host.kv_get`,
   `host.kv_put` (numeric KV), plus string I/O (`host.log_str`,
   `host.kv_put_str`, `host.kv_get_str`), a `main_str` string return,
   and the ForgeLang bridge `host.forge_call` (see below).
   Capability manifests (`--caps caps.json`) add: scoped fs
   (`host.fs_read` / `host.fs_write`, one allowed dir only),
   env (`host.env_get`, listed names only), and plain-HTTP fetch
   (`host.http_fetch`, listed hostnames only, no TLS yet). Without
   a manifest, no fs, no network, no env.
2. ForgeLang, a small strict language an agent can write functions
   in (int/float/str/arrays, any arity, any return type), with a
   self-optimizer. Every call is budgeted (steps, recursion depth,
   wall clock, string/array size), so agent code cannot hang or
   crash the host. Hot functions are transpiled to Rust, compiled
   with `rustc -O` to a cdylib, proven by differential testing
   (the caller's cases plus 1000 seeded, type-driven inputs; results
   and step counts must match the interpreter), and only then
   hot-swapped in live. `forge_eval` / `forge eval` is the one-call
   loop: define, test, read errors, fix, get compiled.
3. Persistent KV (`.forge/kv.json` in the CWD, or
   `$FORGE_KV_PATH`) — strings and numbers — and `forge watch`,
   which polls a ForgeLang file and auto-optimizes hot functions
   on change.

## Install

No Rust needed for install or for most commands:

```sh
curl -fsSL https://raw.githubusercontent.com/asgerami/forge-zero/main/install.sh | sh
forge --version   # forge 0.7.0
```

Installs to `$HOME/.local/bin` (no sudo). Windows: download
`forge-windows-x86_64.zip` from GitHub Releases and put `forge.exe`
on PATH. `forge optimize` / `forge watch` still need `rustc` on PATH
at optimize time; `forge run`, `forge demo`, `forge bench`, `forge kv`,
and `forge serve` do not. To test the installer without a real
release: `sh install.sh --from-file ./forge-linux-x86_64.tar.gz`.
Build from source instead: `cargo build --release -j1`, then
`./target/release/forge demo`. Release notes: `RELEASES.md`. Compiled libraries go to
`~/.cache/forge-zero/opt` (or `$FORGE_OPT_DIR`); old ones are pruned
after an hour.

## The forge_eval loop (start here)

To write a function and know it works, call the `forge_eval` MCP tool
(or `forge eval` on the CLI) with `source` and `cases`:

```json
{"source": "fn words(s: str) -> int = { ... }",
 "cases": [{"args": ["hello world"], "expect": 2},
           {"args": [""], "expect": 0},
           {"args": ["x"], "expect_error": "out of bounds"}]}
```

Read the answer by `ok` and `stage`:

- `"stage": "compile"`: `errors[]` has `line`, `column`, `message`,
  `hint`; nothing was defined. Fix and resend.
- `"stage": "request"` / `"input"`: the call itself was malformed
  (unknown function, wrong arg count, an arg JSON cannot be a value).
- otherwise `results[]` has, per case, `result` vs `expect` and
  `passed`, or `error` with `kind` (`runtime`, `type`, `step_limit`,
  `depth_limit`, `timeout`, `size_limit`), `message`, `trace` (the
  innermost calls) and `hint`. `next` says what to do.
- `optimization.status`: `skipped` (not hot yet, or cases failing),
  `swapped` (proven and compiled; `proof` and `benchmark` say how),
  `rejected` (the compiled version disagreed on some input; the
  interpreter keeps running it, `proof.examples` shows the input),
  `unsupported` (a construct the code generator does not compile;
  `reason` says which), `compile_failed` (a Forge bug; the
  interpreter keeps running), `unavailable` (no rustc), `not_retried`.
  `optimize: "always"` compiles now; `"never"` turns it off.

Functions persist for the server's lifetime: later calls can pass
just `function` + `args`, and later sources can call earlier
functions. Redefining a function drops its compiled version and those
of its callers. Big arguments and results are previewed, not echoed.

## When to use it

- Run a `.wat` / `.wasm` guest you do not trust: `forge run examples/hello.wat`
- Run a string guest: `forge run examples/hello_str.wat`
- Run a guest that calls ForgeLang functions: `forge run examples/bridge.wat`
  (calls `fib(10)`, `sum(100)`, `gcd(1071, 462)` via `host.forge_call`)
- Run a guest with capabilities: `forge run examples/fs.wat --caps examples/caps.json`
  (fs allowed dir is `./examples/guest-data` in that file)
- Run a Rust guest compiled to WASM: `forge run examples/rust-guest/guest.wasm`
  (build it with `cd examples/rust-guest && cargo build --release --target wasm32-unknown-unknown`; entry point is `run`, not `main`)
- Run several guests, each isolated: `forge run-multi examples/hello.wat examples/bridge.wat`
- Run a guest against test cases: `forge run examples/case_fib.wat --cases examples/fib_cases.json`
  (bridge version: `forge run examples/case_runner.wat --cases examples/bridge_cases.json`)
- Find the hot function: `forge profile`
- Make it fast, with proof: `forge optimize --fn fib`
- Float / string / array functions, with proof: `forge optimize --fn float_sum`, `--fn str_len`, `--fn arr_total`, `--fn float_mean` (4 args), `--fn arr_mean`
- Mixed-type demo program: `forge profile --file examples/v03.forge`, `forge optimize --fn float_sum --file examples/v03.forge`
- See the whole story: `forge demo`
- Compare against hand-written Rust: `forge bench`
- Remember a string across runs: `forge kv set hello world`,
  `forge kv get hello`, `forge kv list`
- Remember a number across runs: `forge kv set-num 3 99`,
  `forge kv get-num 3` (same `.forge/kv.json`)
- Let a guest use the persistent store: `forge run guest.wat --persistent-kv`
- Auto-optimize on file change: `forge watch examples/fib.forge --once`
  (or without `--once` to keep watching; poll 500 ms, Ctrl-C to stop)
- Drive it from another agent over stdio MCP: `forge serve`
- Write and test a function in one step: `forge eval examples/words.forge --cases examples/words_cases.json`

## String I/O protocol

Strings live in the guest's linear memory (exported as `"memory"`).
Pass a string to a host function as `(ptr, len)`; max 1 MiB, UTF-8
lossy, bounds-checked by the host. To return a string, export
`main_str` as `() -> i64` packing `(len << 32) | ptr`; the host
reads `memory[ptr..ptr+len]`. `host.kv_get_str` returns bytes
written, `-1` if the key is missing, `-2` if the output buffer is
too small. See `examples/hello_str.wat`.

## WASM → ForgeLang bridge protocol

A guest imports `host.forge_call(name_ptr, name_len, args_ptr,
args_count) -> i64` to call a ForgeLang function by name. The name
is a UTF-8 string in guest memory; the args are `args_count`
little-endian i64 values at `args_ptr` (max 1024 args, int args
only). The call dispatches through the host's registry (compiled
version if hot-swapped, interpreter otherwise). The return is the
i64 result, or the bit pattern of an f64 result (`f64::to_bits` as
i64). Unknown function, wrong arg count, or a string/array result
returns `i64::MIN` and logs the error on the host. See
`examples/bridge.wat` and the README section.

## Capabilities

A run may be given a manifest: `forge run guest.wat --caps caps.json`.

```json
{"fs": {"allowed_dir": "./examples/guest-data", "read": true, "write": true},
 "network": {"allowed_hosts": ["example.com"]},
 "env": {"allowed": ["FORGE_MODE"]}}
```

Every section is optional; anything not listed is denied. Host
functions: `host.fs_read(path_ptr, path_len, out_ptr, out_cap) ->
i32` (bytes written, -1 denied/missing, -2 buffer too small),
`host.fs_write(path_ptr, path_len, data_ptr, data_len) -> i32`
(bytes written, -1 denied/error), `host.env_get` (same codes as
`kv_get_str`), `host.http_fetch(url_ptr, url_len, out_ptr, out_cap)
-> i32` (body bytes, -1 host not allowed, -2 not plain `http://`,
-3 connect/read error, -4 body too big). Paths are relative and
must stay inside the allowed dir — `..` escapes and absolute
paths return -1. See `examples/fs.wat` and `examples/caps.json`.

Test cases: `forge run guest.wat --cases cases.json`, with
`{"function": "fib", "cases": [{"args": [10], "expect": 55}]}`.
Case args are seeded into the guest KV (arg i at key i, count at
key 100, function name in string KV under `"__function__"`).
See `examples/case_fib.wat` and `examples/case_runner.wat`.
Multi-guest: `forge run-multi a.wat b.wat` — each guest gets its
own KV namespace, fuel, and memory.

## Safety rules (do not skip these)

- NEVER run untrusted WASM outside the sandbox. `forge run` is the
  only entry point. Do not use wasmtime, node, or a raw WASM runtime
  to run the same guest.
- NEVER hot-swap without proof. `forge optimize` already refuses to
  swap on any mismatch. If it reports `swapped: false`, keep the
  interpreter version and investigate the mismatch examples.
- NEVER widen the host allow-list for a guest. No filesystem, no
  network, no env except through a `--caps` manifest, and only
  the one allowed dir / listed hosts / listed env names in it.
  If a guest needs a new host call, that is a design change,
  not a quick edit.
- Treat optimized code as untrusted until the proof passes, even
  though Forge generated it. The proof is the trust boundary.
- Persistent KV is host-side only. A guest can only touch it through
  `kv_put` / `kv_get` / `kv_put_str` / `kv_get_str`, and only when
  the host enabled persistent mode. A guest never sees the file path.

## ForgeLang cheat sheet

```
fn fib(n: int) -> int = if n < 2 { n } else { fib(n - 1) + fib(n - 2) }
fn mean(xs: [int]) -> float = if len(xs) == 0 { 0.0 } else { float(sum_arr(xs)) / len(xs) }
fn isort(xs: [int]) -> [int] = {
  for i in 1..len(xs) {
    let x = xs[i]; let j = i - 1;
    while j >= 0 && xs[j] > x { xs[j + 1] = xs[j]; j -= 1; }
    xs[j + 1] = x;
  }
  xs
}
fn vowels(s: str) -> int = { let n = 0; for c in s { if c == 'a' || c == 'e' || c == 'i' || c == 'o' || c == 'u' { n += 1; } } n }
fn first_neg(xs: [int]) -> int = { for i in 0..len(xs) { if xs[i] < 0 { return i; } } -1 }
fn after(s: str, sep: str) -> str = { let i = find(s, sep); if i < 0 { "" } else { substr(s, i + len(sep), len(s)) } }
```

- Types: `int` (i64, wrapping arithmetic), `float`, `str`, `[T]`.
  Annotate parameters and returns; an unannotated one is dynamic in
  the interpreter and compiles as `int` (write `-> float` etc. to
  get a compiled float/str/array return). `true`/`false` are 1/0.
- A block `{ stmt; stmt; expr }` evaluates to its last expression.
  Statements: `let x = e;`, `x = e;`, `x += e;` (and `-= *= /= %=`,
  also on `xs[i]`), `xs[i] = e;`, `while c { ... }`, `loop { ... }`,
  `for i in 0..n { ... }` (`0..=n` includes `n`), `for x in xs { ... }`,
  `for c in s { ... }` (each byte as an int), `break;`, `continue;`,
  `return e;`. `if c { a } else { b }` is an expression.
- A char literal `'a'` is an int, its byte value, so it compares with
  `code(s, i)` and `for c in s`; `chr(c)` turns one back into a str.
  Comparing a str with a number (`substr(s, i, 1) == 'a'`) is a type
  error, not `false`.
- Not supported: methods (`len(s)`, not `s.len()`), `++`, closures,
  maps, structs (the compiler says so, with a hint).
- Operators: `+ - * / % == != < <= > >= && || !`; int/float mix
  promotes to float; `str + str` concatenates; `/` and `%` by zero
  are runtime errors.
- Builtins: `len`, `push(xs, x)` (`xs = push(xs, x)` appends in
  place), `sum_arr`, `mean_arr`, `abs`, `min`, `max`, `int`, `float`,
  `str`; strings are byte-indexed: `code(s, i)`, `chr(n)`,
  `substr(s, start, count)` (clamped), `find(s, sub)` (-1 if absent).
- Limits per top-level call (defaults): 100M steps (a step is a call
  or a loop iteration), depth 2000, 10 s, 16 MiB strings, 4M-element
  arrays. `forge_eval` takes `max_steps` and `timeout_ms`.

## MCP tools

`forge_eval`, `forge_run`, `forge_run_multi`, `forge_run_cases`,
`forge_profile`, `forge_optimize`, `forge_bench`,
`forge_list_functions`, `forge_kv_get`, `forge_kv_set`,
`forge_kv_list`, `forge_kv_get_num`, `forge_kv_set_num` (13 tools).
All take JSON args and return real data from the sandbox / profiler
/ optimizer / KV store, not canned strings. A tool that cannot run
(bad arguments, unknown function, unparsable WAT) returns a result
with `isError: true` and `{"error": "..."}`. `forge_run`,
`forge_run_multi` and `forge_run_cases` take inline WAT text in
`source` / `sources` instead of a file, and wire the ForgeLang bridge
to the session, so guests call the functions defined with
`forge_eval` (compiled ones when swapped). `forge_run` takes an
optional `caps` object (same shape as a caps file). `forge_profile`
reports the session's functions once `forge_eval` has run;
`forge_list_functions` gives signatures and which are compiled.

