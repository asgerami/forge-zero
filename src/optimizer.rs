//! Self-optimizer: transpile ForgeLang -> Rust, compile to a cdylib
//! with `rustc -O`, load it with libloading, and hot-swap it in --
//! but ONLY after a differential proof passes.
//!
//! Proof: run the interpreter and the compiled version on 1000+
//! inputs and require identical results. Inputs are generated from
//! the function's parameter types with a seeded RNG (reproducible:
//! the seed is in the report), plus edge cases, plus every input the
//! caller supplies (an agent's test cases), plus mutations of those.
//! Both engines run under the same step budget, so they must agree
//! on errors too: an input where one engine fails and the other
//! returns is a mismatch. They must also agree on the number of
//! steps used. Any mismatch: no swap, keep the interpreter. Speed is
//! worthless if it changes answers.
//!
//! Hot-swap: a registry mapping function name to its compiled
//! implementation. Swapping replaces the entry live. Each entry
//! remembers the definitions it was compiled from, so redefining a
//! function (or anything it calls) invalidates it.
//!
//! FFI: one generic entry point per function (see `codegen.rs`).
//! Arguments are passed as an array of `ForgeArg`; the result, the
//! steps used and any error come back in a `ForgeCtl`. Compiled code
//! catches its own failures, so it never unwinds into or aborts the
//! host.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::codegen::{entry_symbol, gen_rust, ABI_VERSION};
use crate::lang::{
    coerce, literal, parse_program, ErrKind, EvalError, FnDef, Interp, Limits, Program, Type,
    Value, DEFAULT_PROGRAM,
};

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
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + self.below((hi - lo + 1) as u64) as i64
    }
}

pub const DEFAULT_SEED: u64 = 0x1234_5678_9abc_def0;

// ---------------------------------------------------------------- Native ABI (host side)

#[repr(C)]
struct ForgeArg {
    tag: u32,
    i: i64,
    f: f64,
    ptr: *const u8,
    len: usize,
}

#[repr(C)]
struct ForgeCtl {
    max_steps: u64,
    max_depth: u64,
    timeout_ms: u64,
    elapsed_ns: u64,
    max_str: u64,
    max_arr: u64,
    steps: u64,
    depth: u64,
    status: u32,
    err_kind: u32,
    ret_tag: u32,
    ret_i: i64,
    ret_f: f64,
    ret_ptr: *mut u8,
    ret_len: usize,
    ret_cap: usize,
    err_len: u32,
    err: [u8; 1024],
}

type EntryFn = unsafe extern "C" fn(*const ForgeArg, usize, *mut ForgeCtl);
type FreeFn = unsafe extern "C" fn(u32, *mut u8, usize, usize);
type AbiFn = unsafe extern "C" fn() -> u32;

/// Where a native call starts in the caller's budget: a nested call
/// from the interpreter continues the same step count, depth and
/// clock.
#[derive(Debug, Clone, Copy)]
pub struct NativeBudget {
    pub steps: u64,
    pub depth: u64,
    pub limits: Limits,
    pub elapsed: Duration,
}

impl NativeBudget {
    pub fn fresh(limits: Limits) -> Self {
        Self {
            steps: 0,
            depth: 0,
            limits,
            elapsed: Duration::ZERO,
        }
    }
}

pub struct OptimizedImpl {
    #[allow(dead_code)]
    lib: libloading::Library,
    entry: EntryFn,
    free: FreeFn,
    pub def: FnDef,
    pub lib_path: PathBuf,
    pub rust_source_path: PathBuf,
    /// (name, fingerprint) of every definition compiled into the lib.
    pub deps: Vec<(String, String)>,
}

// SAFETY: the function pointers come from a cdylib we generated and
// compiled ourselves; the Library is kept alive in the same struct,
// and the entry points are reentrant (all state is per call).
unsafe impl Send for OptimizedImpl {}
unsafe impl Sync for OptimizedImpl {}

impl OptimizedImpl {
    /// Call the compiled function. `Ok(None)` means "use the
    /// interpreter instead": an unannotated parameter got a value
    /// that is not an int, which the interpreter accepts
    /// dynamically but the compiled code (typed int) cannot take.
    pub fn call(
        &self,
        args: &[Value],
        budget: NativeBudget,
    ) -> Result<Option<(Value, u64)>, EvalError> {
        let name = &self.def.name;
        if args.len() != self.def.params.len() {
            return Ok(None);
        }
        // Coerce exactly as the interpreter does, so a type error is
        // the same error from either engine.
        let mut vals: Vec<Value> = Vec::with_capacity(args.len());
        for (p, a) in self.def.params.iter().zip(args) {
            if p.annotated {
                vals.push(coerce(&p.ty, a).map_err(|m| {
                    EvalError::type_err(format!("argument `{}` of `{name}`: {m}", p.name))
                })?);
            } else if matches!(a, Value::Int(_)) {
                vals.push(a.clone());
            } else {
                return Ok(None);
            }
        }
        let mut int_bufs: Vec<Vec<i64>> = Vec::new();
        let mut float_bufs: Vec<Vec<f64>> = Vec::new();
        let mut raw: Vec<ForgeArg> = Vec::with_capacity(vals.len());
        for (p, v) in self.def.params.iter().zip(&vals) {
            let mut a = ForgeArg {
                tag: 0,
                i: 0,
                f: 0.0,
                ptr: std::ptr::null(),
                len: 0,
            };
            match (&p.ty, v) {
                (Type::Int, Value::Int(n)) => a.i = *n,
                (Type::Float, Value::Float(x)) => {
                    a.tag = 1;
                    a.f = *x;
                }
                (Type::Str, Value::Str(s)) => {
                    a.tag = 2;
                    a.ptr = s.as_ptr();
                    a.len = s.len();
                }
                (Type::Arr(e), Value::Arr(items)) if **e == Type::Int => {
                    let buf: Vec<i64> = items.iter().map(|x| x.as_int().unwrap_or(0)).collect();
                    a.tag = 3;
                    a.ptr = buf.as_ptr() as *const u8;
                    a.len = buf.len();
                    int_bufs.push(buf);
                }
                (Type::Arr(e), Value::Arr(items)) if **e == Type::Float => {
                    let buf: Vec<f64> = items.iter().map(|x| x.as_float().unwrap_or(0.0)).collect();
                    a.tag = 4;
                    a.ptr = buf.as_ptr() as *const u8;
                    a.len = buf.len();
                    float_bufs.push(buf);
                }
                _ => return Ok(None),
            }
            raw.push(a);
        }
        let l = budget.limits;
        let mut ctl = ForgeCtl {
            max_steps: l.max_steps,
            max_depth: l.max_depth,
            timeout_ms: l.timeout_ms,
            elapsed_ns: budget.elapsed.as_nanos().min(u64::MAX as u128) as u64,
            max_str: l.max_str_bytes as u64,
            max_arr: l.max_array_len as u64,
            steps: budget.steps,
            depth: budget.depth,
            status: 0,
            err_kind: 0,
            ret_tag: 0,
            ret_i: 0,
            ret_f: 0.0,
            ret_ptr: std::ptr::null_mut(),
            ret_len: 0,
            ret_cap: 0,
            err_len: 0,
            err: [0; 1024],
        };
        // SAFETY: `raw` and the buffers it points into outlive the
        // call; the entry point reads exactly `raw.len()` arguments
        // whose tags match the declared parameter types.
        unsafe { (self.entry)(raw.as_ptr(), raw.len(), &mut ctl) };
        drop(int_bufs);
        drop(float_bufs);
        if ctl.status != 0 {
            let n = (ctl.err_len as usize).min(ctl.err.len());
            return Err(EvalError::new(
                ErrKind::from_code(ctl.err_kind),
                String::from_utf8_lossy(&ctl.err[..n]).into_owned(),
            ));
        }
        // SAFETY: on success the library filled ret_* for the tag it
        // set; heap results are copied out and handed back to the
        // library's own allocator through forge_free.
        let v = unsafe {
            match ctl.ret_tag {
                0 => Value::Int(ctl.ret_i),
                1 => Value::Float(ctl.ret_f),
                2 => {
                    let bytes = slice_or_empty(ctl.ret_ptr, ctl.ret_len).to_vec();
                    (self.free)(2, ctl.ret_ptr, ctl.ret_len, ctl.ret_cap);
                    Value::Str(String::from_utf8_lossy(&bytes).into_owned())
                }
                3 => {
                    let xs = slice_or_empty(ctl.ret_ptr as *const i64, ctl.ret_len)
                        .iter()
                        .map(|x| Value::Int(*x))
                        .collect();
                    (self.free)(3, ctl.ret_ptr, ctl.ret_len, ctl.ret_cap);
                    Value::Arr(xs)
                }
                _ => {
                    let xs = slice_or_empty(ctl.ret_ptr as *const f64, ctl.ret_len)
                        .iter()
                        .map(|x| Value::Float(*x))
                        .collect();
                    (self.free)(4, ctl.ret_ptr, ctl.ret_len, ctl.ret_cap);
                    Value::Arr(xs)
                }
            }
        };
        Ok(Some((v, ctl.steps)))
    }
}

