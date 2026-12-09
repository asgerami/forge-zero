//! Self-optimizer: transpile ForgeLang -> Rust, compile to a cdylib
//! with `rustc -O`, load it with libloading, and hot-swap it in --
//! but ONLY after a differential proof passes.
//!
//! Proof: run the interpreter and the compiled version on >=1000
//! deterministic inputs (seeded xorshift RNG + edge cases + a few
//! large spot checks). If ANY output differs, do not swap, log the
//! failure, keep the interpreter. This is the whole point of Forge
//! Zero vs a blind rewriter: speed is worthless if it changes answers.
//!
//! Hot-swap: an atomic registry (Mutex<HashMap>) mapping function name
//! to Interpreted | Optimized. Swapping replaces the entry live; no
//! process restart. The loaded cdylib is kept alive in the registry
//! entry so its function pointer stays valid.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Instant;

use crate::lang::{gen_rust, Interp, Program};

// ---------------------------------------------------------------- RNG (tiny xorshift, no extra dep)

pub struct XorShift(u64);
impl XorShift {
    pub fn new(seed: u64) -> Self {
        Self(seed | 1)
    }
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    pub fn below(&mut self, n: u64) -> u64 {
        if n == 0 {
            0
        } else {
            self.next() % n
        }
    }
}

// ---------------------------------------------------------------- Registry

pub enum NativeFn {
    Unary(unsafe extern "C" fn(i64) -> i64),
    Binary(unsafe extern "C" fn(i64, i64) -> i64),
}

// SAFETY: function pointers from a cdylib we compiled ourselves from
// generated Rust source. The Library is kept alive in the same struct.
unsafe impl Send for NativeFn {}
unsafe impl Sync for NativeFn {}

pub struct OptimizedImpl {
    #[allow(dead_code)]
    lib: libloading::Library,
    func: NativeFn,
    pub lib_path: PathBuf,
    pub rust_source: String,
}

unsafe impl Send for OptimizedImpl {}
unsafe impl Sync for OptimizedImpl {}

/// The hot-swap registry maps a function name to its compiled
/// implementation. Absence means "not optimized yet, use the
/// interpreter". There is no `Interpreted` variant: the interpreter
/// is the default, the registry only holds the optimized overrides.
#[derive(Default)]
pub struct Registry {
    inner: Mutex<HashMap<String, OptimizedImpl>>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn is_optimized(&self, name: &str) -> bool {
        self.inner.lock().unwrap().contains_key(name)
    }
    /// Path of the compiled cdylib for an optimized function, if any.
    pub fn lib_path(&self, name: &str) -> Option<PathBuf> {
        self.inner
            .lock()
            .unwrap()
            .get(name)
            .map(|o| o.lib_path.clone())
    }
    /// (function, cdylib path) for every optimized function, sorted.
    pub fn lib_paths(&self) -> Vec<(String, PathBuf)> {
        let m = self.inner.lock().unwrap();
        let mut v: Vec<(String, PathBuf)> = m
            .iter()
            .map(|(n, o)| (n.clone(), o.lib_path.clone()))
            .collect();
        v.sort();
        v
    }
    pub fn call(&self, name: &str, args: &[i64]) -> Option<Result<i64, String>> {
        let guard = self.inner.lock().unwrap();
        match guard.get(name) {
            Some(o) => {
                let r = unsafe {
                    match (&o.func, args) {
                        (NativeFn::Unary(f), [a]) => Ok(f(*a)),
                        (NativeFn::Binary(f), [a, b]) => Ok(f(*a, *b)),
                        _ => Err(format!("optimized {name}: wrong arity for args {args:?}")),
                    }
                };
                Some(r)
            }
            None => None,
        }
    }
    fn insert(&self, name: String, imp: OptimizedImpl) {
        self.inner.lock().unwrap().insert(name, imp);
    }
}

// ---------------------------------------------------------------- Proof inputs

