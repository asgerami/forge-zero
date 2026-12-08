//! WASM microkernel / sandbox, built on wasmi (pure Rust, no wasmtime).
//!
//! Capability sandbox by default:
//!   - NO filesystem, NO network, NO env, NO host calls except an
//!     explicit allow-list: `host.log`, `host.kv_get`, `host.kv_put`
//!     (in-memory only, numeric keys in v0.1, namespaced per guest).
//!   - Fuel metering: every guest runs with a finite fuel budget.
//!     An infinite loop runs out of fuel and traps instead of hanging.
//!   - Memory limit via wasmi StoreLimits (default 16 MiB).
//!   - Guests are validated by wasmi before they run: invalid WASM
//!     is rejected, it never executes.
//!
//! The `wat` crate parses .wat text to WASM bytes, so guests can be
//! written as readable .wat files in examples/.

use std::collections::HashMap;
use std::time::Instant;

use wasmi::{Caller, Config, Engine, Linker, Module, Store, StoreLimitsBuilder};

#[derive(Debug, Default)]
pub struct HostState {
    pub kv: HashMap<i32, i32>,
    pub logs: Vec<i32>,
    pub limits: wasmi::StoreLimits,
}

#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub result: i32,
    pub boot_ms: f64,
    pub fuel_used: u64,
    pub fuel_limit: u64,
    pub logs: Vec<i32>,
    pub kv: HashMap<i32, i32>,
    pub export: String,
}

pub fn load_wasm_bytes(path: &str) -> Result<Vec<u8>, String> {
    let text = std::fs::read(path).map_err(|e| format!("cannot read {path}: {e}"))?;
    if path.ends_with(".wat") {
        let s = String::from_utf8(text).map_err(|e| format!("{path} is not UTF-8: {e}"))?;
        wat::parse_str(&s).map_err(|e| format!("WAT parse error in {path}: {e}"))
    } else if path.ends_with(".wasm") {
        Ok(text)
    } else {
        // Try WAT first, fall back to raw bytes.
        match String::from_utf8(text.clone()) {
            Ok(s) => match wat::parse_str(&s) {
                Ok(b) => Ok(b),
                Err(_) => Ok(text),
            },
            Err(_) => Ok(text),
        }
    }
}

pub fn run_wasm_bytes(wasm: &[u8], fuel: u64, memory_mb: usize) -> Result<RunOutcome, String> {
    let boot_start = Instant::now();
    let mut config = Config::default();
    config.consume_fuel(true);
    let engine = Engine::new(&config);
    let module = Module::new(&engine, wasm).map_err(|e| format!("WASM validation/compile error: {e}"))?;

    let limits = StoreLimitsBuilder::new()
        .memory_size(memory_mb * 1024 * 1024)
        .build();
    let state = HostState { kv: HashMap::new(), logs: Vec::new(), limits };
    let mut store = Store::new(&engine, state);
    store
        .limiter(|s: &mut HostState| &mut s.limits as &mut dyn wasmi::ResourceLimiter);
    store.set_fuel(fuel).map_err(|e| format!("set_fuel: {e}"))?;

    let mut linker = <Linker<HostState>>::new(&engine);
    linker
        .func_wrap("host", "log", |mut caller: Caller<'_, HostState>, v: i32| {
            caller.data_mut().logs.push(v);
        })
        .map_err(|e| format!("link host.log: {e}"))?;
    linker
        .func_wrap(
            "host",
            "kv_put",
            |mut caller: Caller<'_, HostState>, k: i32, v: i32| {
                caller.data_mut().kv.insert(k, v);
            },
        )
        .map_err(|e| format!("link host.kv_put: {e}"))?;
    linker
        .func_wrap("host", "kv_get", |caller: Caller<'_, HostState>, k: i32| -> i32 {
            caller.data().kv.get(&k).copied().unwrap_or(0)
        })
        .map_err(|e| format!("link host.kv_get: {e}"))?;

    let instance = linker
        .instantiate(&mut store, &module)
        .map_err(|e| format!("instantiate: {e}"))?
        .start(&mut store)
        .map_err(|e| format!("start: {e}"))?;

    // Prefer exported `main`, fall back to `run`. Both are () -> i32.
    let boot_ms = boot_start.elapsed().as_secs_f64() * 1000.0;
    let (result, export) = if let Ok(f) = instance.get_typed_func::<(), i32>(&store, "main") {
        let r = f.call(&mut store, ()).map_err(|e| fuel_err(e))?;
        (r, "main".to_string())
    } else if let Ok(f) = instance.get_typed_func::<(), i32>(&store, "run") {
        let r = f.call(&mut store, ()).map_err(|e| fuel_err(e))?;
        (r, "run".to_string())
    } else {
        return Err("guest exports neither `main` nor `run` (() -> i32)".into());
    };

    let remaining = store.get_fuel().unwrap_or(0);
    let fuel_used = fuel.saturating_sub(remaining);
    let HostState { kv, logs, .. } = store.into_data();
    Ok(RunOutcome { result, boot_ms, fuel_used, fuel_limit: fuel, logs, kv, export })
}