unsafe fn slice_or_empty<'a, T>(ptr: *const T, len: usize) -> &'a [T] {
    if len == 0 || ptr.is_null() {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }
}

// ---------------------------------------------------------------- Registry

/// The hot-swap registry maps a function name to its compiled
/// implementation. Absence means "use the interpreter".
#[derive(Default)]
pub struct Registry {
    inner: Mutex<HashMap<String, Arc<OptimizedImpl>>>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn is_optimized(&self, name: &str) -> bool {
        self.inner.lock().unwrap().contains_key(name)
    }
    pub fn get(&self, name: &str) -> Option<Arc<OptimizedImpl>> {
        self.inner.lock().unwrap().get(name).cloned()
    }
    pub fn lib_path(&self, name: &str) -> Option<PathBuf> {
        self.get(name).map(|o| o.lib_path.clone())
    }
    pub fn lib_paths(&self) -> Vec<(String, PathBuf)> {
        let m = self.inner.lock().unwrap();
        let mut v: Vec<(String, PathBuf)> = m
            .iter()
            .map(|(n, o)| (n.clone(), o.lib_path.clone()))
            .collect();
        v.sort();
        v
    }

    /// Call with an explicit budget. `None`: not optimized, or the
    /// arguments need the interpreter (see [`OptimizedImpl::call`]).
    /// Returns the value and the step count after the call.
    pub fn call_budgeted(
        &self,
        name: &str,
        args: &[Value],
        budget: NativeBudget,
    ) -> Option<Result<(Value, u64), EvalError>> {
        let imp = self.get(name)?;
        match imp.call(args, budget) {
            Ok(Some(r)) => Some(Ok(r)),
            Ok(None) => None,
            Err(e) => Some(Err(e)),
        }
    }

    /// Typed entry point with the default limits.
    pub fn call_value(&self, name: &str, args: &[Value]) -> Option<Result<Value, String>> {
        self.call_budgeted(name, args, NativeBudget::fresh(Limits::default()))
            .map(|r| r.map(|(v, _)| v).map_err(|e| e.to_string()))
    }

    /// Legacy i64 entry point, for the old int functions.
    pub fn call(&self, name: &str, args: &[i64]) -> Option<Result<i64, String>> {
        let vals: Vec<Value> = args.iter().map(|a| Value::Int(*a)).collect();
        self.call_value(name, &vals)
            .map(|r| r.and_then(|v| v.as_int()))
    }

    fn insert(&self, name: String, imp: OptimizedImpl) {
        self.inner.lock().unwrap().insert(name, Arc::new(imp));
    }

    /// Drop compiled versions built from definitions that no longer
    /// match `program`. Returns the names dropped.
    pub fn invalidate(&self, program: &Program) -> Vec<String> {
        let mut m = self.inner.lock().unwrap();
        let stale: Vec<String> = m
            .iter()
            .filter(|(_, imp)| {
                imp.deps.iter().any(|(n, fp)| {
                    program
                        .get(n)
                        .map(|d| d.fingerprint() != *fp)
                        .unwrap_or(true)
                })
            })
            .map(|(n, _)| n.clone())
            .collect();
        for n in &stale {
            m.remove(n);
        }
        let mut stale = stale;
        stale.sort();
        stale
    }
}

// ---------------------------------------------------------------- Proof inputs

fn rand_str(rng: &mut XorShift, max_len: usize) -> String {
    let len = rng.below(max_len as u64 + 1) as usize;
    let mut s = String::new();
    for _ in 0..len {
        let c = (b'a' + (rng.below(3) as u8)) as char;
        s.push(c);
    }
    s
}

fn rand_int_arr(rng: &mut XorShift, max_len: usize, max_val: i64) -> Vec<Value> {
    let len = rng.below(max_len as u64 + 1) as usize;
    (0..len)
        .map(|_| Value::Int(rng.below(max_val as u64) as i64))
        .collect()
}

fn rand_float_arr(rng: &mut XorShift, max_len: usize) -> Vec<Value> {
    let len = 1 + rng.below(max_len as u64) as usize;
    (0..len)
        .map(|_| Value::Float(rng.below(20) as f64 + 0.5))
        .collect()
}

/// Hand-tuned inputs for the built-in demo functions (kept small so
/// the slow interpreter finishes quickly), as Values.
pub fn proof_inputs_value(name: &str, arity: usize) -> Vec<Vec<Value>> {
    let mut rng = XorShift::new(DEFAULT_SEED);
    let mut out: Vec<Vec<Value>> = Vec::with_capacity(1005);
    match name {
        "str_len" => {
            for s in ["", "a", "hello", "hello forge", "forge zero"] {
                out.push(vec![Value::Str(s.into())]);
            }
            for _ in 0..1000 {
                out.push(vec![Value::Str(rand_str(&mut rng, 12))]);
            }
        }
        "concat_len" => {
            for (a, b) in [("", ""), ("hello ", "forge"), ("a", "b")] {
                out.push(vec![Value::Str(a.into()), Value::Str(b.into())]);
            }
            for _ in 0..1000 {
                out.push(vec![
                    Value::Str(rand_str(&mut rng, 8)),
                    Value::Str(rand_str(&mut rng, 8)),
                ]);
            }
        }
        "arr_total" => {
            out.push(vec![Value::Arr(vec![])]);
            out.push(vec![Value::Arr(vec![Value::Int(5)])]);
            for _ in 0..1000 {
                out.push(vec![Value::Arr(rand_int_arr(&mut rng, 6, 20))]);
            }
        }
        "arr_mean" => {
            out.push(vec![Value::Arr(vec![Value::Float(2.5)])]);
            for _ in 0..1000 {
                out.push(vec![Value::Arr(rand_float_arr(&mut rng, 6))]);
            }
        }
        "arr_sum_n" => {
            for e in [0, 1, 2, 5, 10] {
                out.push(vec![Value::Int(e)]);
            }
            for _ in 0..1000 {
                out.push(vec![Value::Int(rng.below(11) as i64)]);
            }
        }
        "float_mean" => {
            for _ in 0..1000 {
                out.push((0..4).map(|_| Value::Int(rng.below(50) as i64)).collect());
            }
        }
        _ => {
            let max = match name {
                "fib" => 13,
                "sum" => 200,
                "is_prime" | "is_prime_from" => 5000,
                "gcd" => 100,
                "float_sum" => 200,
                _ => 50,
            };
            let edges: &[i64] = &[0, 1, 2, 3, 5, 10];
            for &e in edges {
                if arity == 1 {
                    out.push(vec![Value::Int(e)]);
                } else {
                    for &e2 in edges {
                        out.push(vec![Value::Int(e), Value::Int(e2)]);
                    }
                }
            }
            for _ in 0..1000 {
                out.push(
                    (0..arity)
                        .map(|_| Value::Int(rng.below(max) as i64))
                        .collect(),
                );
            }
        }
    }
    out
}

