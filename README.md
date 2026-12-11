# Forge Zero

**A local sandbox where AI agents can run code safely, and where code that runs often gets compiled for speed, but only after a test proves the compiled version gives the same answers.**

One binary (`forge`), no cloud, no account. Use it from the command line, or plug it into Claude Code, Claude Desktop or any other MCP client so an agent can write, test and run code with it.

> **Status: experimental (v0.7).** It works and is tested, but the language is new and small, and the interfaces may change between versions. Linux x86_64 is tested the most; the macOS and Windows builds compile in CI but get less use. Please [open an issue](https://github.com/asgerami/forge-zero/issues) if something breaks.

## What it gives you

- **A WASM sandbox.** Run a `.wat` or `.wasm` program you don't trust. It gets a fuel limit (an infinite loop is stopped, not left hanging) and a 16 MiB memory limit. It can't touch files, the network or environment variables unless you grant them, one directory or hostname at a time.
- **ForgeLang, a small language for agents.** An agent writes a function, runs it against test cases, and gets back pass/fail per case or an error with a line, a column and a hint for fixing it. Every call has limits on steps, recursion depth, time and memory, so a bad function returns an error instead of freezing or crashing anything.
- **Compilation with a proof.** When a ForgeLang function gets hot, Forge translates it to Rust and compiles it. It then runs the compiled and interpreted versions side by side on your test cases plus 1000 generated inputs. Only if every answer matches does the compiled version replace the interpreted one; on functions that do real work it is typically 100–300x faster.

## Quick start

Install the latest release (Linux or macOS; installs to `~/.local/bin`, no sudo, no Rust needed):

```bash
curl -fsSL https://raw.githubusercontent.com/asgerami/forge-zero/main/install.sh | sh
```

On Windows, download `forge-windows-x86_64.zip` from [Releases](https://github.com/asgerami/forge-zero/releases) and put `forge.exe` on your PATH.

Check it works, then watch the whole tour (sandbox, a runaway loop being stopped, a function compiled after a proof, an agent fixing its own mistakes):

```bash
forge --version
forge demo
```

Compiling functions needs `rustc` on your PATH ([rustup.rs](https://rustup.rs)). Without it, everything still runs in the interpreter and Forge reports that compilation is unavailable.

## Use it from an AI agent (MCP)

`forge serve` is an [MCP](https://modelcontextprotocol.io) server over stdio.

**Claude Code:**

```bash
claude mcp add forge-zero -- forge serve
```

**Claude Desktop:** add this to `claude_desktop_config.json` (Settings → Developer → Edit Config), using the full path from `which forge`:

```json
{
  "mcpServers": {
    "forge-zero": { "command": "/home/you/.local/bin/forge", "args": ["serve"] }
  }
}
```

**Any other MCP client:** run `forge serve` as a stdio server.

Then ask the agent something like *"Use forge_eval to write a function that converts an integer to a Roman numeral, with tests."*

### The tools

| Tool | What it does |
|---|---|
| `forge_eval` | **Start here.** Define ForgeLang functions, run them on arguments or test cases, get per-case results or fixable errors, and get hot functions compiled. |
| `forge_list_functions` | Functions defined so far, with signatures and whether each is compiled. |
| `forge_profile` | Calls and time per function, hottest first. |
| `forge_optimize` | Prove and compile one function now, without waiting for it to get hot. |
| `forge_run` / `forge_run_multi` / `forge_run_cases` | Run WASM guests (inline WAT text or a file) in the sandbox, alone, several at once, or against test cases. |
| `forge_kv_get` / `forge_kv_set` / `forge_kv_list` / `forge_kv_get_num` / `forge_kv_set_num` | A small key-value store that persists in `.forge/kv.json` in the server's working directory. |
| `forge_bench` | Built-in benchmark: interpreted vs compiled vs hand-written Rust. |

Functions an agent defines stay defined until the server stops, can call each other, and can be called from WASM guests.

## Walkthrough: write, test, fix

`forge eval` on the command line is the same as the `forge_eval` tool. Here is a function with a mistake in it (`count.forge`):

```forge
fn count_words(s: str) -> int = {
  let n = 0; let prev = ' ';
  for i in 0..s.len() {
    let c = code(s, i);
    if c != ' ' && prev == ' ' { n += 1; }
    prev = c;
  }
  n
}
```

And some tests (`cases.json`):

```json
[{"args": ["hello world"], "expect": 2}, {"args": ["  spaced   out  "], "expect": 2}, {"args": [""], "expect": 0}]
```

```console
$ forge eval count.forge --cases cases.json
compile error: 1 error in the source; nothing was defined
error: unexpected character `.`
 --> line 3, column 16
  |
3 |   for i in 0..s.len() {
  |                ^
hint: there are no methods or fields: write len(s), not s.len(); push(xs, x), not xs.push(x); a[i] for indexing
```

After changing `s.len()` to `len(s)`:

```console
$ forge eval count.forge --cases cases.json --optimize always
defined: count_words
fn count_words(s: str) -> int
PASS ("hello world") = 2 (expected 2)  [12 steps, 26.8 us, interpreter]
PASS ("  spaced   out  ") = 2 (expected 2)  [17 steps, 7.2 us, interpreter]
PASS ("") = 0 (expected 0)  [1 steps, 683 ns, interpreter]
3 cases: 3 passed, 0 failed, 0 errors
optimization: swapped
  proof: 1011 inputs agreed, 0 failed in both engines, 0 mismatches (seed 1311768467463790320)
  benchmark ["  spaced   oput  "]: interpreted 6.4 us -> compiled 113 ns (56.2x)
```

`--optimize always` compiles right away. The default, `auto`, compiles a function once it has spent 20 ms in the interpreter and its cases pass. The benchmark uses the heaviest input from the proof, which can be a generated variation of one of yours; on tiny inputs like these the speedup is modest, and it grows with the work per call (see [Numbers](#numbers)). Add `--json` to see exactly what an agent receives. A wrong answer shows the result next to the expected value; a runtime error (division by zero, index out of bounds, recursion too deep, step limit) comes with a call trace and a hint.

## ForgeLang in two minutes

Types: `int` (64-bit, wrapping), `float`, `str`, and arrays like `[int]`, `[str]`, `[[int]]`. Functions take any number of parameters. A block's last expression is its value, and `if` is an expression. The syntax is close to Rust.

```forge
fn fib(n: int) -> int = if n < 2 { n } else { fib(n - 1) + fib(n - 2) }

fn insertion_sort(xs: [int]) -> [int] = {
  for i in 1..len(xs) {
    let x = xs[i]; let j = i - 1;
    while j >= 0 && xs[j] > x { xs[j + 1] = xs[j]; j -= 1; }
    xs[j + 1] = x;
  }
  xs
}

fn caesar(s: str, k: int) -> str = {
  let out = "";
  for c in s {                      // each byte, as an int
    if c >= 'a' && c <= 'z' { out += chr((c - 'a' + k) % 26 + 'a'); } else { out += chr(c); }
  }
  out
}

fn first_negative(xs: [int]) -> int = {
  for i in 0..len(xs) { if xs[i] < 0 { return i; } }
  -1
}
```

- Variables: `let x = 1;` or `let x: float = 1.0;`, then `x = e;`, `x += e;` (also `-=`, `*=`, `/=`, `%=`), and `xs[i] = v;` / `xs[i] += v;`. Booleans are `true` / `false` (stored as ints). Comments: `//`.
- Loops: `while c { }`, `loop { }`, `for i in 0..n { }` (`0..=n` includes `n`), `for x in xs { }`, and `for c in s { }` over the bytes of a string. `break`, `continue` and early `return` work as in Rust.
- Characters: `'a'` is an int, its byte value, so it compares with `code(s, i)` and the `c` of `for c in s`; `chr(c)` turns it back into a string. Comparing a string with a number is a type error rather than a silent `false`.
- Builtins: `len`, `push`, `sum_arr`, `mean_arr`, `abs`, `min`, `max`, the conversions `int`, `float`, `str`, and for strings (indexed by byte) `code`, `chr`, `substr`, `find`.
- Not supported: methods (`len(s)`, not `s.len()`), `++`, maps, structs, closures. The compiler points these out with a suggested rewrite.
- Default limits per call: 100 million steps, recursion depth 2000, 10 seconds, 16 MiB strings, 4 million array elements. `forge eval --max-steps` and `--timeout-ms` change them.

More examples: [`examples/words.forge`](examples/words.forge), [`examples/fib.forge`](examples/fib.forge), [`examples/v03.forge`](examples/v03.forge), and the 24 reference solutions in [`bench/agent/tasks.json`](bench/agent/tasks.json).

## Running WASM guests

```console
$ forge run examples/hello.wat
result: 99
export: main
boot: 0.45 ms
fuel: 124/1000000
logs: [42]
kv: {3: 99}
wall: 1.46 ms

$ forge run examples/loop_bomb.wat
error: out of fuel (guest trapped: all fuel consumed by WebAssembly)
```

A guest gets only what the host gives it: logging, a key-value store, string input/output, and `host.forge_call` to call ForgeLang functions (the compiled version once there is one). Everything else is off unless a capability manifest turns it on:

```json
{"fs": {"allowed_dir": "./examples/guest-data", "read": true, "write": true},
 "env": {"allowed": ["FORGE_MODE"]},
 "network": {"allowed_hosts": ["example.com"]}}
```

```bash
forge run examples/fs.wat --caps examples/caps.json        # file access inside ./examples/guest-data only
forge run-multi examples/hello.wat examples/bridge.wat     # several guests, each with its own memory, fuel and KV
forge run examples/case_fib.wat --cases examples/fib_cases.json
forge run examples/rust-guest/guest.wasm                   # Rust compiled to wasm32-unknown-unknown
```

The guest-side protocol (string I/O, the bridge, capabilities) is documented in [`skills/forge-zero/SKILL.md`](skills/forge-zero/SKILL.md).

## How safe is it?

- **WASM guests** run in [wasmi](https://github.com/wasmi-labs/wasmi), a pure-Rust interpreter, with fuel and memory limits and only the host functions listed above. This is the strongest boundary in Forge.
- **ForgeLang** is interpreted with step, depth, time and size limits. It has no I/O at all: no files, no network, no system calls.
- **Compiled ForgeLang** runs as native code inside the `forge` process. The code generated from your function is safe Rust (bounds-checked, no I/O) and keeps the same step limits; `unsafe` appears only in the small fixed wrapper that passes arguments across the library boundary. Panics are caught at that boundary and returned as errors. It is checked against the interpreter by testing (your cases plus 1000 seeded inputs, matching both results and step counts), not by a formal proof, so treat "proven" as "very well tested". If you don't want native code at all, use `optimize: "never"`.
- Forge is a local tool for a single user. It has not had a security audit; don't expose `forge serve` to people you don't trust.

## Numbers

From `forge bench` on a 4-CPU Linux VM with Rust 1.97, v0.7.0. Binary 4.0 MB, sandbox start 0.06 ms.

| function | interpreted | compiled | hand-written Rust | speedup |
|---|---|---|---|---|
| fib(25) | 82 ms | 596 us | 166 us | 138x |
| sum(10000) | 2.06 ms | 6.9 us | 658 ns | 297x |
| float_sum(1000) | 212 us | 2.2 us | 159 ns | 98x |
| `words` on 72 KB of text (from `forge demo`) | 16 ms | 97 us | — | 191x |

Speedup is compiled vs interpreted. Compiled ForgeLang is 3–15x slower than the same algorithm written by hand in Rust (the gap is largest on simple numeric loops, which hand-written Rust vectorizes), because it counts every call and loop iteration against the step limit; that is what lets the proof compare step counts and keeps compiled code from running forever. Full output: [docs/BENCHMARKS.md](docs/BENCHMARKS.md).

## Limitations

- ForgeLang is small (see above). It accepts most of what models write by habit (`for` loops, `+=`, early `return`), and the compiler's hints cover the rest, but expect an occasional fix-up round.
- Functions that take nested arrays (`[[int]]`) run in the interpreter but are not compiled yet.
- Compiling needs `rustc` on PATH and takes about a second per function.
- MCP over stdio only; no HTTP transport yet.
- Plain HTTP only for guest network access (no TLS).

## Command reference

| Command | What it does |
|---|---|
| `forge eval [FILE] [-e SRC] [--cases FILE] [--args JSON]` | Define, test and (when hot) compile ForgeLang functions |
| `forge serve` | MCP server over stdio |
| `forge run GUEST [--caps FILE] [--cases FILE] [--persistent-kv]` | Run a WASM guest in the sandbox |
| `forge run-multi A B ...` | Run several guests, each isolated |
| `forge profile` / `forge optimize --fn NAME` | Profile, or prove and compile, functions in a `.forge` file (`--file`) |
| `forge watch FILE [--once]` | Re-profile and compile hot functions whenever the file changes |
| `forge kv set/get/list/set-num/get-num` | The persistent key-value store |
| `forge bench` / `forge demo` | Benchmark table / guided tour |

`forge <command> --help` lists every option.

**Environment variables:** `FORGE_KV_PATH` (where the KV store lives, default `.forge/kv.json` in the current directory), `FORGE_PERSISTENT_KV=1` (guests use the persistent store), `FORGE_OPT_DIR` (where compiled libraries go, default `~/.cache/forge-zero/opt`; old ones are deleted after an hour), `RUSTC` (the compiler to use).

## Build from source

```bash
git clone https://github.com/asgerami/forge-zero && cd forge-zero
cargo build --release          # add -j1 if memory is tight
./target/release/forge demo
```

Run the checks CI runs:

```bash
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test -j1
```

Project layout:

| Path | Contents |
|---|---|
| `src/sandbox.rs`, `src/caps.rs` | WASM sandbox, host functions, capability manifests |
| `src/lang.rs` | ForgeLang parser, checker and interpreter |
| `src/codegen.rs`, `src/optimizer.rs` | Rust code generation, compiling, the proof, hot-swapping |
| `src/app.rs`, `src/eval.rs` | Session state and `forge_eval` |
| `src/mcp.rs` | The MCP server |
| `examples/` | Sample guests, ForgeLang programs, test cases |
| `bench/agent/` | A harness that measures how well a real model does with `forge_eval` on 24 tasks |
| `skills/forge-zero/SKILL.md` | Instructions for agents using Forge Zero |
| `docs/` | Benchmarks, release process, the 1.0 plan |

## More

- [RELEASES.md](RELEASES.md): release notes
- [docs/BENCHMARKS.md](docs/BENCHMARKS.md): full benchmark output
- [docs/V1_PLAN.md](docs/V1_PLAN.md): where this is headed
- [bench/agent/README.md](bench/agent/README.md): the agent benchmark

## License

MIT, see [LICENSE](LICENSE).
