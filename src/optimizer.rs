//! Self-optimizer: transpile ForgeLang -> Rust, compile to a cdylib
//! with `rustc -O`, load it with libloading, and hot-swap it in --
//! but ONLY after a differential proof passes.
//!
//! Proof: run the interpreter and the compiled version on >=1000
//! deterministic inputs (seeded xorshift RNG + edge cases + a few
//! large spot checks). Values compare with exact equality: floats
//! are deterministic here (integer-valued sums, quarters, means of
//! .5 fractions), strings and arrays compare element-wise. If ANY
//! output differs, do not swap, log the failure, keep the
//! interpreter. This is the whole point of Forge Zero vs a blind
//! rewriter: speed is worthless if it changes answers.
//!
//! Hot-swap: a registry (Mutex<HashMap>) mapping function name to
//! its compiled implementation. Swapping replaces the entry live;
//! no process restart. The loaded cdylib is kept alive in the
//! registry entry so its function pointer stays valid.
//!
//! FFI: optimized entry points return Int or Float only (a heap
//! return would need an out-buffer protocol). String and array
//! *inputs* are passed as (ptr, len); string/array *operations*
//! inside the function are ordinary Rust.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Instant;

use crate::lang::{gen_rust, Interp, Program, Type, Value};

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
    I1(unsafe extern "C" fn(i64) -> i64),
    I2(unsafe extern "C" fn(i64, i64) -> i64),
    I3(unsafe extern "C" fn(i64, i64, i64) -> i64),
    I4(unsafe extern "C" fn(i64, i64, i64, i64) -> i64),
    F1(unsafe extern "C" fn(i64) -> f64),
    F2(unsafe extern "C" fn(i64, i64) -> f64),
    F3(unsafe extern "C" fn(i64, i64, i64) -> f64),
    F4(unsafe extern "C" fn(i64, i64, i64, i64) -> f64),
    S1(unsafe extern "C" fn(*const u8, usize) -> i64),
    S2(unsafe extern "C" fn(*const u8, usize, *const u8, usize) -> i64),
    AI1(unsafe extern "C" fn(*const i64, usize) -> i64),
    AIF1(unsafe extern "C" fn(*const i64, usize) -> f64),
    AF1(unsafe extern "C" fn(*const f64, usize) -> f64),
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
/// interpreter". The interpreter is the default; the registry only
/// holds the optimized overrides.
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
    pub fn lib_path(&self, name: &str) -> Option<PathBuf> {
        self.inner
            .lock()
            .unwrap()
            .get(name)
            .map(|o| o.lib_path.clone())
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

    /// Legacy i64 entry point, for the old int functions.
    pub fn call(&self, name: &str, args: &[i64]) -> Option<Result<i64, String>> {
        let vals: Vec<Value> = args.iter().map(|a| Value::Int(*a)).collect();
        self.call_value(name, &vals)
            .map(|r| r.and_then(|v| v.as_int()))
    }

    /// Typed entry point. String/array arguments are passed to the
    /// native function as (ptr, len); the buffers live on this
    /// stack frame for the duration of the call.
    pub fn call_value(&self, name: &str, args: &[Value]) -> Option<Result<Value, String>> {
        let guard = self.inner.lock().unwrap();
        let o = guard.get(name)?;
        // Materialise string/array buffers first so their pointers
        // stay valid for the whole call.
        let mut str_bufs: Vec<Vec<u8>> = Vec::new();
        let mut int_bufs: Vec<Vec<i64>> = Vec::new();
        let mut float_bufs: Vec<Vec<f64>> = Vec::new();
        for a in args {
            match a {
                Value::Str(s) => str_bufs.push(s.as_bytes().to_vec()),
                Value::Arr(items) => {
                    let mut ints = Vec::new();
                    let mut floats = Vec::new();
                    for el in items {
                        match el {
                            Value::Int(n) => {
                                ints.push(*n);
                                floats.push(*n as f64);
                            }
                            Value::Float(x) => {
                                ints.push(*x as i64);
                                floats.push(*x);
                            }
                            _ => {}
                        }
                    }
                    int_bufs.push(ints);
                    float_bufs.push(floats);
                }
                _ => {}
            }
        }
        // Walk args in order, consuming one buffer per str/arr arg.
        let mut si = 0usize;
        let mut ai = 0usize;
        let mut int_args: Vec<i64> = Vec::new();
        let mut float_args: Vec<f64> = Vec::new();
        let mut str_ptrs: Vec<(*const u8, usize)> = Vec::new();
        let mut arr_i_ptrs: Vec<(*const i64, usize)> = Vec::new();
        let mut arr_f_ptrs: Vec<(*const f64, usize)> = Vec::new();
        for a in args {
            match a {
                Value::Int(n) => {
                    int_args.push(*n);
                    float_args.push(*n as f64);
                }
                Value::Float(x) => {
                    int_args.push(*x as i64);
                    float_args.push(*x);
                }
                Value::Str(_) => {
                    let b = &str_bufs[si];
                    si += 1;
                    str_ptrs.push((b.as_ptr(), b.len()));
                }
                Value::Arr(items) => {
                    let ib = &int_bufs[ai];
                    let fb = &float_bufs[ai];
                    ai += 1;
                    arr_i_ptrs.push((ib.as_ptr(), items.len()));
                    arr_f_ptrs.push((fb.as_ptr(), items.len()));
                }
            }
        }
        let r = unsafe {
            match &o.func {
                NativeFn::I1(f) => match int_args.as_slice() {
                    [a] => Ok(Value::Int(f(*a))),
                    _ => Err(format!("optimized {name}: wrong arity")),
                },
                NativeFn::I2(f) => match int_args.as_slice() {
                    [a, b] => Ok(Value::Int(f(*a, *b))),
                    _ => Err(format!("optimized {name}: wrong arity")),
                },
                NativeFn::I3(f) => match int_args.as_slice() {
                    [a, b, c] => Ok(Value::Int(f(*a, *b, *c))),
                    _ => Err(format!("optimized {name}: wrong arity")),
                },
                NativeFn::I4(f) => match int_args.as_slice() {
                    [a, b, c, d] => Ok(Value::Int(f(*a, *b, *c, *d))),
                    _ => Err(format!("optimized {name}: wrong arity")),
                },
                NativeFn::F1(f) => match int_args.as_slice() {
                    [a] => Ok(Value::Float(f(*a))),
                    _ => Err(format!("optimized {name}: wrong arity")),
                },
                NativeFn::F2(f) => match int_args.as_slice() {
                    [a, b] => Ok(Value::Float(f(*a, *b))),
                    _ => Err(format!("optimized {name}: wrong arity")),
                },
                NativeFn::F3(f) => match int_args.as_slice() {
                    [a, b, c] => Ok(Value::Float(f(*a, *b, *c))),
                    _ => Err(format!("optimized {name}: wrong arity")),
                },
                NativeFn::F4(f) => match int_args.as_slice() {
                    [a, b, c, d] => Ok(Value::Float(f(*a, *b, *c, *d))),
                    _ => Err(format!("optimized {name}: wrong arity")),
                },
                NativeFn::S1(f) => match str_ptrs.as_slice() {
                    [(p, l)] => Ok(Value::Int(f(*p, *l))),
                    _ => Err(format!("optimized {name}: wrong arity")),
                },
                NativeFn::S2(f) => match str_ptrs.as_slice() {
                    [(p1, l1), (p2, l2)] => Ok(Value::Int(f(*p1, *l1, *p2, *l2))),
                    _ => Err(format!("optimized {name}: wrong arity")),
                },
                NativeFn::AI1(f) => match arr_i_ptrs.as_slice() {
                    [(p, l)] => Ok(Value::Int(f(*p, *l))),
                    _ => Err(format!("optimized {name}: wrong arity")),
                },
                NativeFn::AIF1(f) => match arr_i_ptrs.as_slice() {
                    [(p, l)] => Ok(Value::Float(f(*p, *l))),
                    _ => Err(format!("optimized {name}: wrong arity")),
                },
                NativeFn::AF1(f) => match arr_f_ptrs.as_slice() {
                    [(p, l)] => Ok(Value::Float(f(*p, *l))),
                    _ => Err(format!("optimized {name}: wrong arity")),
                },
            }
        };
        Some(r)
    }

    fn insert(&self, name: String, imp: OptimizedImpl) {
        self.inner.lock().unwrap().insert(name, imp);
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

/// Deterministic inputs per function, as Values. 1000+ inputs,
/// mostly small (so the slow interpreter finishes in reasonable
/// time) plus edge cases; large inputs are spot-checked separately.
pub fn proof_inputs_value(name: &str, arity: usize) -> Vec<Vec<Value>> {
    let mut rng = XorShift::new(0x1234_5678_9abc_def0);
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
                out.push(vec![
                    Value::Int(rng.below(50) as i64),
                    Value::Int(rng.below(50) as i64),
                    Value::Int(rng.below(50) as i64),
                    Value::Int(rng.below(50) as i64),
                ]);
            }
        }
        _ => {
            // Legacy int functions (and float_sum, which takes an int).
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
                if arity == 1 {
                    out.push(vec![Value::Int(rng.below(max) as i64)]);
                } else if arity == 2 {
                    out.push(vec![
                        Value::Int(rng.below(max) as i64),
                        Value::Int(rng.below(max) as i64),
                    ]);
                } else if arity == 3 {
                    out.push(vec![
                        Value::Int(rng.below(max) as i64),
                        Value::Int(rng.below(max) as i64),
                        Value::Int(rng.below(max) as i64),
                    ]);
                } else {
                    out.push(vec![
                        Value::Int(rng.below(max) as i64),
                        Value::Int(rng.below(max) as i64),
                        Value::Int(rng.below(max) as i64),
                        Value::Int(rng.below(max) as i64),
                    ]);
                }
            }
        }
    }
    out
}