/// Large spot checks for the built-in demo functions.
pub fn large_inputs(name: &str) -> Vec<Vec<Value>> {
    match name {
        "fib" => vec![vec![Value::Int(22)], vec![Value::Int(25)]],
        "sum" => vec![vec![Value::Int(1000)], vec![Value::Int(5000)]],
        "is_prime" => vec![vec![Value::Int(7919)], vec![Value::Int(104729)]],
        "gcd" => vec![
            vec![Value::Int(1071), Value::Int(462)],
            vec![Value::Int(0), Value::Int(5)],
            vec![Value::Int(5), Value::Int(0)],
        ],
        "float_sum" => vec![vec![Value::Int(1000)], vec![Value::Int(5000)]],
        "float_mean" => vec![(1..=4).map(|k| Value::Int(k * 100)).collect()],
        "str_len" => vec![vec![Value::Str("hello forge zero".into())]],
        "concat_len" => vec![vec![
            Value::Str("hello ".into()),
            Value::Str("forge zero".into()),
        ]],
        "arr_total" => vec![vec![Value::Arr((1..=10).map(Value::Int).collect())]],
        "arr_mean" => vec![vec![Value::Arr(vec![
            Value::Float(1.5),
            Value::Float(2.5),
            Value::Float(3.5),
            Value::Float(4.5),
        ])]],
        "arr_sum_n" => vec![vec![Value::Int(10)]],
        _ => vec![],
    }
}

fn rand_int(rng: &mut XorShift) -> i64 {
    match rng.below(100) {
        0..=54 => rng.range(0, 12),
        55..=79 => rng.range(-10, 30),
        80..=94 => rng.range(0, 200),
        _ => rng.range(-10_000, 10_000),
    }
}

fn rand_value(ty: &Type, rng: &mut XorShift, depth: usize) -> Value {
    match ty {
        Type::Int => Value::Int(rand_int(rng)),
        // Quarters keep float arithmetic exact for small sums, so a
        // correct program cannot "mismatch" by rounding order.
        Type::Float => Value::Float(rng.range(-200, 200) as f64 / 4.0),
        Type::Str => {
            if rng.below(5) == 0 {
                Value::Str(rand_int(rng).to_string())
            } else {
                const ALPHA: &[u8] = b"aabbc xyzAB01,.";
                let len = rng.below(9) as usize;
                Value::Str(
                    (0..len)
                        .map(|_| ALPHA[rng.below(ALPHA.len() as u64) as usize] as char)
                        .collect(),
                )
            }
        }
        Type::Arr(e) => {
            let len = if depth > 1 { 0 } else { rng.below(9) as usize };
            Value::Arr((0..len).map(|_| rand_value(e, rng, depth + 1)).collect())
        }
    }
}

fn edge_value(ty: &Type, k: usize) -> Value {
    match ty {
        Type::Int => Value::Int([0, 1, 2, 3, -1, 10, 100, 7][k % 8]),
        Type::Float => Value::Float([0.0, 1.0, -1.0, 0.5, 2.5, 10.0, -0.25, 100.0][k % 8]),
        Type::Str => Value::Str(
            [
                "",
                "a",
                "ab",
                "hello world",
                "42",
                "-7",
                "aaa",
                "Hello, World!",
            ][k % 8]
                .into(),
        ),
        Type::Arr(e) => {
            let lens = [0usize, 1, 3, 3, 2, 2, 10, 1];
            let n = lens[k % 8];
            Value::Arr(
                (0..n)
                    .map(|j| match &**e {
                        Type::Int => Value::Int([1, 2, 3, -5, 10, 0, 7][(j + k) % 7]),
                        Type::Float => Value::Float([1.5, 2.0, -0.5, 3.25, 0.0][(j + k) % 5]),
                        other => edge_value(other, j + k),
                    })
                    .collect(),
            )
        }
    }
}

/// Longest window `mutate` cuts out of a big string or array.
const WINDOW: usize = 64;

fn mutate(v: &Value, rng: &mut XorShift) -> Value {
    match v {
        Value::Int(n) => Value::Int(match rng.below(5) {
            0 => n.wrapping_add(rng.range(-3, 3)),
            1 => n.wrapping_mul(2),
            2 => 0,
            3 => n.wrapping_neg(),
            _ => n.wrapping_add(1),
        }),
        Value::Float(x) => Value::Float(x + rng.range(-4, 4) as f64 / 4.0),
        Value::Str(s) => {
            let mut chars: Vec<char> = s.chars().collect();
            // A big input: half the time take a short window of it, so
            // the variant is cheap to run and still looks like real data.
            if chars.len() > WINDOW && rng.below(2) == 0 {
                let n = 1 + rng.below(WINDOW as u64) as usize;
                let at = rng.below((chars.len() - n) as u64 + 1) as usize;
                return Value::Str(chars[at..at + n].iter().collect());
            }
            match rng.below(3) {
                0 if !chars.is_empty() => {
                    let i = rng.below(chars.len() as u64) as usize;
                    chars.remove(i);
                }
                1 if !chars.is_empty() => {
                    let i = rng.below(chars.len() as u64) as usize;
                    chars[i] = (b'a' + rng.below(26) as u8) as char;
                }
                _ => {
                    let i = rng.below(chars.len() as u64 + 1) as usize;
                    chars.insert(i, (b'a' + rng.below(26) as u8) as char);
                }
            }
            Value::Str(chars.into_iter().collect())
        }
        Value::Arr(items) => {
            if items.len() > WINDOW && rng.below(2) == 0 {
                let n = 1 + rng.below(WINDOW as u64) as usize;
                let at = rng.below((items.len() - n) as u64 + 1) as usize;
                return Value::Arr(items[at..at + n].to_vec());
            }
            let mut items = items.clone();
            match rng.below(4) {
                0 if !items.is_empty() => {
                    let i = rng.below(items.len() as u64) as usize;
                    items[i] = mutate(&items[i], rng);
                }
                1 if !items.is_empty() => {
                    let i = rng.below(items.len() as u64) as usize;
                    items.remove(i);
                }
                2 if !items.is_empty() => {
                    let i = rng.below(items.len() as u64) as usize;
                    let x = mutate(&items[i], rng);
                    items.push(x);
                }
                _ => items.reverse(),
            }
            Value::Arr(items)
        }
    }
}

/// Proof inputs for any signature: the caller's own inputs first,
/// then edge cases, then seeded random values and mutations of the
/// caller's inputs. Deterministic for a given seed.
pub fn gen_inputs(def: &FnDef, seed: u64, n: usize, extra: &[Vec<Value>]) -> Vec<Vec<Value>> {
    let mut rng = XorShift::new(seed);
    let types: Vec<Type> = def.params.iter().map(|p| p.ty.clone()).collect();
    let extra: Vec<&Vec<Value>> = extra.iter().filter(|a| a.len() == types.len()).collect();
    let mut out: Vec<Vec<Value>> = extra.iter().map(|a| (*a).clone()).collect();
    if types.is_empty() {
        out.push(vec![]);
        return out;
    }
    for k in 0..8 {
        out.push(types.iter().map(|t| edge_value(t, k)).collect());
    }
    for _ in 0..n {
        if !extra.is_empty() && rng.below(100) < 35 {
            let base = extra[rng.below(extra.len() as u64) as usize];
            let i = rng.below(base.len() as u64) as usize;
            let mut inp = base.clone();
            inp[i] = mutate(&inp[i], &mut rng);
            out.push(inp);
        } else {
            out.push(types.iter().map(|t| rand_value(t, &mut rng, 0)).collect());
        }
    }
    out
}

/// Pure differential check on Values (test helper).
#[cfg(test)]
pub fn verify_value<F, G>(
    inputs: &[Vec<Value>],
    expected: F,
    candidate: G,
) -> (usize, Vec<(Vec<Value>, Value, Value)>)
where
    F: Fn(&[Value]) -> Result<Value, String>,
    G: Fn(&[Value]) -> Result<Value, String>,
{
    let mut mismatches = Vec::new();
    for inp in inputs {
        match (expected(inp), candidate(inp)) {
            (Ok(a), Ok(b)) if a.exact_eq(&b) => {}
            (Ok(a), Ok(b)) => mismatches.push((inp.clone(), a, b)),
            (Err(_), Err(_)) => {}
            (Ok(a), Err(_)) => mismatches.push((inp.clone(), a, Value::Int(i64::MIN))),
            (Err(_), Ok(b)) => mismatches.push((inp.clone(), Value::Int(i64::MIN), b)),
        }
    }
    (inputs.len(), mismatches)
}

