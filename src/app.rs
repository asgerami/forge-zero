//! ForgeApp: the shared state behind the CLI and the MCP server.
//!
//! Holds the session's ForgeLang program, the hot-swap registry and
//! per-function usage, so a function an agent defines in one call
//! can be run, profiled and optimized in the next. The session
//! starts with the built-in demo functions; `define` adds to it and
//! replaces same-named functions, dropping any compiled version that
//! was built from the old definitions.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::lang::{
    check_program, frame_label, parse_defs, parse_program, run_big_stack, Diagnostic, EvalError,
    Interp, Limits, Program, Value, DEFAULT_PROGRAM,
};
use crate::optimizer::{
    is_builtin_definition, prove_and_swap, prove_and_swap_with, NativeBudget, OptimizeReport,
    ProofConfig, Registry,
};
use crate::profiler::FnStats;
use crate::sandbox::BridgeFn;

/// Which engine answered a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Interpreter,
    Compiled,
}

impl Engine {
    pub fn name(self) -> &'static str {
        match self {
            Engine::Interpreter => "interpreter",
            Engine::Compiled => "compiled",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CallOutcome {
    pub result: Result<Value, EvalError>,
    /// Steps used (function calls + loop iterations); unknown when a
    /// compiled call fails.
    pub steps: Option<u64>,
    pub ns: u128,
    pub engine: Engine,
}

/// Top-level calls made in this session, per function.
#[derive(Debug, Clone, Default)]
pub struct FnUsage {
    pub calls: u64,
    pub interp_calls: u64,
    pub interp_ns: u128,
    pub compiled_calls: u64,
    pub compiled_ns: u128,
}

#[derive(Debug, Clone, Default)]
pub struct DefineReport {
    pub defined: Vec<String>,
    pub replaced: Vec<String>,
    pub unchanged: Vec<String>,
    /// Compiled versions dropped because what they were built from
    /// changed.
    pub invalidated: Vec<String>,
    /// Every name in the source, in source order.
    pub names: Vec<String>,
}

pub struct ForgeApp {
    pub program: Arc<Program>,
    /// Shared so a ForgeLang bridge closure can own it.
    pub registry: Arc<Registry>,
    pub limits: Limits,
    usage: Mutex<HashMap<String, FnUsage>>,
    /// Last optimization attempt that did not swap, per function, keyed
    /// by the code it was made on, so auto mode does not redo a failed
    /// compile or proof until the function or a callee changes.
    failed: Mutex<HashMap<String, (String, OptimizeReport)>>,
}

impl Default for ForgeApp {
    fn default() -> Self {
        Self::new()
    }
}

impl ForgeApp {
    pub fn new() -> Self {
        Self::from_source(DEFAULT_PROGRAM)
    }

    pub fn from_source(src: &str) -> Self {
        let program = parse_program(src).unwrap_or_else(|e| {
            eprintln!("warning: failed to parse program, using the default one:\n{e}");
            parse_program(DEFAULT_PROGRAM).unwrap()
        });
        Self {
            program: Arc::new(program),
            registry: Arc::new(Registry::new()),
            limits: Limits::default(),
            usage: Mutex::new(HashMap::new()),
            failed: Mutex::new(HashMap::new()),
        }
    }

    /// Add or replace functions. Nothing changes unless the whole
    /// resulting program checks out.
    pub fn define(&mut self, src: &str) -> Result<DefineReport, Vec<Diagnostic>> {
        let defs = parse_defs(src)?;
        let mut prog = (*self.program).clone();
        let mut rep = DefineReport::default();
        for d in defs {
            rep.names.push(d.name.clone());
            match prog.funcs.get(&d.name) {
                Some(old) if old.fingerprint() == d.fingerprint() => {
                    rep.unchanged.push(d.name.clone())
                }
                Some(_) => rep.replaced.push(d.name.clone()),
                None => rep.defined.push(d.name.clone()),
            }
            prog.funcs.insert(d.name.clone(), d);
        }
        let diags = check_program(&prog);
        if !diags.is_empty() {
            return Err(diags);
        }
        rep.invalidated = self.registry.invalidate(&prog);
        {
            let mut usage = self.usage.lock().unwrap();
            for n in &rep.replaced {
                usage.remove(n);
            }
        }
        self.program = Arc::new(prog);
        Ok(rep)
    }

    /// A `host.forge_call` dispatcher: compiled version if
    /// hot-swapped, otherwise the interpreter (which itself dispatches
    /// nested calls to compiled versions).
    pub fn bridge_fn(&self) -> BridgeFn {
        let program = Arc::clone(&self.program);
        let registry = Arc::clone(&self.registry);
        let limits = self.limits;
        Arc::new(move |name: &str, args: &[Value]| {
            if let Some(r) = registry.call_budgeted(name, args, NativeBudget::fresh(limits)) {
                return r.map(|(v, _)| v).map_err(|e| e.to_string());
            }
            let program = Arc::clone(&program);
            let registry = Arc::clone(&registry);
            let name = name.to_string();
            let args = args.to_vec();
            run_big_stack(move || {
                let mut interp = Interp::with_limits(&program, limits);
                interp.native = Some(registry);
                interp.call_checked(&name, &args).map_err(|e| e.to_string())
            })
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

    pub fn is_builtin(&self, name: &str) -> bool {
        self.program
            .get(name)
            .map(is_builtin_definition)
            .unwrap_or(false)
    }

    /// Run `name` once per input, top-level, on a big-stack thread:
    /// compiled version when there is one, interpreter otherwise.
    /// Records usage for the session profile.
    pub fn run_calls(
        &self,
        name: &str,
        inputs: Vec<Vec<Value>>,
        limits: Limits,
    ) -> Vec<CallOutcome> {
        let program = Arc::clone(&self.program);
        let registry = Arc::clone(&self.registry);
        let name_c = name.to_string();
        let outcomes = run_big_stack(move || {
            let mut out = Vec::with_capacity(inputs.len());
            for inp in &inputs {
                if let Some(imp) = registry.get(&name_c) {
                    let t = Instant::now();
                    match imp.call(inp, NativeBudget::fresh(limits)) {
                        Ok(Some((v, steps))) => {
                            out.push(CallOutcome {
                                result: Ok(v),
                                steps: Some(steps),
                                ns: t.elapsed().as_nanos(),
                                engine: Engine::Compiled,
                            });
                            continue;
                        }
                        Ok(None) => {}
                        Err(mut e) => {
                            e.trace.push(frame_label(&name_c, inp));
                            out.push(CallOutcome {
                                result: Err(e),
                                steps: None,
                                ns: t.elapsed().as_nanos(),
                                engine: Engine::Compiled,
                            });
                            continue;
                        }
                    }
                }
                let mut interp = Interp::with_limits(&program, limits);
                interp.native = Some(Arc::clone(&registry));
                let t = Instant::now();
                let r = interp.call_checked(&name_c, inp);
                out.push(CallOutcome {
                    result: r,
                    steps: Some(interp.steps),
                    ns: t.elapsed().as_nanos(),
                    engine: Engine::Interpreter,
                });
            }
            out
        });
        let mut usage = self.usage.lock().unwrap();
        let u = usage.entry(name.to_string()).or_default();
        for o in &outcomes {
            u.calls += 1;
            match o.engine {
                Engine::Interpreter => {
                    u.interp_calls += 1;
                    u.interp_ns += o.ns;
                }
                Engine::Compiled => {
                    u.compiled_calls += 1;
                    u.compiled_ns += o.ns;
                }
            }
        }
        outcomes
    }

    pub fn usage(&self, name: &str) -> FnUsage {
        self.usage
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .unwrap_or_default()
    }

    /// Session usage of every function called so far, most
    /// interpreter time first.
    pub fn session_profile(&self) -> Vec<(String, FnUsage)> {
        let mut v: Vec<(String, FnUsage)> = self
            .usage
            .lock()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        v.sort_by(|a, b| b.1.interp_ns.cmp(&a.1.interp_ns).then(a.0.cmp(&b.0)));
        v
    }

    /// Call a function, using the optimized impl if hot-swapped,
    /// otherwise the interpreter. Returns (value, used_optimized).
    pub fn call_value(&self, name: &str, args: &[Value]) -> Result<(Value, bool), String> {
        let mut out = self.run_calls(name, vec![args.to_vec()], self.limits);
        let o = out.remove(0);
        o.result
            .map(|v| (v, o.engine == Engine::Compiled))
            .map_err(|e| e.to_string())
    }

    /// Legacy i64 entry point, for the old int functions.
    pub fn call(&self, name: &str, args: &[i64]) -> Result<(i64, bool), String> {
        let vals: Vec<Value> = args.iter().map(|a| Value::Int(*a)).collect();
        self.call_value(name, &vals)
            .and_then(|(v, used)| v.as_int().map(|n| (n, used)))
    }

    /// Run functions through the interpreter (for profiling) and
    /// return per-function stats (inclusive time, hottest first).
    pub fn profile(&self, calls: &[(String, Vec<Value>)]) -> Vec<(String, FnStats)> {
        let program = Arc::clone(&self.program);
        let calls = calls.to_vec();
        let limits = self.limits;
        run_big_stack(move || {
            let mut interp = Interp::with_limits(&program, limits);
            for (name, args) in &calls {
                let _ = interp.call_checked(name, args);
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

    /// The code a function's compiled version depends on.
    fn code_key(&self, name: &str) -> String {
        self.program
            .reachable(name)
            .iter()
            .filter_map(|n| {
                self.program
                    .get(n)
                    .map(|d| format!("{n}:{}", d.fingerprint()))
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The last failed attempt to optimize `name`, if its code is unchanged.
    pub fn previous_failure(&self, name: &str) -> Option<OptimizeReport> {
        let key = self.code_key(name);
        let failed = self.failed.lock().unwrap();
        failed
            .get(name)
            .filter(|(k, _)| *k == key)
            .map(|(_, r)| r.clone())
    }

    pub fn optimize_with(&self, name: &str, cfg: &ProofConfig) -> OptimizeReport {
        let rep = self.optimize_with_inner(name, cfg);
        let mut failed = self.failed.lock().unwrap();
        if rep.swapped {
            failed.remove(name);
        } else {
            failed.insert(name.to_string(), (self.code_key(name), rep.clone()));
        }
        rep
    }

    fn optimize_with_inner(&self, name: &str, cfg: &ProofConfig) -> OptimizeReport {
        prove_and_swap_with(&self.registry, &self.program, name, cfg)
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
        let after = run_bridge(&app);
        assert_eq!(after.logs, vec![55, 5050]);
    }

    #[test]
    fn define_adds_replaces_and_rejects_atomically() {
        let mut app = ForgeApp::new();
        let rep = app
            .define("fn double(n: int) -> int = n * 2\nfn fib(n) = n")
            .unwrap();
        assert_eq!(rep.defined, vec!["double".to_string()]);
        assert_eq!(rep.replaced, vec!["fib".to_string()]);
        assert_eq!(
            app.call_value("fib", &[Value::Int(10)]).unwrap().0,
            Value::Int(10)
        );
        // A broken definition changes nothing.
        let before = app.list_functions();
        let err = app
            .define("fn double(n: int) -> int = n * \nfn quad(n) = double(n, 1)")
            .unwrap_err();
        assert!(!err.is_empty());
        assert_eq!(app.list_functions(), before);
        // Changing a function's arity breaks its callers: refused,
        // with the error pointing at the caller.
        app.define("fn quad(n: int) -> int = double(double(n))")
            .unwrap();
        let err = app
            .define("fn double(a: int, b: int) -> int = a * b")
            .unwrap_err();
        assert!(err[0].message.contains("(in `quad`)"), "{}", err[0].message);
    }

    #[test]
    fn nested_calls_use_the_compiled_version() {
        let mut app = ForgeApp::new();
        app.define("fn sq(n: int) -> int = n * n\nfn total(n: int) -> int = { let s = 0; let i = 0; while i < n { s = s + sq(i); i = i + 1; } s }")
            .unwrap();
        let before = app.run_calls("total", vec![vec![Value::Int(50)]], Limits::default());
        assert!(app.optimize("sq").unwrap().swapped);
        let after = app.run_calls("total", vec![vec![Value::Int(50)]], Limits::default());
        assert_eq!(before[0].result, after[0].result);
        // Same budget accounting through the native boundary.
        assert_eq!(before[0].steps, after[0].steps);
        assert_eq!(after[0].engine, Engine::Interpreter);
    }
}