/// Large spot checks, run in addition to the 1000 small inputs.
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
        "float_mean" => vec![vec![
            Value::Int(100),
            Value::Int(200),
            Value::Int(300),
            Value::Int(400),
        ]],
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
        let e = expected(inp);
        let c = candidate(inp);
        match (e, c) {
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

/// Base directory for optimizer work dirs: `.forge/opt/` under
/// the current directory (disk-backed, gitignored), falling back
/// to the system temp dir when the CWD is not writable. `/tmp`
/// here is a 512 MB tmpfs, and each compiled cdylib is ~4 MB, so
/// a test suite doing dozens of compiles filled it and later
/// compiles failed with "No space left on device".
fn opt_base_dir() -> PathBuf {
    if let Ok(cwd) = std::env::current_dir() {
        let disk = cwd.join(".forge").join("opt");
        if std::fs::create_dir_all(&disk).is_ok() {
            return disk;
        }
    }
    std::env::temp_dir()
}

/// Remove optimizer work dirs older than 1 hour. Best effort;
/// errors are ignored (another process may be using one, or the
/// directory may already be gone). One hour is safe: no single
/// compile takes anywhere near that long, and a directory that
/// old belongs to a process that has long since loaded its cdylib
/// (or died). A test suite doing dozens of compiles leaves ~0.3 MB
/// per compile (stripped cdylib + source), so without pruning the
/// `.forge/opt/` cache grows by tens of MB per suite run.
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
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if let Ok(age) = now.duration_since(modified) {
            if age.as_secs() > 60 * 60 {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
}

/// A fresh, per-invocation work directory for one compile.
///
/// Previously every compile shared one directory, so two
/// concurrent `forge optimize` calls for the same function (or
/// two tests) overwrote each other's `.rs` / `.so` and rustc's
/// incremental object files mid-link, failing the link with a
/// missing `.rcgu.o`. Each call now gets its own directory
/// (`forge-zero-opt-<pid>-<counter>`); the directory is kept
/// after success because the loaded cdylib refers to it, and
/// stale ones are pruned by `prune_stale_opt_dirs` (1 hour).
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
    let lib_path = dir.join(format!("lib{fn_name}.so"));
    std::fs::write(&src_path, source).map_err(|e| format!("write {src_path:?}: {e}"))?;
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    // -C strip=symbols: the cdylib shrinks from ~4.5 MB to ~0.3 MB
    // (measured on fib) because the symbol table is dropped. The
    // dynamic symbols dlsym needs are kept, so loading still works.
    // That matters because every optimize keeps its work dir under
    // `.forge/opt/`; an unstripped .so per compile is 4.5 MB of
    // accumulation per call.
    let out = Command::new(rustc)
        .args([
            "-O",
            "-C",
            "strip=symbols",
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
    def: &crate::lang::FnDef,
) -> Result<OptimizedImpl, String> {
    let lib = unsafe { libloading::Library::new(lib_path) }
        .map_err(|e| format!("dlopen {lib_path:?}: {e}"))?;
    let wrapper = def
        .wrapper_name()
        .ok_or_else(|| format!("no FFI wrapper for {} (string/array return)", def.name))?;
    let param_types: Vec<Type> = def.params.iter().map(|p| p.ty.clone()).collect();
    let func = match (param_types.as_slice(), &def.ret) {
        ([Type::Int], Type::Int) => {
            let sym: libloading::Symbol<unsafe extern "C" fn(i64) -> i64> =
                unsafe { lib.get(wrapper.as_bytes()) }
                    .map_err(|e| format!("dlsym {wrapper}: {e}"))?;
            NativeFn::I1(*sym)
        }
        ([Type::Int, Type::Int], Type::Int) => {
            let sym: libloading::Symbol<unsafe extern "C" fn(i64, i64) -> i64> =
                unsafe { lib.get(wrapper.as_bytes()) }
                    .map_err(|e| format!("dlsym {wrapper}: {e}"))?;
            NativeFn::I2(*sym)
        }
        ([Type::Int, Type::Int, Type::Int], Type::Int) => {
            let sym: libloading::Symbol<unsafe extern "C" fn(i64, i64, i64) -> i64> =
                unsafe { lib.get(wrapper.as_bytes()) }
                    .map_err(|e| format!("dlsym {wrapper}: {e}"))?;
            NativeFn::I3(*sym)
        }
        ([Type::Int, Type::Int, Type::Int, Type::Int], Type::Int) => {
            let sym: libloading::Symbol<unsafe extern "C" fn(i64, i64, i64, i64) -> i64> =
                unsafe { lib.get(wrapper.as_bytes()) }
                    .map_err(|e| format!("dlsym {wrapper}: {e}"))?;
            NativeFn::I4(*sym)
        }
        ([Type::Int], Type::Float) => {
            let sym: libloading::Symbol<unsafe extern "C" fn(i64) -> f64> =
                unsafe { lib.get(wrapper.as_bytes()) }
                    .map_err(|e| format!("dlsym {wrapper}: {e}"))?;
            NativeFn::F1(*sym)
        }
        ([Type::Int, Type::Int], Type::Float) => {
            let sym: libloading::Symbol<unsafe extern "C" fn(i64, i64) -> f64> =
                unsafe { lib.get(wrapper.as_bytes()) }
                    .map_err(|e| format!("dlsym {wrapper}: {e}"))?;
            NativeFn::F2(*sym)
        }
        ([Type::Int, Type::Int, Type::Int], Type::Float) => {
            let sym: libloading::Symbol<unsafe extern "C" fn(i64, i64, i64) -> f64> =
                unsafe { lib.get(wrapper.as_bytes()) }
                    .map_err(|e| format!("dlsym {wrapper}: {e}"))?;
            NativeFn::F3(*sym)
        }
        ([Type::Int, Type::Int, Type::Int, Type::Int], Type::Float) => {
            let sym: libloading::Symbol<unsafe extern "C" fn(i64, i64, i64, i64) -> f64> =
                unsafe { lib.get(wrapper.as_bytes()) }
                    .map_err(|e| format!("dlsym {wrapper}: {e}"))?;
            NativeFn::F4(*sym)
        }
        ([Type::Str], Type::Int) => {
            let sym: libloading::Symbol<unsafe extern "C" fn(*const u8, usize) -> i64> =
                unsafe { lib.get(wrapper.as_bytes()) }
                    .map_err(|e| format!("dlsym {wrapper}: {e}"))?;
            NativeFn::S1(*sym)
        }
        ([Type::Str, Type::Str], Type::Int) => {
            let sym: libloading::Symbol<
                unsafe extern "C" fn(*const u8, usize, *const u8, usize) -> i64,
            > = unsafe { lib.get(wrapper.as_bytes()) }
                .map_err(|e| format!("dlsym {wrapper}: {e}"))?;
            NativeFn::S2(*sym)
        }
        ([Type::Arr(e)], Type::Int) if **e == Type::Int => {
            let sym: libloading::Symbol<unsafe extern "C" fn(*const i64, usize) -> i64> =
                unsafe { lib.get(wrapper.as_bytes()) }
                    .map_err(|e| format!("dlsym {wrapper}: {e}"))?;
            NativeFn::AI1(*sym)
        }
        ([Type::Arr(e)], Type::Float) if **e == Type::Int => {
            let sym: libloading::Symbol<unsafe extern "C" fn(*const i64, usize) -> f64> =
                unsafe { lib.get(wrapper.as_bytes()) }
                    .map_err(|e| format!("dlsym {wrapper}: {e}"))?;
            NativeFn::AIF1(*sym)
        }
        ([Type::Arr(e)], Type::Float) if **e == Type::Float => {
            let sym: libloading::Symbol<unsafe extern "C" fn(*const f64, usize) -> f64> =
                unsafe { lib.get(wrapper.as_bytes()) }
                    .map_err(|e| format!("dlsym {wrapper}: {e}"))?;
            NativeFn::AF1(*sym)
        }
        _ => {
            return Err(format!(
                "unsupported optimizer signature for {}: {:?} -> {:?}",
                def.name, param_types, def.ret
            ));
        }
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
    /// Inputs the interpreter rejected (e.g. division by zero),
    /// skipped before the compiled function was called. See the
    /// proof loop in `prove_and_swap`.
    pub skipped: usize,
    pub large_tested: usize,
    pub mismatches: usize,
    pub mismatch_examples: Vec<(Vec<Value>, Value, Value)>,
    pub swapped: bool,
    pub before_ns_per_call: u128,
    pub after_ns_per_call: u128,
    pub speedup: f64,
    pub bench_arg: Vec<Value>,
    pub rust_source_path: PathBuf,
    pub lib_path: PathBuf,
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

fn time_calls<F: FnMut() -> Result<Value, String>>(mut f: F, reps: usize) -> (u128, Value) {
    let start = Instant::now();
    let mut last = Value::Int(0);
    for _ in 0..reps {
        last = f().unwrap_or(Value::Int(0));
    }
    let total = start.elapsed().as_nanos();
    (total / reps as u128, last)
}

/// Call a native function directly (not through the registry lock),
/// for proof/benchmark timing.
fn call_native(opt: &OptimizedImpl, args: &[Value]) -> Result<Value, String> {
    // Reuse the registry's dispatch by building a throwaway registry
    // is wasteful; instead duplicate the small dispatch here via a
    // temporary Registry is not possible (insert needs ownership).
    // So: call through a one-entry registry stored in a local.
    let reg = Registry::new();
    // SAFETY: we only read the function pointer; the OptimizedImpl
    // stays alive in `opt` for the duration of this call, and the
    // registry below borrows the same pointer without owning the lib.
    // To avoid double-ownership, we do NOT insert; instead we
    // dispatch manually on the NativeFn variants.
    let _ = reg;
    // Manual dispatch, mirroring Registry::call_value but without
    // the lock (the caller holds no lock here).
    let mut str_bufs: Vec<Vec<u8>> = Vec::new();
    let mut int_bufs: Vec<Vec<i64>> = Vec::new();
    let mut float_bufs: Vec<Vec<f64>> = Vec::new();
    for a in args {
        match a {
            Value::Str(s) => str_bufs.push(s.as_bytes().to_vec()),
            Value::Arr(items) => {
                int_bufs.push(
                    items
                        .iter()
                        .map(|el| match el {
                            Value::Int(n) => *n,
                            Value::Float(x) => *x as i64,
                            _ => 0,
                        })
                        .collect(),
                );
                float_bufs.push(
                    items
                        .iter()
                        .map(|el| match el {
                            Value::Int(n) => *n as f64,
                            Value::Float(x) => *x,
                            _ => 0.0,
                        })
                        .collect(),
                );
            }
            _ => {}
        }
    }
    let mut si = 0usize;
    let mut ai = 0usize;
    let mut ints: Vec<i64> = Vec::new();
    let mut strs: Vec<(*const u8, usize)> = Vec::new();
    let mut arr_i: Vec<(*const i64, usize)> = Vec::new();
    let mut arr_f: Vec<(*const f64, usize)> = Vec::new();
    // Guard the arg count before the unsafe dispatch below: the
    // old code indexed `ints[1]` etc. directly, so calling a
    // 2-arg function with 1 arg panicked (found by the
    // is_prime_from proof test — `bench_arg_for` had no arm for
    // it and fell through to a single-arg default). A wrong count
    // is now an Err, never a panic.
    let (want_ints, want_strs, want_arrs) = match &opt.func {
        NativeFn::I1(_) | NativeFn::F1(_) => (1, 0, 0),
        NativeFn::I2(_) | NativeFn::F2(_) => (2, 0, 0),
        NativeFn::I3(_) | NativeFn::F3(_) => (3, 0, 0),
        NativeFn::I4(_) | NativeFn::F4(_) => (4, 0, 0),
        NativeFn::S1(_) => (0, 1, 0),
        NativeFn::S2(_) => (0, 2, 0),
        NativeFn::AI1(_) | NativeFn::AIF1(_) | NativeFn::AF1(_) => (0, 0, 1),
    };
    let got_ints = args
        .iter()
        .filter(|a| matches!(a, Value::Int(_) | Value::Float(_)))
        .count();
    let got_strs = args.iter().filter(|a| matches!(a, Value::Str(_))).count();
    let got_arrs = args.iter().filter(|a| matches!(a, Value::Arr(_))).count();
    if got_ints != want_ints || got_strs != want_strs || got_arrs != want_arrs {
        return Err(format!(
            "call_native: wrong arg count (got {got_ints} ints, {got_strs} strs, {got_arrs} arrays; want {want_ints}, {want_strs}, {want_arrs})"
        ));
    }
    for a in args {
        match a {
            Value::Int(n) => ints.push(*n),
            Value::Float(x) => ints.push(*x as i64),
            Value::Str(_) => {
                let b = &str_bufs[si];
                si += 1;
                strs.push((b.as_ptr(), b.len()));
            }
            Value::Arr(items) => {
                let ib = &int_bufs[ai];
                let fb = &float_bufs[ai];
                ai += 1;
                arr_i.push((ib.as_ptr(), items.len()));
                arr_f.push((fb.as_ptr(), items.len()));
            }
        }
    }
    unsafe {
        Ok(match &opt.func {
            NativeFn::I1(f) => Value::Int(f(ints[0])),
            NativeFn::I2(f) => Value::Int(f(ints[0], ints[1])),
            NativeFn::I3(f) => Value::Int(f(ints[0], ints[1], ints[2])),
            NativeFn::I4(f) => Value::Int(f(ints[0], ints[1], ints[2], ints[3])),
            NativeFn::F1(f) => Value::Float(f(ints[0])),
            NativeFn::F2(f) => Value::Float(f(ints[0], ints[1])),
            NativeFn::F3(f) => Value::Float(f(ints[0], ints[1], ints[2])),
            NativeFn::F4(f) => Value::Float(f(ints[0], ints[1], ints[2], ints[3])),
            NativeFn::S1(f) => Value::Int(f(strs[0].0, strs[0].1)),
            NativeFn::S2(f) => Value::Int(f(strs[0].0, strs[0].1, strs[1].0, strs[1].1)),
            NativeFn::AI1(f) => Value::Int(f(arr_i[0].0, arr_i[0].1)),
            NativeFn::AIF1(f) => Value::Float(f(arr_i[0].0, arr_i[0].1)),
            NativeFn::AF1(f) => Value::Float(f(arr_f[0].0, arr_f[0].1)),
        })
    }
}

/// Second proof oracle (v0.4): a small, independent, iterative
/// Rust implementation of fib / sum / is_prime. It shares no code
/// with the ForgeLang interpreter and none with the generated Rust
/// — it is a third implementation of the same algorithm, written
/// by hand here. `prove_and_swap` requires the compiled version to
/// match BOTH the interpreter AND this oracle on the proof inputs
/// for these three functions. Other functions have no oracle and
/// are proven against the interpreter only; that is stated, not
/// hidden. This is a step toward property-based proof, not the
/// whole thing: the inputs are still the same deterministic set,
/// only the checker is now two independent implementations.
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

pub fn prove_and_swap(
    registry: &Registry,
    program: &Program,
    fn_name: &str,
) -> Result<OptimizeReport, String> {
    let def = program
        .get(fn_name)
        .ok_or_else(|| format!("unknown function: {fn_name}"))?
        .clone();
    if def.wrapper_name().is_none() {
        return Err(format!(
            "optimizer cannot hot-swap {fn_name}: it returns a string/array, which has no C-ABI entry point (see README)"
        ));
    }
    let arity = def.params.len();
    let source = gen_rust(program);
    let (src_path, lib_path) = compile_rust_to_cdylib(&source, fn_name)?;
    let mut opt = unsafe { load_cdylib(&lib_path, &def)? };
    opt.rust_source = source;

    // --- proof + benchmark, on a 64 MiB stack thread ---
    // The interpreter recurses: is_prime_from on a large prime
    // goes ~90-324 frames deep, and each frame is large, so the
    // proof loop and the interpreter benchmark overflow the 2 MiB
    // stack of debug test threads (found by the is_prime_from
    // proof test). Everything that touches the interpreter here
    // runs inside `run_big_stack`, the same helper profiling
    // uses. The compiled function is moved in with `opt` and
    // returned, so the registry still gets it afterwards.
    // One loop, two checkers. The interpreter result is computed
    // first; inputs where the interpreter errors are SKIPPED, not
    // passed to the compiled function at all. That matters because
    // the compiled code is plain Rust called through extern "C":
    // on an input like `is_prime_from(n, 0)` the interpreter
    // returns Err("division by zero"), but the compiled `n % 0`
    // panics — and a panic in an extern "C" function cannot
    // unwind, so it aborts the whole process. (Found by
    // `forge watch examples/fib.forge --once`, which optimizes
    // `is_prime_from` and used to abort on the d=0 edge inputs.)
    // Skipped inputs are counted in the report, so the proof
    // domain is explicit: "tested" inputs are the ones the
    // interpreter accepts. The same skip applies to the second
    // oracle below: it only checks inputs the interpreter accepts.
    let bench_arg = bench_arg_for(fn_name);
    let large_len = large_inputs(fn_name).len();
    let (tested, skipped, mismatches, oracle_mismatches, before_ns, after_ns, opt) =
        crate::lang::run_big_stack({
            let program = program.clone();
            let fn_name = fn_name.to_string();
            let bench_arg = bench_arg.clone();
            let inputs = proof_inputs_value(fn_name.as_str(), arity);
            let large = large_inputs(fn_name.as_str());
            move || {
                let mut mismatches: Vec<(Vec<Value>, Value, Value)> = Vec::new();
                let mut oracle_mismatches: Vec<(Vec<Value>, Value, Value)> = Vec::new();
                let mut tested = 0usize;
                let mut skipped = 0usize;
                {
                    let mut interp = Interp::new(&program);
                    for inp in inputs.iter().chain(large.iter()) {
                        let expected = match interp.call_value(&fn_name, inp) {
                            Ok(v) => v,
                            Err(_) => {
                                skipped += 1;
                                continue;
                            }
                        };
                        tested += 1;
                        let got = call_native(&opt, inp);
                        match &got {
                            Ok(g) if g.exact_eq(&expected) => {}
                            Ok(g) => mismatches.push((inp.clone(), expected.clone(), g.clone())),
                            Err(_) => {
                                mismatches.push((inp.clone(), expected, Value::Int(i64::MIN)))
                            }
                        }
                        // --- second oracle (v0.4): compiled vs the
                        // independent iterative Rust implementation,
                        // same inputs. Only fib/sum/is_prime have an
                        // oracle; the others skip this check.
                        if let Some(oracle) = oracle_value(&fn_name, inp) {
                            match &got {
                                Ok(g) if g.exact_eq(&oracle) => {}
                                Ok(g) => oracle_mismatches.push((inp.clone(), oracle, g.clone())),
                                Err(_) => oracle_mismatches.push((
                                    inp.clone(),
                                    oracle,
                                    Value::Int(i64::MIN),
                                )),
                            }
                        }
                    }
                }
                // --- benchmark before/after on a real hot input ---
                let (before_ns, _) = {
                    let mut interp = Interp::new(&program);
                    let reps = if fn_name == "fib" { 3 } else { 20 };
                    time_calls(|| interp.call_value(&fn_name, &bench_arg), reps)
                };
                let (after_ns, _) = {
                    let reps = 1000usize;
                    time_calls(|| call_native(&opt, &bench_arg), reps)
                };
                (
                    tested,
                    skipped,
                    mismatches,
                    oracle_mismatches,
                    before_ns,
                    after_ns,
                    opt,
                )
            }
        });
    if !mismatches.is_empty() {
        return Ok(OptimizeReport {
            function: fn_name.to_string(),
            tested,
            skipped,
            large_tested: large_len,
            mismatches: mismatches.len(),
            mismatch_examples: mismatches.into_iter().take(5).collect(),
            swapped: false,
            before_ns_per_call: 0,
            after_ns_per_call: 0,
            speedup: 0.0,
            bench_arg,
            rust_source_path: src_path,
            lib_path,
        });
    }
    if !oracle_mismatches.is_empty() {
        return Ok(OptimizeReport {
            function: fn_name.to_string(),
            tested,
            skipped,
            large_tested: large_len,
            mismatches: oracle_mismatches.len(),
            mismatch_examples: oracle_mismatches.into_iter().take(5).collect(),
            swapped: false,
            before_ns_per_call: 0,
            after_ns_per_call: 0,
            speedup: 0.0,
            bench_arg,
            rust_source_path: src_path,
            lib_path,
        });
    }
    let speedup = if after_ns == 0 {
        f64::INFINITY
    } else {
        before_ns as f64 / after_ns as f64
    };

    registry.insert(fn_name.to_string(), opt);

    Ok(OptimizeReport {
        function: fn_name.to_string(),
        tested,
        skipped,
        large_tested: large_len,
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
    fn oracle_matches_interpreter_on_proof_inputs() {
        let prog = parse_program(crate::lang::DEFAULT_PROGRAM).unwrap();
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
    fn proof_skips_division_by_zero_instead_of_aborting() {
        // is_prime_from(n, 0) makes the interpreter return
        // Err("division by zero"). The old proof loop passed such
        // inputs to the compiled function, whose `n % 0` panics
        // inside extern "C" and aborts the process. The proof must
        // skip those inputs and count them, and still swap.
        let prog = parse_program(
            "fn is_prime(n) = if n < 2 { 0 } else { is_prime_from(n, 2) }\nfn is_prime_from(n, d) = if d * d > n { 1 } else if n % d == 0 { 0 } else { is_prime_from(n, d + 1) }",
        )
        .unwrap();
        let registry = Registry::new();
        let rep = prove_and_swap(&registry, &prog, "is_prime_from").unwrap();
        assert!(rep.swapped, "is_prime_from should swap");
        assert!(
            rep.skipped > 0,
            "d=0 inputs should be skipped, got {}",
            rep.skipped
        );
        assert_eq!(rep.mismatches, 0);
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
        assert_eq!(reg.call("fib", &[10]).unwrap().unwrap(), 55);
        assert_eq!(reg.call("fib", &[20]).unwrap().unwrap(), 6765);
    }

    #[test]
    fn optimize_float_sum_swaps_and_matches() {
        let prog = parse_program(crate::lang::DEFAULT_PROGRAM).unwrap();
        let reg = Registry::new();
        let rep = prove_and_swap(&reg, &prog, "float_sum").unwrap();
        assert!(
            rep.swapped,
            "float_sum should swap, mismatches: {:?}",
            rep.mismatch_examples
        );
        assert!(rep.tested >= 1000);
        let got = reg
            .call_value("float_sum", &[Value::Int(100)])
            .unwrap()
            .unwrap();
        assert_eq!(got, Value::Float(5050.0));
    }

    #[test]
    fn optimize_str_len_swaps_and_matches() {
        let prog = parse_program(crate::lang::DEFAULT_PROGRAM).unwrap();
        let reg = Registry::new();
        let rep = prove_and_swap(&reg, &prog, "str_len").unwrap();
        assert!(
            rep.swapped,
            "str_len should swap, mismatches: {:?}",
            rep.mismatch_examples
        );
        let got = reg
            .call_value("str_len", &[Value::Str("hello forge".into())])
            .unwrap()
            .unwrap();
        assert_eq!(got, Value::Int(11));
    }

    #[test]
    fn optimize_arr_total_swaps_and_matches() {
        let prog = parse_program(crate::lang::DEFAULT_PROGRAM).unwrap();
        let reg = Registry::new();
        let rep = prove_and_swap(&reg, &prog, "arr_total").unwrap();
        assert!(
            rep.swapped,
            "arr_total should swap, mismatches: {:?}",
            rep.mismatch_examples
        );
        let got = reg
            .call_value(
                "arr_total",
                &[Value::Arr(vec![
                    Value::Int(1),
                    Value::Int(2),
                    Value::Int(3),
                ])],
            )
            .unwrap()
            .unwrap();
        assert_eq!(got, Value::Int(6));
    }

    #[test]
    fn optimize_arity_four_float_mean() {
        let prog = parse_program(crate::lang::DEFAULT_PROGRAM).unwrap();
        let reg = Registry::new();
        let rep = prove_and_swap(&reg, &prog, "float_mean").unwrap();
        assert!(
            rep.swapped,
            "float_mean should swap: {:?}",
            rep.mismatch_examples
        );
        let got = reg
            .call_value(
                "float_mean",
                &[
                    Value::Int(10),
                    Value::Int(20),
                    Value::Int(30),
                    Value::Int(40),
                ],
            )
            .unwrap()
            .unwrap();
        assert_eq!(got, Value::Float(25.0));
    }
}
