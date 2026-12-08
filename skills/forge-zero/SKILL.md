# Forge Zero skill

Use Forge Zero when an agent needs to run untrusted code safely, or to
make a hot function faster without changing what it computes.

## What it is

Forge Zero is a single local binary (`forge`). It has two halves:

1. A WASM microkernel sandbox (wasmi, pure Rust). Guests run with
   fuel metering, a 16 MiB memory limit, and no filesystem, network,
   or env access. Only `host.log`, `host.kv_get`, `host.kv_put`
   (in-memory, numeric keys, per-guest) are allowed.
2. A self-optimizer for ForgeLang, a tiny i64 expression language.
   It profiles functions, transpiles hot ones to Rust, compiles them
   with `rustc -O` to a cdylib, proves them by differential testing
   on 1000+ inputs, and only then hot-swaps them in live.

## When to use it

- Run a `.wat` / `.wasm` guest you do not trust: `forge run examples/hello.wat`
- Find the hot function: `forge profile`
- Make it fast, with proof: `forge optimize --fn fib`
- See the whole story: `forge demo`
- Drive it from another agent over stdio MCP: `forge serve`

## Safety rules (do not skip these)

- NEVER run untrusted WASM outside the sandbox. `forge run` is the
  only entry point. Do not use wasmtime, node, or a raw WASM runtime
  to run the same guest.
- NEVER hot-swap without proof. `forge optimize` already refuses to
  swap on any mismatch. If it reports `swapped: false`, keep the
  interpreter version and investigate the mismatch examples.
- NEVER widen the host allow-list for a guest. No filesystem, no
  network, no env. If a guest needs a new host call, that is a design
  change, not a quick edit.
- Treat optimized code as untrusted until the proof passes, even
  though Forge generated it. The proof is the trust boundary.

## ForgeLang cheat sheet

```
fn fib(n) = if n < 2 { n } else { fib(n-1) + fib(n-2) }
fn sum(n) = { let s = 0; let i = 1; while i <= n { s = s + i; i = i + 1; } s }
fn is_prime(n) = if n < 2 { 0 } else { is_prime_from(n, 2) }
fn gcd(a, b) = if b == 0 { a } else { gcd(b, a % b) }
```

i64 only. Operators: `+ - * / % < <= > >= == != && || !`.
`if cond { a } else { b }`, `let x = e;`, assignment, `while`.
No strings, no I/O, no heap. That is intentional: it is what makes
transpilation and proof tractable.

## MCP tools

`forge_run`, `forge_profile`, `forge_optimize`, `forge_bench`,
`forge_list_functions`. All take JSON args and return real data
from the sandbox / profiler / optimizer, not canned strings.

## Limitations (v0.1)

- KV keys are numeric (i32), not strings.
- Optimizer supports functions of arity 1-2 only.
- ForgeLang has no floats, strings, or arrays.
- Proof inputs are mostly small (0..20 for fib) plus a few large
  spot checks; that is documented in the optimizer, not hidden.