/// Legacy i64 differential check (test helper).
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
        match (expected(inp), candidate(inp)) {
            (Ok(a), Ok(b)) if a == b => {}
            (Ok(a), Ok(b)) => mismatches.push((inp.clone(), a, b)),
            (Err(_), Err(_)) => {}
            (Ok(a), Err(_)) => mismatches.push((inp.clone(), a, i64::MIN)),
            (Err(_), Ok(b)) => mismatches.push((inp.clone(), i64::MIN, b)),
        }
    }
    (inputs.len(), mismatches)
}

// ---------------------------------------------------------------- Compile + load

/// Base directory for optimizer work dirs, first writable of:
/// `$FORGE_OPT_DIR`, the per-user cache dir (`$XDG_CACHE_HOME` or
/// `~/.cache` on Linux, `~/Library/Caches` on macOS, `%LOCALAPPDATA%`
/// on Windows) under `forge-zero/opt`, then the system temp dir.
/// The cache dir comes before temp because `/tmp` is often a small
/// tmpfs or mounted `noexec`, which breaks loading the compiled library.
fn opt_base_dir() -> PathBuf {
    let env = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(d) = env("FORGE_OPT_DIR") {
        candidates.push(d);
    }
    let cache = if cfg!(windows) {
        env("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        env("HOME").map(|h| h.join("Library").join("Caches"))
    } else {
        env("XDG_CACHE_HOME").or_else(|| env("HOME").map(|h| h.join(".cache")))
    };
    if let Some(c) = cache {
        candidates.push(c.join("forge-zero").join("opt"));
    }
    candidates.push(std::env::temp_dir().join("forge-zero-opt"));
    for dir in candidates {
        if std::fs::create_dir_all(&dir).is_ok() {
            return dir;
        }
    }
    std::env::temp_dir()
}

/// Remove optimizer work dirs older than 1 hour. Best effort.
fn prune_stale_opt_dirs(base: &Path) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with("forge-zero-opt-") {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        if let Ok(age) = now.duration_since(modified) {
            if age.as_secs() > 60 * 60 {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
}

/// A fresh, per-invocation work directory for one compile, so
/// concurrent compiles never share files.
pub fn opt_dir() -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let base = opt_base_dir();
    prune_stale_opt_dirs(&base);
    base.join(format!("forge-zero-opt-{}-{n}", std::process::id()))
}

pub fn compile_rust_to_cdylib(source: &str, fn_name: &str) -> Result<(PathBuf, PathBuf), String> {
    let dir = opt_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir {dir:?}: {e}"))?;
    let src_path = dir.join(format!("{fn_name}.rs"));
    let lib_path = dir.join(format!(
        "{}{fn_name}{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ));
    std::fs::write(&src_path, source).map_err(|e| format!("write {src_path:?}: {e}"))?;
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    // -C strip=symbols drops the symbol table (the .so shrinks from
    // ~4.5 MB to ~0.3 MB); the dynamic symbols dlsym needs are kept.
    // panic=unwind (the default) is required: compiled code reports
    // errors by unwinding to its own catch_unwind.
    let out = Command::new(rustc)
        .args([
            "-O",
            "--edition",
            "2021",
            "-C",
            "strip=symbols",
            "-C",
            "panic=unwind",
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
            "rustc failed for {fn_name}:\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok((src_path, lib_path))
}

/// # Safety
/// `lib_path` must be a library produced by `compile_rust_to_cdylib`
/// from `gen_rust(program, &def.name)`.
pub unsafe fn load_cdylib(lib_path: &Path, def: &FnDef) -> Result<OptimizedImpl, String> {
    let lib = unsafe { libloading::Library::new(lib_path) }
        .map_err(|e| format!("dlopen {lib_path:?}: {e}"))?;
    let abi: libloading::Symbol<AbiFn> = unsafe { lib.get(b"forge_abi_version") }
        .map_err(|e| format!("dlsym forge_abi_version: {e}"))?;
    let v = unsafe { abi() };
    if v != ABI_VERSION {
        return Err(format!("library ABI {v}, expected {ABI_VERSION}"));
    }
    let sym = entry_symbol(&def.name);
    let entry: libloading::Symbol<EntryFn> =
        unsafe { lib.get(sym.as_bytes()) }.map_err(|e| format!("dlsym {sym}: {e}"))?;
    let entry = *entry;
    let free: libloading::Symbol<FreeFn> =
        unsafe { lib.get(b"forge_free") }.map_err(|e| format!("dlsym forge_free: {e}"))?;
    let free = *free;
    Ok(OptimizedImpl {
        lib,
        entry,
        free,
        def: def.clone(),
        lib_path: lib_path.to_path_buf(),
        rust_source_path: PathBuf::new(),
        deps: Vec::new(),
    })
}

// ---------------------------------------------------------------- Optimize report

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptStatus {
    /// Proof passed, the compiled version is live.
    Swapped,
    /// The engines disagreed on at least one input.
    Rejected,
    /// Too few inputs ran successfully to call it proven.
    InsufficientInputs,
    /// The function uses something the compiler cannot express.
    Unsupported,
    /// rustc rejected the generated code.
    CompileFailed,
    /// No rustc on PATH.
    Unavailable,
}

impl OptStatus {
    pub fn name(self) -> &'static str {
        match self {
            OptStatus::Swapped => "swapped",
            OptStatus::Rejected => "rejected",
            OptStatus::InsufficientInputs => "insufficient_inputs",
            OptStatus::Unsupported => "unsupported",
            OptStatus::CompileFailed => "compile_failed",
            OptStatus::Unavailable => "unavailable",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Mismatch {
    pub input: Vec<Value>,
    pub interpreter: Result<Value, String>,
    pub native: Result<Value, String>,
    pub note: Option<String>,
}

impl Mismatch {
    pub fn describe(&self) -> String {
        fn short(v: &Value) -> String {
            let s = literal(v);
            if s.len() <= 120 {
                return s;
            }
            let cut = (0..=100)
                .rev()
                .find(|i| s.is_char_boundary(*i))
                .unwrap_or(0);
            format!("{}… ({} chars)", &s[..cut], s.len())
        }
        let show = |r: &Result<Value, String>| match r {
            Ok(v) => short(v),
            Err(e) => format!("error: {e}"),
        };
        let args: Vec<String> = self.input.iter().map(short).collect();
        let mut s = format!(
            "({}): interpreter {} vs compiled {}",
            args.join(", "),
            show(&self.interpreter),
            show(&self.native)
        );
        if let Some(n) = &self.note {
            s.push_str(&format!(" ({n})"));
        }
        s
    }
}

#[derive(Debug, Clone)]
pub struct OptimizeReport {
    pub function: String,
    pub status: OptStatus,
    pub reason: Option<String>,
    /// Inputs where the interpreter returned a value.
    pub tested: usize,
    /// Inputs where both engines failed the same way.
    pub both_error: usize,
    /// Inconclusive inputs (the interpreter hit its time limit).
    pub skipped: usize,
    pub large_tested: usize,
    pub mismatches: usize,
    pub mismatch_examples: Vec<Mismatch>,
    pub oracle_checked: bool,
    pub seed: u64,
    pub swapped: bool,
    pub before_ns_per_call: u128,
    pub after_ns_per_call: u128,
    pub speedup: f64,
    pub bench_arg: Vec<Value>,
    pub rust_source_path: PathBuf,
    pub lib_path: PathBuf,
    pub compile_ms: u128,
    pub proof_ms: u128,
}

impl OptimizeReport {
    fn new(function: &str, status: OptStatus, reason: Option<String>, seed: u64) -> Self {
        Self {
            function: function.to_string(),
            status,
            reason,
            tested: 0,
            both_error: 0,
            skipped: 0,
            large_tested: 0,
            mismatches: 0,
            mismatch_examples: Vec::new(),
            oracle_checked: false,
            seed,
            swapped: false,
            before_ns_per_call: 0,
            after_ns_per_call: 0,
            speedup: 0.0,
            bench_arg: Vec::new(),
            rust_source_path: PathBuf::new(),
            lib_path: PathBuf::new(),
            compile_ms: 0,
            proof_ms: 0,
        }
    }
}

/// How to prove a function.
#[derive(Debug, Clone)]
pub struct ProofConfig {
    pub seed: u64,
    /// Number of generated inputs (on top of edges and `extra`).
    pub inputs: usize,
    /// Inputs to test first: an agent's test cases.
    pub extra: Vec<Vec<Value>>,
    /// Step budget per generated input (keeps the proof fast; an
    /// input that exhausts it must exhaust it in both engines).
    pub input_steps: u64,
    /// Stop generating new proof work after this long.
    pub time_budget: Duration,
    /// Successful inputs required before swapping.
    pub min_tested: usize,
    /// Limits for the caller's own inputs and for benchmarking.
    pub limits: Limits,
}

impl Default for ProofConfig {
    fn default() -> Self {
        Self {
            seed: DEFAULT_SEED,
            inputs: 1000,
            extra: Vec::new(),
            input_steps: 20_000,
            time_budget: Duration::from_secs(20),
            min_tested: 30,
            limits: Limits::default(),
        }
    }
}

pub fn bench_arg_for(name: &str) -> Vec<Value> {
    match name {
        "fib" => vec![Value::Int(25)],
        "sum" => vec![Value::Int(10000)],
        "is_prime" => vec![Value::Int(7919)],
        "is_prime_from" => vec![Value::Int(7919), Value::Int(2)],
        "gcd" => vec![Value::Int(1071), Value::Int(462)],
        "float_sum" => vec![Value::Int(1000)],
        "float_mean" => vec![
            Value::Int(10),
            Value::Int(20),
            Value::Int(30),
            Value::Int(40),
        ],
        "str_len" => vec![Value::Str("hello forge zero".into())],
        "concat_len" => vec![Value::Str("hello ".into()), Value::Str("forge".into())],
        "arr_total" => vec![Value::Arr((1..=10).map(Value::Int).collect())],
        "arr_mean" => vec![Value::Arr(vec![
            Value::Float(1.5),
            Value::Float(2.5),
            Value::Float(3.5),
            Value::Float(4.5),
        ])],
        "arr_sum_n" => vec![Value::Int(10)],
        _ => vec![Value::Int(10)],
    }
}

/// Time `f` until at least `min_total` has passed (and at least
/// `min_reps` calls), up to `max_reps`. Returns ns per call.
fn time_adaptive<F: FnMut()>(mut f: F, min_total: Duration, min_reps: u64, max_reps: u64) -> u128 {
    let start = Instant::now();
    let mut reps = 0u64;
    while reps < max_reps && (reps < min_reps || start.elapsed() < min_total) {
        f();
        reps += 1;
    }
    start.elapsed().as_nanos() / reps.max(1) as u128
}

/// Second proof oracle: a small, independent, iterative Rust
/// implementation of fib / sum / is_prime. The compiled version must
/// match both the interpreter and this oracle for those built-ins.
pub fn oracle_value(name: &str, args: &[Value]) -> Option<Value> {
    match (name, args) {
        ("fib", [Value::Int(n)]) => {
            if *n < 0 {
                return None;
            }
            let (mut a, mut b) = (0i64, 1i64);
            for _ in 0..*n {
                let t = a.wrapping_add(b);
                a = b;
                b = t;
            }
            Some(Value::Int(a))
        }
        ("sum", [Value::Int(n)]) => {
            let mut s = 0i64;
            let mut i = 1i64;
            while i <= *n {
                s = s.wrapping_add(i);
                i += 1;
            }
            Some(Value::Int(s))
        }
        ("is_prime", [Value::Int(n)]) => {
            if *n < 2 {
                return Some(Value::Int(0));
            }
            let mut d = 2i64;
            while d * d <= *n {
                if n % d == 0 {
                    return Some(Value::Int(0));
                }
                d += 1;
            }
            Some(Value::Int(1))
        }
        _ => None,
    }
}

/// Is `def` exactly the built-in demo definition of the same name?
/// Only then do the hand-tuned inputs and the oracle apply.
pub fn is_builtin_definition(def: &FnDef) -> bool {
    static DEFAULTS: OnceLock<Program> = OnceLock::new();
    let defaults = DEFAULTS.get_or_init(|| parse_program(DEFAULT_PROGRAM).unwrap_or_default());
    defaults
        .get(&def.name)
        .map(|d| d.fingerprint() == def.fingerprint())
        .unwrap_or(false)
}

/// Prove then hot-swap, legacy shape: an `Err` when the function
/// could not even be compiled, otherwise the report (check
/// `swapped`).
pub fn prove_and_swap(
    registry: &Registry,
    program: &Program,
    fn_name: &str,
) -> Result<OptimizeReport, String> {
    let rep = prove_and_swap_with(registry, program, fn_name, &ProofConfig::default());
    match rep.status {
        OptStatus::Unsupported | OptStatus::CompileFailed | OptStatus::Unavailable => {
            Err(rep.reason.unwrap_or_else(|| rep.status.name().to_string()))
        }
        _ => Ok(rep),
    }
}

struct ProofOutcome {
    tested: usize,
    both_error: usize,
    skipped: usize,
    mismatches: Vec<Mismatch>,
    oracle_checked: bool,
    /// The successful input with the most steps: the benchmark input.
    heaviest: Option<(u64, Vec<Value>)>,
    out_of_time: bool,
}

fn run_proof(
    program: &Program,
    imp: &OptimizedImpl,
    inputs: &[(Vec<Value>, Limits)],
    builtin: bool,
    time_budget: Duration,
) -> ProofOutcome {
    let name = &imp.def.name;
    let mut o = ProofOutcome {
        tested: 0,
        both_error: 0,
        skipped: 0,
        mismatches: Vec::new(),
        oracle_checked: false,
        heaviest: None,
        out_of_time: false,
    };
    let start = Instant::now();
    for (done, (inp, limits)) in inputs.iter().enumerate() {
        if start.elapsed() > time_budget {
            o.out_of_time = true;
            break;
        }
        // A function that fails on everything cannot be proven; stop
        // early instead of spending the whole budget on errors.
        if done >= 60 && o.tested == 0 {
            break;
        }
        let mut interp = Interp::with_limits(program, *limits);
        let expected = interp.call_checked(name, inp);
        if matches!(&expected, Err(e) if e.kind == ErrKind::Timeout) {
            o.skipped += 1;
            continue;
        }
        let interp_steps = interp.steps;
        let got = match imp.call(inp, NativeBudget::fresh(*limits)) {
            Ok(None) => {
                o.skipped += 1;
                continue;
            }
            Ok(Some(r)) => Ok(r),
            Err(e) if e.kind == ErrKind::Timeout => {
                o.skipped += 1;
                continue;
            }
            Err(e) => Err(e),
        };
        let mismatch = |note: Option<String>| Mismatch {
            input: inp.clone(),
            interpreter: expected.clone().map_err(|e| e.message.clone()),
            native: got.clone().map(|r| r.0).map_err(|e| e.message.clone()),
            note,
        };
        match (&expected, &got) {
            (Ok(a), Ok((b, steps))) if a.exact_eq(b) => {
                if *steps != interp_steps {
                    o.mismatches.push(mismatch(Some(format!(
                        "same value but {interp_steps} steps interpreted vs {steps} compiled"
                    ))));
                    continue;
                }
                o.tested += 1;
                if o.heaviest
                    .as_ref()
                    .map(|(s, _)| *steps > *s)
                    .unwrap_or(true)
                {
                    o.heaviest = Some((*steps, inp.clone()));
                }
                if builtin {
                    if let Some(oracle) = oracle_value(name, inp) {
                        o.oracle_checked = true;
                        if !oracle.exact_eq(b) {
                            o.mismatches.push(Mismatch {
                                input: inp.clone(),
                                interpreter: Ok(oracle),
                                native: Ok(b.clone()),
                                note: Some("disagrees with the independent oracle".into()),
                            });
                        }
                    }
                }
            }
            (Err(_), Err(_)) => o.both_error += 1,
            _ => o.mismatches.push(mismatch(None)),
        }
    }
    o
}

/// Compile `fn_name`, prove it against the interpreter, and swap it
/// into `registry` if the proof passes. Never panics on bad code;
/// every outcome is a report.
pub fn prove_and_swap_with(
    registry: &Registry,
    program: &Program,
    fn_name: &str,
    cfg: &ProofConfig,
) -> OptimizeReport {
    let Some(def) = program.get(fn_name).cloned() else {
        return OptimizeReport::new(
            fn_name,
            OptStatus::Unsupported,
            Some(format!("unknown function `{fn_name}`")),
            cfg.seed,
        );
    };
    let source = match gen_rust(program, fn_name) {
        Ok(s) => s,
        Err(e) => return OptimizeReport::new(fn_name, OptStatus::Unsupported, Some(e), cfg.seed),
    };
    let t_compile = Instant::now();
    let (src_path, lib_path) = match compile_rust_to_cdylib(&source, fn_name) {
        Ok(p) => p,
        Err(e) => {
            let status = if e.starts_with("failed to run rustc") {
                OptStatus::Unavailable
            } else {
                OptStatus::CompileFailed
            };
            let reason = if status == OptStatus::Unavailable {
                format!("{e} (optimizing needs rustc on PATH; everything else works without it)")
            } else {
                // The first rustc error line is enough to tell what
                // construct tripped it; the full log is in the work dir.
                let first = e
                    .lines()
                    .find(|l| l.starts_with("error"))
                    .unwrap_or("rustc error")
                    .to_string();
                format!(
                    "the generated Rust did not compile ({first}). This is a Forge code generator bug, not a bug in your function; it keeps running in the interpreter"
                )
            };
            return OptimizeReport::new(fn_name, status, Some(reason), cfg.seed);
        }
    };
    let compile_ms = t_compile.elapsed().as_millis();
    let mut imp = match unsafe { load_cdylib(&lib_path, &def) } {
        Ok(i) => i,
        Err(e) => return OptimizeReport::new(fn_name, OptStatus::CompileFailed, Some(e), cfg.seed),
    };
    imp.rust_source_path = src_path.clone();
    imp.deps = program
        .reachable(fn_name)
        .into_iter()
        .map(|n| {
            let fp = program.funcs[&n].fingerprint();
            (n, fp)
        })
        .collect();

    let builtin = is_builtin_definition(&def);
    let proof_limits = Limits {
        max_steps: cfg.input_steps,
        ..cfg.limits
    };
    let mut inputs: Vec<(Vec<Value>, Limits)> = cfg
        .extra
        .iter()
        .filter(|a| a.len() == def.params.len())
        .map(|a| (a.clone(), cfg.limits))
        .collect();
    let mut large_len = 0;
    if builtin {
        let big = Limits {
            max_steps: 5_000_000,
            ..cfg.limits
        };
        for inp in proof_inputs_value(fn_name, def.params.len()) {
            inputs.push((inp, proof_limits));
        }
        let large = large_inputs(fn_name);
        large_len = large.len();
        for inp in large {
            inputs.push((inp, big));
        }
    } else {
        for inp in gen_inputs(&def, cfg.seed, cfg.inputs, &cfg.extra)
            .into_iter()
            .skip(inputs.len())
        {
            inputs.push((inp, proof_limits));
        }
    }

    // Proof and benchmark run on a big-stack thread: the interpreter
    // recurses on the Rust stack.
    let program_c = program.clone();
    let imp = Arc::new(imp);
    let imp_c = Arc::clone(&imp);
    let time_budget = cfg.time_budget;
    let bench_limits = cfg.limits;
    let fixed_bench = if builtin {
        Some(bench_arg_for(fn_name))
    } else {
        None
    };
    let name_c = fn_name.to_string();
    let t_proof = Instant::now();
    let (o, timing) = crate::lang::run_big_stack(move || {
        let o = run_proof(&program_c, &imp_c, &inputs, builtin, time_budget);
        let mut timing = None;
        if o.mismatches.is_empty() {
            let arg = fixed_bench.or_else(|| o.heaviest.as_ref().map(|(_, a)| a.clone()));
            if let Some(arg) = arg {
                let mut interp = Interp::with_limits(&program_c, bench_limits);
                let before = time_adaptive(
                    || {
                        let _ = interp.call_checked(&name_c, &arg);
                    },
                    Duration::from_millis(60),
                    3,
                    2_000,
                );
                let after = time_adaptive(
                    || {
                        let _ = imp_c.call(&arg, NativeBudget::fresh(bench_limits));
                    },
                    Duration::from_millis(30),
                    10,
                    1_000_000,
                );
                timing = Some((arg, before, after));
            }
        }
        (o, timing)
    });
    let mut rep = OptimizeReport::new(fn_name, OptStatus::Rejected, None, cfg.seed);
    rep.tested = o.tested;
    rep.both_error = o.both_error;
    rep.skipped = o.skipped;
    rep.large_tested = large_len;
    rep.mismatches = o.mismatches.len();
    rep.mismatch_examples = o.mismatches.into_iter().take(5).collect();
    rep.oracle_checked = o.oracle_checked;
    rep.rust_source_path = src_path;
    rep.lib_path = lib_path;
    rep.compile_ms = compile_ms;
    rep.proof_ms = t_proof.elapsed().as_millis();
    if rep.mismatches > 0 {
        rep.reason = Some(format!(
            "the compiled version disagreed with the interpreter on {} input{}, e.g. {}",
            rep.mismatches,
            if rep.mismatches == 1 { "" } else { "s" },
            rep.mismatch_examples[0].describe()
        ));
        return rep;
    }
    // A function with no parameters has exactly one input.
    let need = if def.params.is_empty() {
        1
    } else {
        cfg.min_tested
    };
    if rep.tested < need {
        rep.status = OptStatus::InsufficientInputs;
        rep.reason = Some(format!(
            "only {} proof input{} ran without error ({} failed in both engines{}); {} needed. Add test cases with valid inputs so the proof has more to check",
            rep.tested,
            if rep.tested == 1 { "" } else { "s" },
            rep.both_error,
            if o.out_of_time { ", proof time budget reached" } else { "" },
            need
        ));
        return rep;
    }
    if let Some((arg, before, after)) = timing {
        rep.bench_arg = arg;
        rep.before_ns_per_call = before;
        rep.after_ns_per_call = after;
        rep.speedup = if after == 0 {
            f64::INFINITY
        } else {
            before as f64 / after as f64
        };
    }
    rep.status = OptStatus::Swapped;
    rep.swapped = true;
    match Arc::try_unwrap(imp) {
        Ok(imp) => registry.insert(fn_name.to_string(), imp),
        Err(_) => {
            rep.status = OptStatus::CompileFailed;
            rep.swapped = false;
            rep.reason = Some("internal: compiled library still in use".into());
        }
    }
    rep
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

    fn ints(v: &[i64]) -> Value {
        Value::Arr(v.iter().map(|n| Value::Int(*n)).collect())
    }

    #[test]
    fn oracle_matches_interpreter_on_proof_inputs() {
        let prog = parse_program(DEFAULT_PROGRAM).unwrap();
        let mut interp = Interp::new(&prog);
        for name in ["fib", "sum", "is_prime"] {
            let inputs = proof_inputs_value(name, 1);
            for inp in inputs.iter().chain(large_inputs(name).iter()) {
                let expected = interp.call_value(name, inp).unwrap();
                let oracle = oracle_value(name, inp).unwrap();
                assert_eq!(expected, oracle, "{name}({inp:?})");
            }
        }
    }

    #[test]
    fn oracle_values_are_correct() {
        assert_eq!(oracle_value("fib", &[Value::Int(10)]), Some(Value::Int(55)));
        assert_eq!(
            oracle_value("sum", &[Value::Int(100)]),
            Some(Value::Int(5050))
        );
        assert_eq!(
            oracle_value("is_prime", &[Value::Int(7919)]),
            Some(Value::Int(1))
        );
        assert_eq!(
            oracle_value("is_prime", &[Value::Int(8)]),
            Some(Value::Int(0))
        );
        assert_eq!(oracle_value("gcd", &[Value::Int(12), Value::Int(18)]), None);
    }

    #[test]
    fn generated_inputs_follow_the_types_and_the_seed() {
        let prog = parse_program("fn f(xs: [int], s: str, x: float) -> int = len(xs)").unwrap();
        let def = prog.get("f").unwrap();
        let extra = vec![vec![
            ints(&[1, 2]),
            Value::Str("hi".into()),
            Value::Float(1.0),
        ]];
        let a = gen_inputs(def, 7, 200, &extra);
        let b = gen_inputs(def, 7, 200, &extra);
        let c = gen_inputs(def, 8, 200, &extra);
        assert_eq!(a, b, "same seed, same inputs");
        assert_ne!(a, c, "different seed, different inputs");
        assert_eq!(a[0], extra[0], "caller's inputs come first");
        for inp in &a {
            assert!(matches!(inp[0], Value::Arr(_)));
            assert!(matches!(inp[1], Value::Str(_)));
            assert!(matches!(inp[2], Value::Float(_)));
        }
    }

    #[test]
    fn errors_in_both_engines_count_as_agreement() {
        // is_prime_from(n, 0) is "modulo by zero" in both engines.
        // The old proof had to skip such inputs because compiled code
        // aborted the process on them; now both engines report the
        // error and the proof compares it.
        let prog = parse_program(
            "fn is_prime(n) = if n < 2 { 0 } else { is_prime_from(n, 2) }\nfn is_prime_from(n, d) = if d * d > n { 1 } else if n % d == 0 { 0 } else { is_prime_from(n, d + 1) }",
        )
        .unwrap();
        let registry = Registry::new();
        let rep = prove_and_swap(&registry, &prog, "is_prime_from").unwrap();
        assert!(rep.swapped, "{:?}", rep.reason);
        assert!(rep.both_error > 0, "d=0 inputs should fail in both engines");
        assert_eq!(rep.mismatches, 0);
        // And calling the compiled version with d=0 is an error, not
        // a crash.
        let e = registry
            .call_value("is_prime_from", &[Value::Int(7), Value::Int(0)])
            .unwrap()
            .unwrap_err();
        assert!(e.contains("modulo by zero"), "{e}");
    }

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
    fn proof_rejects_broken_float_and_string_candidates() {
        let (_t, m) = verify_value(
            &[vec![Value::Float(2.0)], vec![Value::Float(3.5)]],
            |a: &[Value]| Ok(Value::Float(a[0].as_float().unwrap() * 2.0)),
            |a: &[Value]| Ok(Value::Float(a[0].as_float().unwrap() * 2.0 + 0.5)),
        );
        assert!(!m.is_empty());
        let (_t, m) = verify_value(
            &[vec![Value::Str("hi".into())]],
            |a: &[Value]| Ok(Value::Int(a[0].as_str().unwrap().len() as i64)),
            |a: &[Value]| Ok(Value::Int(a[0].as_str().unwrap().len() as i64 + 1)),
        );
        assert!(!m.is_empty());
    }

    #[test]
    fn optimize_fib_swaps_and_matches() {
        let prog = parse_program(DEFAULT_PROGRAM).unwrap();
        let reg = Registry::new();
        let rep = prove_and_swap(&reg, &prog, "fib").unwrap();
        assert!(rep.swapped, "fib should swap: {:?}", rep.reason);
        assert!(rep.tested >= 1000, "tested {}", rep.tested);
        assert!(rep.oracle_checked);
        assert!(rep.speedup > 5.0, "speedup {} is too low", rep.speedup);
        assert_eq!(reg.call("fib", &[10]).unwrap().unwrap(), 55);
        assert_eq!(reg.call("fib", &[20]).unwrap().unwrap(), 6765);
    }

    #[test]
    fn optimize_float_sum_swaps_and_matches() {
        let prog = parse_program(DEFAULT_PROGRAM).unwrap();
        let reg = Registry::new();
        let rep = prove_and_swap(&reg, &prog, "float_sum").unwrap();
        assert!(rep.swapped, "{:?}", rep.reason);
        assert!(rep.tested >= 1000);
        let got = reg
            .call_value("float_sum", &[Value::Int(100)])
            .unwrap()
            .unwrap();
        assert_eq!(got, Value::Float(5050.0));
    }

    #[test]
    fn optimize_str_len_swaps_and_matches() {
        let prog = parse_program(DEFAULT_PROGRAM).unwrap();
        let reg = Registry::new();
        let rep = prove_and_swap(&reg, &prog, "str_len").unwrap();
        assert!(rep.swapped, "{:?}", rep.reason);
        let got = reg
            .call_value("str_len", &[Value::Str("hello forge".into())])
            .unwrap()
            .unwrap();
        assert_eq!(got, Value::Int(11));
    }

    #[test]
    fn optimize_arr_total_swaps_and_matches() {
        let prog = parse_program(DEFAULT_PROGRAM).unwrap();
        let reg = Registry::new();
        let rep = prove_and_swap(&reg, &prog, "arr_total").unwrap();
        assert!(rep.swapped, "{:?}", rep.reason);
        let got = reg
            .call_value("arr_total", &[ints(&[1, 2, 3])])
            .unwrap()
            .unwrap();
        assert_eq!(got, Value::Int(6));
    }

    #[test]
    fn optimize_arity_four_float_mean() {
        let prog = parse_program(DEFAULT_PROGRAM).unwrap();
        let reg = Registry::new();
        let rep = prove_and_swap(&reg, &prog, "float_mean").unwrap();
        assert!(rep.swapped, "{:?}", rep.reason);
        let args: Vec<Value> = [10, 20, 30, 40].iter().map(|n| Value::Int(*n)).collect();
        let got = reg.call_value("float_mean", &args).unwrap().unwrap();
        assert_eq!(got, Value::Float(25.0));
    }

    /// A realistic agent-written program: mixed types, a helper,
    /// string and array returns, builtins. It must compile, prove and
    /// then give the interpreter's exact answers.
    #[test]
    fn optimize_user_program_with_string_and_array_returns() {
        let src = r#"
            fn clamp(x: int, lo: int, hi: int) -> int = max(lo, min(x, hi))
            fn normalize(xs: [int], lo: int, hi: int) -> [int] = {
                let out = [];
                let i = 0;
                while i < len(xs) { out = push(out, clamp(xs[i], lo, hi)); i = i + 1; }
                out
            }
            fn label(xs: [int]) -> str = {
                let s = "";
                let i = 0;
                while i < len(xs) {
                    if i > 0 { s = s + ","; }
                    s = s + str(xs[i]);
                    i = i + 1;
                }
                "[" + s + "] mean=" + str(if len(xs) == 0 { 0.0 } else { mean_arr(xs) })
            }
            fn scale(xs: [float], k: float) -> [float] = {
                let out = [0.0]; out = [];
                let i = 0;
                while i < len(xs) { out = push(out, xs[i] * k); i = i + 1; }
                out
            }
        "#;
        let prog = parse_program(src).unwrap();
        let reg = Registry::new();
        for name in ["normalize", "label"] {
            let rep = prove_and_swap(&reg, &prog, name).unwrap();
            assert!(rep.swapped, "{name}: {:?}", rep.reason);
            assert!(rep.tested >= 500, "{name}: tested {}", rep.tested);
        }
        let got = reg
            .call_value(
                "normalize",
                &[ints(&[-5, 3, 99]), Value::Int(0), Value::Int(10)],
            )
            .unwrap()
            .unwrap();
        assert_eq!(got, ints(&[0, 3, 10]));
        let got = reg
            .call_value("label", &[ints(&[1, 2, 4])])
            .unwrap()
            .unwrap();
        assert_eq!(got, Value::Str("[1,2,4] mean=2.3333333333333335".into()));
    }

    /// for / loop / break / continue / return / op= / char literals
    /// compile, prove, and give the interpreter's values and steps.
    #[test]
    fn optimize_loops_and_early_returns() {
        let src = r#"
            fn tri_incl(n: int) -> int = { let s = 0; for i in 1..=n { s += i; } s }
            fn first_neg(xs: [int]) -> int = { for i in 0..len(xs) { if xs[i] < 0 { return i; } } -1 }
            fn evens(xs: [int]) -> [int] = { let out = []; for x in xs { if x % 2 != 0 { continue; } out = push(out, x); } out }
            fn until(n: int) -> int = { let i = 0; loop { if i * i > n { break; } i += 1; } i }
            fn pairs(n: int) -> int = { let c = 0; for i in 0..n { for j in 0..n { if j > i { break; } c += 1; } } c }
            fn vowels(s: str) -> int = { let n = 0; for c in s { if c == 'a' || c == 'e' || c == 'i' || c == 'o' || c == 'u' { n += 1; } } n }
            fn shout(s: str) -> str = { let o = ""; for c in s { if c >= 'a' && c <= 'z' { o += chr(c - 32); } else { o += chr(c); } } o }
            fn scale(xs: [float], k: float) -> [float] = { for i in 0..len(xs) { xs[i] *= k; } xs }
            fn mean_ret(xs: [int]) -> float = { if len(xs) == 0 { return 0; } mean_arr(xs) }
            fn sign(x: int) -> int = { if x < 0 { return -1 } if x == 0 { return 0 } 1 }
            fn signs(n: int) -> int = { let s = 0; for i in 0..n { s += sign(i - 3); } s }
        "#;
        let prog = parse_program(src).unwrap();
        let reg = Registry::new();
        for name in [
            "tri_incl",
            "first_neg",
            "evens",
            "until",
            "pairs",
            "vowels",
            "shout",
            "scale",
            "mean_ret",
            "signs",
        ] {
            let rep = prove_and_swap(&reg, &prog, name).unwrap();
            assert!(rep.swapped, "{name}: {:?}", rep.reason);
            assert_eq!(rep.mismatches, 0, "{name}");
        }
        let cases: Vec<(&str, Vec<Value>)> = vec![
            ("tri_incl", vec![Value::Int(100)]),
            ("first_neg", vec![ints(&[3, 4, -2, 5])]),
            ("evens", vec![ints(&[1, 2, 3, 4, 6])]),
            ("until", vec![Value::Int(50)]),
            ("pairs", vec![Value::Int(6)]),
            ("vowels", vec![Value::Str("education".into())]),
            ("shout", vec![Value::Str("Hello, world".into())]),
            (
                "scale",
                vec![
                    Value::Arr(vec![Value::Float(1.5), Value::Float(2.0)]),
                    Value::Float(3.0),
                ],
            ),
            ("mean_ret", vec![ints(&[])]),
            ("signs", vec![Value::Int(10)]),
        ];
        for (name, args) in cases {
            let mut it = Interp::new(&prog);
            let want = it.call_value(name, &args).unwrap();
            let (got, steps) = reg
                .call_budgeted(name, &args, NativeBudget::fresh(Limits::default()))
                .unwrap()
                .unwrap();
            assert_eq!(got, want, "{name}");
            assert_eq!(steps, it.steps, "{name}: step counts differ");
        }
        // An early return still restores the call depth: 5000 calls
        // to `sign` in a row stay far below the depth limit of 2000.
        let r = reg
            .call_budgeted(
                "signs",
                &[Value::Int(5_000)],
                NativeBudget::fresh(Limits::default()),
            )
            .unwrap();
        assert_eq!(r.unwrap().0, Value::Int(5_000 - 3 - 3 - 1));
    }

    #[test]
    fn compiled_code_honours_the_step_budget_and_never_crashes() {
        let src = r#"
            fn spin(n: int) -> int = { while 1 { n = n + 1; } n }
            fn spin_some(n: int) -> int = { let i = 0; while i < n { i = i + 1; } i }
            fn pick(xs: [int], i: int) -> int = xs[i] / (i - 2)
            fn deep(n: int) -> int = if n == 0 { 0 } else { 1 + deep(n - 1) }
        "#;
        let prog = parse_program(src).unwrap();
        let reg = Registry::new();
        // spin errors on every input, so it can never be proven...
        let rep = prove_and_swap(&reg, &prog, "spin").unwrap();
        assert_eq!(rep.status, OptStatus::InsufficientInputs);
        // ...but the compiled code still stops on the budget.
        for name in ["spin_some", "pick", "deep"] {
            let rep = prove_and_swap(&reg, &prog, name).unwrap();
            assert!(rep.swapped, "{name}: {:?}", rep.reason);
        }
        let limits = Limits {
            max_steps: 1_000,
            ..Limits::default()
        };
        let r = reg
            .call_budgeted(
                "spin_some",
                &[Value::Int(5_000)],
                NativeBudget::fresh(limits),
            )
            .unwrap();
        assert_eq!(r.unwrap_err().kind, ErrKind::StepLimit);
        let r = reg
            .call_budgeted("spin_some", &[Value::Int(998)], NativeBudget::fresh(limits))
            .unwrap();
        assert_eq!(r.unwrap(), (Value::Int(998), 999));
        // Out of bounds, division by zero, i64::MIN / -1, depth.
        let e = reg
            .call_value("pick", &[ints(&[1]), Value::Int(5)])
            .unwrap()
            .unwrap_err();
        assert!(e.contains("out of bounds"), "{e}");
        let e = reg
            .call_value("pick", &[ints(&[1, 2, 3]), Value::Int(2)])
            .unwrap()
            .unwrap_err();
        assert!(e.contains("division by zero"), "{e}");
        let v = reg
            .call_value("pick", &[ints(&[i64::MIN, 0, 0, 0]), Value::Int(1)])
            .unwrap()
            .unwrap();
        assert_eq!(v, Value::Int(0));
        let r = reg
            .call_budgeted(
                "deep",
                &[Value::Int(1_000_000)],
                NativeBudget::fresh(Limits::default()),
            )
            .unwrap();
        assert_eq!(r.unwrap_err().kind, ErrKind::DepthLimit);
    }

    #[test]
    fn a_wrong_compiled_version_is_rejected() {
        // Simulate a codegen bug: compile one definition, prove it
        // against a program where the same name means something else.
        let real = parse_program("fn f(n: int) -> int = n * 2").unwrap();
        let fake =
            parse_program("fn f(n: int) -> int = n * 2 + (if n == 7 { 1 } else { 0 })").unwrap();
        let source = gen_rust(&fake, "f").unwrap();
        let (_, lib) = compile_rust_to_cdylib(&source, "f").unwrap();
        let imp = unsafe { load_cdylib(&lib, real.get("f").unwrap()) }.unwrap();
        let inputs: Vec<(Vec<Value>, Limits)> = gen_inputs(real.get("f").unwrap(), 1, 300, &[])
            .into_iter()
            .map(|i| (i, Limits::default()))
            .collect();
        let o = run_proof(&real, &imp, &inputs, false, Duration::from_secs(10));
        assert!(
            !o.mismatches.is_empty(),
            "the n == 7 difference must be found"
        );
        assert!(
            o.mismatches[0].describe().contains("(7)"),
            "{}",
            o.mismatches[0].describe()
        );
    }

    #[test]
    fn redefinition_invalidates_compiled_versions() {
        let prog = parse_program(
            "fn helper(n: int) -> int = n + 1\nfn top(n: int) -> int = helper(n) * 2",
        )
        .unwrap();
        let reg = Registry::new();
        assert!(prove_and_swap(&reg, &prog, "top").unwrap().swapped);
        assert!(reg.invalidate(&prog).is_empty());
        let changed = parse_program(
            "fn helper(n: int) -> int = n + 2\nfn top(n: int) -> int = helper(n) * 2",
        )
        .unwrap();
        assert_eq!(reg.invalidate(&changed), vec!["top".to_string()]);
        assert!(!reg.is_optimized("top"));
    }
}