/// Deterministic inputs per function. 1000+ inputs, mostly small
/// (so the slow interpreter finishes in reasonable time) plus edge
/// cases and a few large spot checks. The large checks are run
/// separately and counted in the report.
pub fn proof_inputs(name: &str, arity: usize) -> Vec<Vec<i64>> {
    let mut rng = XorShift::new(0x1234_5678_9abc_def0);
    let mut out: Vec<Vec<i64>> = Vec::with_capacity(1005);
    // edge cases first
    let edges: &[i64] = &[0, 1, 2, 3, 5, 10];
    for &e in edges {
        if arity == 1 {
            out.push(vec![e]);
        } else {
            for &e2 in edges {
                out.push(vec![e, e2]);
            }
        }
    }
    // 1000 deterministic pseudo-random inputs, range depends on fn
    let max = match name {
        "fib" => 13, // fib is exponential in the interpreter; 0..12 is fast, large values are spot-checked separately
        "sum" => 200, // loop, cheap per input
        "is_prime" | "is_prime_from" => 5000,
        "gcd" => 100,
        _ => 50,
    };
    for _ in 0..1000 {
        if arity == 1 {
            out.push(vec![rng.below(max) as i64]);
        } else {
            out.push(vec![rng.below(max) as i64, rng.below(max) as i64]);
        }
    }
    out
}

/// Large spot checks, run in addition to the 1000 small inputs.
pub fn large_inputs(name: &str) -> Vec<Vec<i64>> {
    match name {
        "fib" => vec![vec![22], vec![25]],
        "sum" => vec![vec![1000], vec![5000]],
        "is_prime" => vec![vec![7919], vec![104729]],
        "gcd" => vec![vec![1071, 462], vec![0, 5], vec![5, 0]],
        _ => vec![],
    }
}

/// Pure differential check: does `candidate` agree with `expected`
/// on every input? Test-only helper: `prove_and_swap` does its own
/// proof loop inline so it can count large spot checks separately.
#[cfg(test)]
pub fn verify<F, G>(
    inputs: &[Vec<i64>],
    expected: F,
    candidate: G,
) -> (usize, Vec<(Vec<i64>, i64, i64)>)
where
    F: Fn(&[i64]) -> Result<i64, String>,
    G: Fn(&[i64]) -> Result<i64, String>,
{
    let mut mismatches = Vec::new();
    for inp in inputs {
        let e = expected(inp);
        let c = candidate(inp);
        match (e, c) {
            (Ok(a), Ok(b)) if a == b => {}
            (Ok(a), Ok(b)) => mismatches.push((inp.clone(), a, b)),
            (Err(_), Err(_)) => {}
            (Ok(a), Err(_)) => mismatches.push((inp.clone(), a, i64::MIN)),
            (Err(_), Ok(b)) => mismatches.push((inp.clone(), i64::MIN, b)),
        }
    }
    let tested = inputs.len();
    (tested, mismatches)
}

// ---------------------------------------------------------------- Compile + load

pub fn opt_dir() -> PathBuf {
    std::env::temp_dir().join("forge-zero-opt")
}

