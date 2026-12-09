//! ForgeApp: the shared state behind the CLI and the MCP server.
//! Holds the ForgeLang program, the interpreter + profiler, and the
//! hot-swap registry, so `optimize` in one MCP call affects the next
//! `profile` / `bench` call in the same session.

use std::sync::Arc;

use crate::lang::{parse_program, run_big_stack, Interp, Program, Value, DEFAULT_PROGRAM};
use crate::optimizer::{prove_and_swap, OptimizeReport, Registry};
use crate::profiler::FnStats;
use crate::sandbox::BridgeFn;

pub struct ForgeApp {
    pub program: Program,
    /// Shared so a ForgeLang bridge closure can own it: the closure
    /// captures a clone of the program and this Arc, so it can
    /// dispatch through the registry (interpreted or optimized)
    /// without borrowing `self`.
    pub registry: Arc<Registry>,
}

impl ForgeApp {
    pub fn new() -> Self {
        Self::from_source(DEFAULT_PROGRAM)
    }

    pub fn from_source(src: &str) -> Self {
        let program = parse_program(src).unwrap_or_else(|e| {
            eprintln!("warning: failed to parse program ({e}), using default");
            parse_program(DEFAULT_PROGRAM).unwrap()
        });
        Self {
            program,
            registry: Arc::new(Registry::new()),
        }
    }

    /// A `host.forge_call` dispatcher for this app: calls go through
    /// the registry first (compiled version if hot-swapped), and
    /// fall back to the interpreter. The returned closure owns a
    /// clone of the program and the registry Arc, so it is `'static`.
    pub fn bridge_fn(&self) -> BridgeFn {
        let program = self.program.clone();
        let registry = Arc::clone(&self.registry);
        Arc::new(move |name: &str, args: &[Value]| {
            if let Some(r) = registry.call_value(name, args) {
                return r;
            }
            let mut interp = Interp::new(&program);
            interp.call_value(name, args)
        })
    }

    pub fn list_functions(&self) -> Vec<(String, usize)> {
        let mut v: Vec<(String, usize)> = self
            .program
            .funcs
            .values()
            .map(|f| (f.name.clone(), f.params.len()))
            .collect();
        v.sort();
        v
    }

    /// Call a function, using the optimized impl if hot-swapped,
    /// otherwise the interpreter. Returns (value, used_optimized).
    pub fn call_value(&self, name: &str, args: &[Value]) -> Result<(Value, bool), String> {
        if let Some(r) = self.registry.call_value(name, args) {
            return r.map(|v| (v, true));
        }
        let mut interp = Interp::new(&self.program);
        interp.call_value(name, args).map(|v| (v, false))
    }

    /// Legacy i64 entry point, for the old int functions.
    pub fn call(&self, name: &str, args: &[i64]) -> Result<(i64, bool), String> {
        let vals: Vec<Value> = args.iter().map(|a| Value::Int(*a)).collect();
        self.call_value(name, &vals)
            .and_then(|(v, used)| v.as_int().map(|n| (n, used)))
    }

    /// Run functions through the interpreter (for profiling) and
    /// return per-function stats. Runs on a 64 MiB stack thread:
    /// deep recursion (is_prime_from, ~324 levels) overflowed the
    /// 2 MiB stack of debug test threads in v0.2, and profiling
    /// should not be the place that crashes on it.
    pub fn profile(&self, calls: &[(String, Vec<Value>)]) -> Vec<(String, FnStats)> {
        let program = self.program.clone();
        let calls = calls.to_vec();
        run_big_stack(move || {
            let mut interp = Interp::new(&program);
            for (name, args) in &calls {
                let _ = interp.call_value(name, args);
            }
            interp.profiler.snapshot()
        })
    }

    pub fn default_profile_calls() -> Vec<(String, Vec<Value>)> {
        vec![
            ("fib".into(), vec![Value::Int(20)]),
            ("fib".into(), vec![Value::Int(20)]),
            ("fib".into(), vec![Value::Int(20)]),
            ("sum".into(), vec![Value::Int(5000)]),
            ("sum".into(), vec![Value::Int(5000)]),
            // v0.3: is_prime is iterative now, so the large prime is
            // back in the default profile set. is_prime_from is
            // still exercised on a big stack (see lang tests).
            ("is_prime".into(), vec![Value::Int(104729)]),
            ("is_prime".into(), vec![Value::Int(7919)]),
            ("gcd".into(), vec![Value::Int(1071), Value::Int(462)]),
            ("float_sum".into(), vec![Value::Int(1000)]),
            (
                "float_mean".into(),
                vec![
                    Value::Int(10),
                    Value::Int(20),
                    Value::Int(30),
                    Value::Int(40),
                ],
            ),
            ("str_len".into(), vec![Value::Str("hello forge".into())]),
            (
                "arr_total".into(),
                vec![Value::Arr((1..=5).map(Value::Int).collect())],
            ),
            ("arr_sum_n".into(), vec![Value::Int(10)]),
        ]
    }

    pub fn optimize(&self, name: &str) -> Result<OptimizeReport, String> {
        prove_and_swap(&self.registry, &self.program, name)
    }

    pub fn is_optimized(&self, name: &str) -> bool {
        self.registry.is_optimized(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::{run_wasm_bytes_with_bridge, SandboxOptions};

    const BRIDGE_WAT: &str = r#"
    (module
      (import "host" "forge_call" (func $call (param i32 i32 i32 i32) (result i64)))
      (import "host" "log" (func $log (param i32)))
      (memory (export "memory") 1)
      (data (i32.const 0) "fib")
      (data (i32.const 8) "sum")
      (func (export "main") (result i32)
        (i64.store (i32.const 64) (i64.const 10))
        (call $log (i32.wrap_i64 (call $call (i32.const 0) (i32.const 3) (i32.const 64) (i32.const 1))))
        (i64.store (i32.const 64) (i64.const 100))
        (call $log (i32.wrap_i64 (call $call (i32.const 8) (i32.const 3) (i32.const 64) (i32.const 1))))
        (i32.const 0)))
    "#;

    fn run_bridge(app: &ForgeApp) -> crate::sandbox::RunOutcome {
        let wasm = wat::parse_str(BRIDGE_WAT).unwrap();
        run_wasm_bytes_with_bridge(&wasm, SandboxOptions::default(), Some(app.bridge_fn())).unwrap()
    }

    #[test]
    fn bridge_guest_gets_same_result_as_direct_call() {
        let app = ForgeApp::new();
        let (direct, _) = app.call_value("fib", &[Value::Int(10)]).unwrap();
        assert_eq!(direct, Value::Int(55));
        let out = run_bridge(&app);
        assert_eq!(out.logs, vec![55, 5050]);
        assert!(!app.is_optimized("fib"), "fib must not be optimized yet");
    }

    #[test]
    fn bridge_uses_optimized_after_hot_swap() {
        let app = ForgeApp::new();
        let before = run_bridge(&app);
        assert_eq!(before.logs, vec![55, 5050]);
        let rep = app.optimize("fib").unwrap();
        assert!(rep.swapped, "fib should swap");
        assert!(app.is_optimized("fib"));
        // Same guest, same inputs, same results — now via the
        // compiled version.
        let after = run_bridge(&app);
        assert_eq!(after.logs, vec![55, 5050]);
    }
}
