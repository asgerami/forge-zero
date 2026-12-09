//! ForgeApp: the shared state behind the CLI and the MCP server.
//! Holds the ForgeLang program, the interpreter + profiler, and the
//! hot-swap registry, so `optimize` in one MCP call affects the next
//! `profile` / `bench` call in the same session.

use crate::lang::{parse_program, Interp, Program, DEFAULT_PROGRAM};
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
    pub fn call(&self, name: &str, args: &[i64]) -> Result<(i64, bool), String> {
        if let Some(r) = self.registry.call(name, args) {
            return r.map(|v| (v, true));
        }
        let mut interp = Interp::new(&self.program);
        interp.call(name, args).map(|v| (v, false))
    }

    /// Run a function N times through the interpreter (for profiling)
    /// and return per-function stats.
    pub fn profile(&self, calls: &[(String, Vec<i64>)]) -> Vec<(String, FnStats)> {
        let mut interp = Interp::new(&self.program);
        for (name, args) in calls {
            let _ = interp.call(name, args);
        }
        interp.profiler.snapshot()
    }

    pub fn default_profile_calls() -> Vec<(String, Vec<i64>)> {
        vec![
            ("fib".into(), vec![20]),
            ("fib".into(), vec![20]),
            ("fib".into(), vec![20]),
            ("sum".into(), vec![5000]),
            ("sum".into(), vec![5000]),
            ("is_prime".into(), vec![7919]),
            // Note: is_prime(104729) is NOT profiled here. It recurses
            // ~324 levels deep in is_prime_from, and in debug builds
            // that overflows the 2 MiB stack of test threads (the main
            // thread's 8 MiB is fine). It is still spot-checked by the
            // optimizer proof (see optimizer::large_inputs).
            ("gcd".into(), vec![1071, 462]),
        ]
    }

    pub fn optimize(&self, name: &str) -> Result<OptimizeReport, String> {
        prove_and_swap(&self.registry, &self.program, name)
    }

    pub fn is_optimized(&self, name: &str) -> bool {
        self.registry.is_optimized(name)
    }
}