pub fn compile_rust_to_cdylib(source: &str, fn_name: &str) -> Result<(PathBuf, PathBuf), String> {
    let dir = opt_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir {dir:?}: {e}"))?;
    let src_path = dir.join(format!("{fn_name}.rs"));
    let lib_path = dir.join(format!("lib{fn_name}.so"));
    std::fs::write(&src_path, source).map_err(|e| format!("write {src_path:?}: {e}"))?;
    // rustc must be on PATH (it is: we installed it via rustup).
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let out = Command::new(rustc)
        .args([
            "-O",
            "--crate-type",
            "cdylib",
            "--crate-name",
            &format!("forge_{fn_name}"),
        ])
        .arg("-o")
        .arg(&lib_path)
        .arg(&src_path)
        .output()
        .map_err(|e| format!("failed to run rustc: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "rustc failed for {fn_name}:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok((src_path, lib_path))
}

pub unsafe fn load_cdylib(
    lib_path: &Path,
    fn_name: &str,
    arity: usize,
) -> Result<OptimizedImpl, String> {
    let lib = unsafe { libloading::Library::new(lib_path) }
        .map_err(|e| format!("dlopen {lib_path:?}: {e}"))?;
    let func = match arity {
        1 => {
            let sym_name = format!("forge_{fn_name}_1");
            let sym: libloading::Symbol<unsafe extern "C" fn(i64) -> i64> =
                unsafe { lib.get(sym_name.as_bytes()) }
                    .map_err(|e| format!("dlsym {sym_name}: {e}"))?;
            NativeFn::Unary(*sym)
        }
        2 => {
            let sym_name = format!("forge_{fn_name}_2");
            let sym: libloading::Symbol<unsafe extern "C" fn(i64, i64) -> i64> =
                unsafe { lib.get(sym_name.as_bytes()) }
                    .map_err(|e| format!("dlsym {sym_name}: {e}"))?;
            NativeFn::Binary(*sym)
        }
        _ => return Err(format!("unsupported arity {arity} for {fn_name}")),
    };
    Ok(OptimizedImpl {
        lib,
        func,
        lib_path: lib_path.to_path_buf(),
        rust_source: String::new(),
    })
}

// ---------------------------------------------------------------- Optimize report

#[derive(Debug, Clone)]
pub struct OptimizeReport {
    pub function: String,
    pub tested: usize,
    pub large_tested: usize,
    pub mismatches: usize,
    pub mismatch_examples: Vec<(Vec<i64>, i64, i64)>,
    pub swapped: bool,
    pub before_ns_per_call: u128,
    pub after_ns_per_call: u128,
    pub speedup: f64,
    pub bench_arg: Vec<i64>,
    pub rust_source_path: PathBuf,
    pub lib_path: PathBuf,
}

fn bench_arg_for(name: &str) -> Vec<i64> {
    match name {
        "fib" => vec![25],
        "sum" => vec![10000],
        "is_prime" => vec![7919],
        "gcd" => vec![1071, 462],
        _ => vec![10],
    }
}

/// Time `f` over `reps` calls, return ns per call.
fn time_calls<F: FnMut() -> Result<i64, String>>(mut f: F, reps: usize) -> (u128, i64) {
    let start = Instant::now();
    let mut last = 0;
    for _ in 0..reps {
        last = f().unwrap_or(0);
    }
    let total = start.elapsed().as_nanos();
    (total / reps as u128, last)
}

pub fn prove_and_swap(
    registry: &Registry,
    program: &Program,
    fn_name: &str,
) -> Result<OptimizeReport, String> {
    let def = program
        .get(fn_name)
        .ok_or_else(|| format!("unknown function: {fn_name}"))?
        .clone();
    let arity = def.params.len();
    if arity != 1 && arity != 2 {
        return Err(format!(
            "optimizer supports arity 1-2, {fn_name} has {arity}"
        ));
    }
    let source = gen_rust(program);
    let (src_path, lib_path) = compile_rust_to_cdylib(&source, fn_name)?;
    let mut opt = unsafe { load_cdylib(&lib_path, fn_name, arity)? };
    opt.rust_source = source;

    // --- proof: interpreter vs compiled, on >=1000 inputs ---
    let inputs = proof_inputs(fn_name, arity);
    let large = large_inputs(fn_name);
    let mut mismatches: Vec<(Vec<i64>, i64, i64)> = Vec::new();
    let mut tested = 0usize;
    {
        let mut interp = Interp::new(program);
        for inp in inputs.iter().chain(large.iter()) {
            let expected = interp.call(fn_name, inp);
            let got = unsafe {
                match (&opt.func, inp.as_slice()) {
                    (NativeFn::Unary(f), [a]) => Ok(f(*a)),
                    (NativeFn::Binary(f), [a, b]) => Ok(f(*a, *b)),
                    _ => Err("arity mismatch in proof".to_string()),
                }
            };
            match (expected, got) {
                (Ok(a), Ok(b)) if a == b => {}
                (Ok(a), Ok(b)) => mismatches.push((inp.clone(), a, b)),
                (Err(_), Err(_)) => {}
                (Ok(a), Err(_)) => mismatches.push((inp.clone(), a, i64::MIN)),
                (Err(_), Ok(b)) => mismatches.push((inp.clone(), i64::MIN, b)),
            }
            tested += 1;
        }
    }
    if !mismatches.is_empty() {
        return Ok(OptimizeReport {
            function: fn_name.to_string(),
            tested,
            large_tested: large.len(),
            mismatches: mismatches.len(),
            mismatch_examples: mismatches.into_iter().take(5).collect(),
            swapped: false,
            before_ns_per_call: 0,
            after_ns_per_call: 0,
            speedup: 0.0,
            bench_arg: bench_arg_for(fn_name),
            rust_source_path: src_path,
            lib_path,
        });
    }

    // --- benchmark before/after on a real hot input ---
    let bench_arg = bench_arg_for(fn_name);
    let (before_ns, _) = {
        let mut interp = Interp::new(program);
        let reps = if fn_name == "fib" { 3 } else { 20 };
        time_calls(|| interp.call(fn_name, &bench_arg), reps)
    };
    // Temporarily install the optimized impl to time it through the registry path.
    let (after_ns, _) = {
        // time the native fn directly (same code the registry will call)
        let reps = 1000usize;
        let start = Instant::now();
        let mut last = 0i64;
        for _ in 0..reps {
            last = unsafe {
                match (&opt.func, bench_arg.as_slice()) {
                    (NativeFn::Unary(f), [a]) => f(*a),
                    (NativeFn::Binary(f), [a, b]) => f(*a, *b),
                    _ => 0,
                }
            };
        }
        let _ = last;
        (start.elapsed().as_nanos() / reps as u128, last)
    };
    let speedup = if after_ns == 0 {
        f64::INFINITY
    } else {
        before_ns as f64 / after_ns as f64
    };

    registry.insert(fn_name.to_string(), opt);

    Ok(OptimizeReport {
        function: fn_name.to_string(),
        tested,
        large_tested: large.len(),
        mismatches: 0,
        mismatch_examples: vec![],
        swapped: true,
        before_ns_per_call: before_ns,
        after_ns_per_call: after_ns,
        speedup,
        bench_arg,
        rust_source_path: src_path,
        lib_path,
    })
}

/// How long a Duration is, for printing.
pub fn fmt_ns(ns: u128) -> String {
    if ns < 1_000 {
        format!("{ns} ns")
    } else if ns < 1_000_000 {
        format!("{:.1} us", ns as f64 / 1_000.0)
    } else if ns < 1_000_000_000 {
        format!("{:.2} ms", ns as f64 / 1_000_000.0)
    } else {
        format!("{:.2} s", ns as f64 / 1_000_000_000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::parse_program;

    #[test]
    fn proof_rejects_a_broken_candidate() {
        let (_tested, mismatches) = verify(
            &[vec![1], vec![2], vec![10]],
            |a: &[i64]| Ok(a[0] * 2),
            |a: &[i64]| Ok(a[0] * 2 + 1),
        );
        assert!(!mismatches.is_empty());
    }

    #[test]
    fn proof_accepts_a_correct_candidate() {
        let (tested, mismatches) = verify(
            &[vec![1], vec![2], vec![10]],
            |a: &[i64]| Ok(a[0] * 2),
            |a: &[i64]| Ok(a[0] * 2),
        );
        assert_eq!(tested, 3);
        assert!(mismatches.is_empty());
    }

    #[test]
    fn optimize_fib_swaps_and_matches() {
        let prog = parse_program(crate::lang::DEFAULT_PROGRAM).unwrap();
        let reg = Registry::new();
        let rep = prove_and_swap(&reg, &prog, "fib").unwrap();
        assert!(
            rep.swapped,
            "fib should swap, mismatches: {:?}",
            rep.mismatch_examples
        );
        assert!(rep.tested >= 1000, "tested {}", rep.tested);
        assert!(rep.speedup > 5.0, "speedup {} is too low", rep.speedup);
        // hot-swapped call goes through the registry
        assert_eq!(reg.call("fib", &[10]).unwrap().unwrap(), 55);
        assert_eq!(reg.call("fib", &[20]).unwrap().unwrap(), 6765);
    }
}
