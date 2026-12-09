# Rust guest

A guest written in Rust, compiled to WASM, run by Forge.

```sh
rustup target add wasm32-unknown-unknown
cargo build --release --target wasm32-unknown-unknown
forge run target/wasm32-unknown-unknown/release/rust_guest.wasm
```

Expected: `result: 99`, `logs: [42]`, `kv: {3: 99}`.

Notes:

- The guest is `#![no_std]` with a `cdylib` crate type. It imports
  `host.log`, `host.kv_put`, and `host.kv_get` from Forge.
- The entry point must be named `run`, not `main`: rustc treats a
  `main` function in a `wasm32-unknown-unknown` cdylib as the
  program entry point and generates a shim with a different
  signature (`(i32, i32) -> i32`), which Forge cannot call as
  `main() -> i32`. Forge also accepts an exported `run`.
- A prebuilt copy is in this directory as `guest.wasm`, built
  from this exact source with `cargo build --release
  --target wasm32-unknown-unknown`.
