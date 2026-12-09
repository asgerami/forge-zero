//! ForgeApp: the shared state behind the CLI and the MCP server.
//! Holds the ForgeLang program, the interpreter + profiler, and the
//! hot-swap registry, so `optimize` in one MCP call affects the next
//! `profile` / `bench` call in the same session.

use crate::lang::{parse_program, run_big_stack, Interp, Program, Value, DEFAULT_PROGRAM};
use crate::optimizer::{prove_and_swap, OptimizeReport, Registry};
use crate::profiler::FnStats;

pub struct ForgeApp {
    pub program: Program,
    pub registry: Registry,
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
            registry: Registry::new(),
        }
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