fn fuel_err(e: wasmi::Error) -> String {
    let s = e.to_string();
    if s.to_lowercase().contains("fuel") || s.to_lowercase().contains("out of fuel") {
        format!("out of fuel (guest trapped: {s})")
    } else {
        format!("guest trapped: {s}")
    }
}

pub fn run_wasm_file(path: &str, fuel: u64, memory_mb: usize) -> Result<RunOutcome, String> {
    let bytes = load_wasm_bytes(path)?;
    run_wasm_bytes(&bytes, fuel, memory_mb)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELLO: &str = r#"
        (module
          (import "host" "log" (func $log (param i32)))
          (func (export "main") (result i32)
            (call $log (i32.const 42))
            (i32.const 7)))
    "#;

    #[test]
    fn hello_runs_and_logs() {
        let wasm = wat::parse_str(HELLO).unwrap();
        let out = run_wasm_bytes(&wasm, 1_000_000, 16).unwrap();
        assert_eq!(out.result, 7);
        assert_eq!(out.logs, vec![42]);
        assert!(out.boot_ms < 1000.0, "boot {} ms", out.boot_ms);
    }

    #[test]
    fn loop_bomb_is_killed_by_fuel() {
        let wat = r#"(module (func (export "main") (result i32) (loop $l (br $l)) (i32.const 0)))"#;
        let wasm = wat::parse_str(wat).unwrap();
        let err = run_wasm_bytes(&wasm, 10_000, 16).unwrap_err();
        assert!(
            err.to_lowercase().contains("fuel"),
            "expected out-of-fuel error, got: {err}"
        );
    }

    #[test]
    fn kv_roundtrip_is_namespaced() {
        let wat = r#"
        (module
          (import "host" "kv_put" (func $put (param i32 i32)))
          (import "host" "kv_get" (func $get (param i32) (result i32)))
          (func (export "main") (result i32)
            (call $put (i32.const 3) (i32.const 99))
            (call $get (i32.const 3))))
        "#;
        let wasm = wat::parse_str(wat).unwrap();
        let out = run_wasm_bytes(&wasm, 1_000_000, 16).unwrap();
        assert_eq!(out.result, 99);
        assert_eq!(out.kv.get(&3), Some(&99));
    }

    #[test]
    fn no_host_fs_or_network_imports() {
        // A guest that tries to import anything outside the allow-list
        // must fail to instantiate.
        let wat = r#"(module (import "env" "read_file" (func (param i32) (result i32))) (func (export "main") (result i32) (i32.const 0)))"#;
        let wasm = wat::parse_str(wat).unwrap();
        let err = run_wasm_bytes(&wasm, 1_000_000, 16).unwrap_err();
        assert!(err.contains("instantiate") || err.contains("import"), "{err}");
    }
}
