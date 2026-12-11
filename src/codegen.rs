//! ForgeLang -> Rust code generation for the optimizer.
//!
//! The generated library must behave exactly like the interpreter,
//! including how it fails:
//!
//! * Every user-function call and every `while` iteration counts one
//!   step, at the same points as the interpreter, against the same
//!   budget (steps, recursion depth, wall time). An infinite loop in
//!   compiled code stops with the same `step_limit` error.
//! * Integer arithmetic wraps; division and modulo by zero, bad array
//!   indexes, oversized strings and arrays are errors, never panics
//!   that escape or undefined behaviour.
//! * Errors unwind to a single `extern "C"` entry point per function,
//!   which catches them and reports them through the control struct.
//!   No panic ever crosses the C boundary, so compiled code cannot
//!   abort the host process.
//!
//! The entry point is generic: arguments arrive as an array of
//! [`ForgeArg`] (int, float, str, [int], [float]) and the result
//! leaves through [`ForgeCtl`], so any signature built from those
//! types can be optimized, including string and array returns.
//!
//! Where the interpreter's dynamic behaviour cannot be expressed in
//! typed Rust (a variable that changes type, a float returned from a
//! function with no `-> float`), code generation refuses with a
//! reason instead of guessing. Anything it does generate is still
//! checked against the interpreter by the proof before it is used.

use std::collections::HashMap;

use crate::lang::{Expr, FnDef, Program, Stmt, Type};

/// Version of the ABI below; the host refuses a library that reports
/// a different one.
pub const ABI_VERSION: u32 = 2;

pub fn entry_symbol(name: &str) -> String {
    format!("forge_entry_{name}")
}

/// Whether a value of `ty` can cross the native boundary.
pub fn abi_type_ok(ty: &Type) -> bool {
    match ty {
        Type::Int | Type::Float | Type::Str => true,
        Type::Arr(e) => matches!(**e, Type::Int | Type::Float),
    }
}

const PRELUDE: &str = r#"#![allow(dead_code, unused_variables, unused_mut, unused_parens, unused_braces, non_snake_case, unreachable_code, unused_assignments, unused_imports, unused_labels, clippy::all)]
use std::time::{Duration, Instant};

#[repr(C)]
pub struct ForgeArg { pub tag: u32, pub i: i64, pub f: f64, pub ptr: *const u8, pub len: usize }

#[repr(C)]
pub struct ForgeCtl {
    pub max_steps: u64, pub max_depth: u64, pub timeout_ms: u64, pub elapsed_ns: u64,
    pub max_str: u64, pub max_arr: u64,
    pub steps: u64, pub depth: u64,
    pub status: u32, pub err_kind: u32,
    pub ret_tag: u32, pub ret_i: i64, pub ret_f: f64,
    pub ret_ptr: *mut u8, pub ret_len: usize, pub ret_cap: usize,
    pub err_len: u32, pub err: [u8; 1024],
}

pub struct B { steps: u64, max_steps: u64, depth: u64, max_depth: u64, start: Instant, timeout: Option<Duration>, timeout_ms: u64, max_str: usize, max_arr: usize }

struct FE { kind: u32, msg: String }

pub enum R { I(i64), F(f64), S(String), AI(Vec<i64>), AF(Vec<f64>) }

#[cold]
#[inline(never)]
fn h_fail(kind: u32, msg: String) -> ! { std::panic::resume_unwind(Box::new(FE { kind, msg })) }

// The budget checks run on every call and loop iteration; their slow
// paths live in cold functions so the hot path stays a few instructions.
#[cold]
#[inline(never)]
fn h_steps_out(bb: &B) -> ! {
    h_fail(2, format!("step limit exceeded: more than {} steps (function calls + loop iterations)", bb.max_steps))
}
#[cold]
#[inline(never)]
fn h_check_time(bb: &B) {
    if let Some(t) = bb.timeout {
        if bb.start.elapsed() > t { h_fail(4, format!("time limit exceeded ({} ms)", bb.timeout_ms)); }
    }
}
#[cold]
#[inline(never)]
fn h_too_deep(bb: &B) -> ! { h_fail(3, format!("recursion depth exceeded (limit {})", bb.max_depth)) }

#[inline(always)]
fn h_step(bb: &mut B) {
    bb.steps += 1;
    if bb.steps > bb.max_steps { h_steps_out(bb) }
    if bb.steps & 1023 == 0 { h_check_time(bb) }
}

#[inline(always)]
fn h_enter(bb: &mut B) {
    h_step(bb);
    if bb.depth >= bb.max_depth { h_too_deep(bb) }
    bb.depth += 1;
}

#[inline(always)]
fn h_div_i(a: i64, b: i64) -> i64 { if b == 0 { h_fail(0, "division by zero".to_string()) } a.wrapping_div(b) }
#[inline(always)]
fn h_rem_i(a: i64, b: i64) -> i64 { if b == 0 { h_fail(0, "modulo by zero".to_string()) } a.wrapping_rem(b) }
#[inline(always)]
fn h_div_f(a: f64, b: f64) -> f64 { if b == 0.0 { h_fail(0, "division by zero".to_string()) } a / b }
#[inline(always)]
fn h_idx<T: Clone>(v: &[T], i: i64) -> T {
    if i < 0 || i as usize >= v.len() { h_fail(0, format!("array index {} out of bounds (len {})", i, v.len())) }
    v[i as usize].clone()
}
fn h_set<T>(v: &mut [T], i: i64, x: T) {
    if i < 0 || i as usize >= v.len() { h_fail(0, format!("array index {} out of bounds (len {})", i, v.len())) }
    v[i as usize] = x;
}
fn h_code(s: &str, i: i64) -> i64 {
    if i < 0 || i as usize >= s.len() { h_fail(0, format!("string index {} out of bounds (len {})", i, s.len())) }
    s.as_bytes()[i as usize] as i64
}
fn h_chr(n: i64) -> String {
    match u32::try_from(n).ok().and_then(char::from_u32) {
        Some(c) => c.to_string(),
        None => h_fail(0, format!("chr(): {} is not a valid character code", n)),
    }
}
fn h_substr(s: &str, start: i64, n: i64) -> String {
    let len = s.len() as i64;
    let a = start.clamp(0, len);
    let b = a.saturating_add(n.max(0)).min(len);
    match s.get(a as usize..b as usize) {
        Some(x) => x.to_string(),
        None => h_fail(0, format!("substr(): bytes {}..{} split a multi-byte character", a, b)),
    }
}
fn h_find(s: &str, sub: &str) -> i64 { match s.find(sub) { Some(i) => i as i64, None => -1 } }
fn h_append(bb: &B, s: &mut String, x: &str) {
    let n = s.len() + x.len();
    if n > bb.max_str { h_fail(5, format!("string too long: {} bytes (limit {})", n, bb.max_str)) }
    s.push_str(x);
}
fn h_concat(bb: &B, x: &str, y: &str) -> String {
    let n = x.len() + y.len();
    if n > bb.max_str { h_fail(5, format!("string too long: {} bytes (limit {})", n, bb.max_str)) }
    let mut s = String::with_capacity(n);
    s.push_str(x);
    s.push_str(y);
    s
}
fn h_sum_i(a: &[i64]) -> i64 { let mut s = 0i64; for x in a { s = s.wrapping_add(*x); } s }
fn h_sum_f(a: &[f64]) -> f64 { let mut s = 0.0f64; for x in a { s += *x; } s }
fn h_mean_i(a: &[i64]) -> f64 {
    if a.is_empty() { h_fail(0, "mean_arr of an empty array".to_string()) }
    let mut s = 0.0f64; for x in a { s += *x as f64; } s / a.len() as f64
}
fn h_mean_f(a: &[f64]) -> f64 {
    if a.is_empty() { h_fail(0, "mean_arr of an empty array".to_string()) }
    let mut s = 0.0f64; for x in a { s += *x; } s / a.len() as f64
}
#[inline(always)]
fn h_min_i(a: i64, b: i64) -> i64 { if a < b { a } else { b } }
#[inline(always)]
fn h_max_i(a: i64, b: i64) -> i64 { if a > b { a } else { b } }
#[inline(always)]
fn h_min_f(a: f64, b: f64) -> f64 { if a < b { a } else { b } }
#[inline(always)]
fn h_max_f(a: f64, b: f64) -> f64 { if a > b { a } else { b } }
fn h_arr_check(bb: &B, n: usize) {
    if n > bb.max_arr { h_fail(5, format!("array too long: {} elements (limit {})", n, bb.max_arr)) }
}
fn h_push<T>(bb: &B, mut v: Vec<T>, x: T) -> Vec<T> { h_arr_check(bb, v.len() + 1); v.push(x); v }
fn h_push_in<T>(bb: &B, v: &mut Vec<T>, x: T) { h_arr_check(bb, v.len() + 1); v.push(x); }
fn h_nested<T>(bb: &B, v: Vec<Vec<T>>) -> Vec<Vec<T>> {
    let mut w = 0usize;
    for x in &v { w += x.len(); h_arr_check(bb, w); }
    v
}
fn h_parse_i(s: &str) -> i64 {
    match s.parse::<i64>() { Ok(n) => n, Err(_) => h_fail(0, format!("int(): cannot parse {:?} as an int", s)) }
}
fn h_parse_f(s: &str) -> f64 {
    match s.parse::<f64>() { Ok(n) => n, Err(_) => h_fail(0, format!("float(): cannot parse {:?} as a float", s)) }
}

unsafe fn a_i(a: &ForgeArg) -> i64 { a.i }
unsafe fn a_f(a: &ForgeArg) -> f64 { a.f }
unsafe fn a_s(a: &ForgeArg) -> String {
    if a.len == 0 { String::new() } else { String::from_utf8_unchecked(std::slice::from_raw_parts(a.ptr, a.len).to_vec()) }
}
unsafe fn a_ai(a: &ForgeArg) -> Vec<i64> {
    if a.len == 0 { Vec::new() } else { std::slice::from_raw_parts(a.ptr as *const i64, a.len).to_vec() }
}
unsafe fn a_af(a: &ForgeArg) -> Vec<f64> {
    if a.len == 0 { Vec::new() } else { std::slice::from_raw_parts(a.ptr as *const f64, a.len).to_vec() }
}

fn h_budget(ctl: &ForgeCtl) -> B {
    static QUIET: std::sync::Once = std::sync::Once::new();
    // This library has its own copy of std, so this hook only
    // silences panics raised in compiled ForgeLang code.
    QUIET.call_once(|| std::panic::set_hook(Box::new(|_| {})));
    let timeout = if ctl.timeout_ms == 0 {
        None
    } else {
        Some(Duration::from_millis(ctl.timeout_ms).saturating_sub(Duration::from_nanos(ctl.elapsed_ns)))
    };
    B {
        steps: ctl.steps, max_steps: ctl.max_steps, depth: ctl.depth, max_depth: ctl.max_depth,
        start: Instant::now(), timeout, timeout_ms: ctl.timeout_ms,
        max_str: ctl.max_str as usize, max_arr: ctl.max_arr as usize,
    }
}

fn h_finish(ctl: &mut ForgeCtl, bb: &B, r: std::thread::Result<R>) {
    ctl.steps = bb.steps;
    ctl.depth = bb.depth;
    match r {
        Ok(R::I(v)) => { ctl.status = 0; ctl.ret_tag = 0; ctl.ret_i = v; }
        Ok(R::F(v)) => { ctl.status = 0; ctl.ret_tag = 1; ctl.ret_f = v; }
        Ok(R::S(s)) => {
            let mut v = std::mem::ManuallyDrop::new(s.into_bytes());
            ctl.status = 0; ctl.ret_tag = 2;
            ctl.ret_ptr = v.as_mut_ptr(); ctl.ret_len = v.len(); ctl.ret_cap = v.capacity();
        }
        Ok(R::AI(v)) => {
            let mut v = std::mem::ManuallyDrop::new(v);
            ctl.status = 0; ctl.ret_tag = 3;
            ctl.ret_ptr = v.as_mut_ptr() as *mut u8; ctl.ret_len = v.len(); ctl.ret_cap = v.capacity();
        }
        Ok(R::AF(v)) => {
            let mut v = std::mem::ManuallyDrop::new(v);
            ctl.status = 0; ctl.ret_tag = 4;
            ctl.ret_ptr = v.as_mut_ptr() as *mut u8; ctl.ret_len = v.len(); ctl.ret_cap = v.capacity();
        }
        Err(p) => {
            let (kind, msg) = if let Some(e) = p.downcast_ref::<FE>() {
                (e.kind, e.msg.clone())
            } else if let Some(s) = p.downcast_ref::<&str>() {
                (0, format!("internal error in compiled code: {}", s))
            } else if let Some(s) = p.downcast_ref::<String>() {
                (0, format!("internal error in compiled code: {}", s))
            } else {
                (0, "internal error in compiled code".to_string())
            };
            ctl.status = 1;
            ctl.err_kind = kind;
            let mut n = msg.len().min(ctl.err.len());
            while !msg.is_char_boundary(n) { n -= 1; }
            ctl.err[..n].copy_from_slice(&msg.as_bytes()[..n]);
            ctl.err_len = n as u32;
        }
    }
}

#[no_mangle]
pub extern "C" fn forge_abi_version() -> u32 { ABI_VERSION_VALUE }

#[no_mangle]
pub unsafe extern "C" fn forge_free(tag: u32, ptr: *mut u8, len: usize, cap: usize) {
    match tag {
        2 => drop(Vec::from_raw_parts(ptr, len, cap)),
        3 => drop(Vec::from_raw_parts(ptr as *mut i64, len, cap)),
        4 => drop(Vec::from_raw_parts(ptr as *mut f64, len, cap)),
        _ => {}
    }
}
"#;

type Env = HashMap<String, Type>;
type G = Result<(String, Type), String>;

struct Gen<'a> {
    prog: &'a Program,
    tmp: usize,
    /// The function being generated, for error messages.
    current: String,
    /// Its return type, for `return` statements.
    ret: Type,
    ret_annotated: bool,
}

fn param_ty(def: &FnDef, i: usize) -> Type {
    def.params[i].ty.clone()
}

fn is_num(t: &Type) -> bool {
    matches!(t, Type::Int | Type::Float)
}

/// Code converting `code` of type `from` to `to`, if the conversion
/// is one the interpreter also does implicitly (Int -> Float).
fn convert(code: String, from: &Type, to: &Type) -> Option<String> {
    if from == to {
        return Some(code);
    }
    match (from, to) {
        (Type::Int, Type::Float) => Some(format!("(({code}) as f64)")),
        (Type::Arr(a), Type::Arr(b)) if **a == Type::Int && **b == Type::Float => Some(format!(
            "(({code}).iter().map(|x| *x as f64).collect::<Vec<f64>>())"
        )),
        _ => None,
    }
}

impl<'a> Gen<'a> {
    fn tmp(&mut self) -> String {
        self.tmp += 1;
        format!("t{}", self.tmp)
    }

    fn unsupported(&self, what: String) -> String {
        format!("`{}`: {what}", self.current)
    }

    fn ret_ty(&self, name: &str) -> Type {
        self.prog
            .get(name)
            .map(|d| d.ret.clone())
            .unwrap_or(Type::Int)
    }

    /// A reference to the value of `e`, without cloning a variable.
    fn borrow(&mut self, e: &Expr, env: &Env) -> G {
        if let Expr::Var(n) = e {
            let t = env
                .get(n)
                .cloned()
                .ok_or_else(|| self.unsupported(format!("unknown variable `{n}`")))?;
            return Ok((format!("(&v_{n})"), t));
        }
        let (c, t) = self.expr(e, env)?;
        Ok((format!("(&({c}))"), t))
    }

    /// A Rust `bool` expression for the truthiness of `e`.
    fn truthy(&mut self, e: &Expr, env: &Env) -> Result<String, String> {
        let (c, t) = self.borrow(e, env)?;
        Ok(match t {
            Type::Int => format!("(*{c} != 0)"),
            Type::Float => format!("(*{c} != 0.0)"),
            Type::Str | Type::Arr(_) => format!("(!{c}.is_empty())"),
        })
    }

    fn expr(&mut self, e: &Expr, env: &Env) -> G {
        match e {
            Expr::Num(n) => Ok((
                if *n == i64::MIN {
                    "i64::MIN".into()
                } else {
                    format!("({n}i64)")
                },
                Type::Int,
            )),
            Expr::Float(x) => Ok((
                if x.is_nan() {
                    "f64::NAN".into()
                } else if x.is_infinite() {
                    if *x > 0.0 {
                        "f64::INFINITY".into()
                    } else {
                        "f64::NEG_INFINITY".into()
                    }
                } else {
                    format!("({x:?}f64)")
                },
                Type::Float,
            )),
            Expr::Str(s) => Ok((format!("String::from({s:?})"), Type::Str)),
            Expr::Arr(elems) => {
                if elems.is_empty() {
                    return Ok(("Vec::<i64>::new()".into(), Type::Arr(Box::new(Type::Int))));
                }
                let mut parts = Vec::new();
                for el in elems {
                    parts.push(self.expr(el, env)?);
                }
                let mut ty = parts[0].1.clone();
                for (_, t) in &parts {
                    if *t != ty {
                        if is_num(t) && is_num(&ty) {
                            ty = Type::Float;
                        } else {
                            return Err(self.unsupported(format!(
                                "an array literal mixes {} and {}; compiled arrays hold one type",
                                ty.name(),
                                t.name()
                            )));
                        }
                    }
                }
                let codes: Vec<String> = parts
                    .into_iter()
                    .map(|(c, t)| convert(c, &t, &ty).unwrap_or_default())
                    .collect();
                let lit = format!("vec![{}]", codes.join(", "));
                let code = if matches!(ty, Type::Arr(_)) {
                    format!("h_nested(&*bb, {lit})")
                } else {
                    lit
                };
                Ok((code, Type::Arr(Box::new(ty))))
            }
            Expr::Var(n) => {
                let t = env
                    .get(n)
                    .cloned()
                    .ok_or_else(|| self.unsupported(format!("unknown variable `{n}`")))?;
                let code = if t.is_heap() {
                    format!("v_{n}.clone()")
                } else {
                    format!("v_{n}")
                };
                Ok((code, t))
            }
            Expr::Index(b, i) => {
                let (bc, bt) = self.borrow(b, env)?;
                let (ic, it) = self.expr(i, env)?;
                if it != Type::Int {
                    return Err(self.unsupported(format!("array index is {}, not int", it.name())));
                }
                let Type::Arr(elem) = bt else {
                    return Err(self.unsupported(format!("indexing a {}", bt.name())));
                };
                let t = self.tmp();
                Ok((format!("{{ let {t} = {ic}; h_idx({bc}, {t}) }}"), *elem))
            }
            Expr::Call(n, args) => self.call(n, args, env),
            Expr::Unary(op, x) => {
                if op == "!" {
                    let c = self.truthy(x, env)?;
                    return Ok((format!("((!{c}) as i64)"), Type::Int));
                }
                let (c, t) = self.expr(x, env)?;
                match t {
                    Type::Int => Ok((format!("({c}).wrapping_neg()"), Type::Int)),
                    Type::Float => Ok((format!("(-({c}))"), Type::Float)),
                    other => Err(self.unsupported(format!("negating a {}", other.name()))),
                }
            }
            Expr::Bin(op, l, r) => self.binary(op, l, r, env),
            Expr::If(c, t, f) => {
                let cond = self.truthy(c, env)?;
                let (tc, tt) = self.expr(t, env)?;
                let (fc, ft) = self.expr(f, env)?;
                let ty = if tt == ft {
                    tt.clone()
                } else if is_num(&tt) && is_num(&ft) {
                    Type::Float
                } else {
                    return Err(self.unsupported(format!(
                        "the branches of an if have different types ({} and {})",
                        tt.name(),
                        ft.name()
                    )));
                };
                let tc = convert(tc, &tt, &ty).unwrap_or_default();
                let fc = convert(fc, &ft, &ty).unwrap_or_default();
                Ok((format!("(if {cond} {{ {tc} }} else {{ {fc} }})"), ty))
            }
            Expr::Block(stmts, tail) => {
                let mut env2 = env.clone();
                let mut s = String::from("{ ");
                self.stmts(stmts, &mut env2, &mut s)?;
                let (tc, tt) = self.expr(tail, &env2)?;
                s.push_str(&tc);
                s.push_str(" }");
                Ok((s, tt))
            }
        }
    }

    fn stmts(&mut self, stmts: &[Stmt], env: &mut Env, out: &mut String) -> Result<(), String> {
        for st in stmts {
            match st {
                Stmt::Let(n, e) => {
                    let (c, t) = self.expr(e, env)?;
                    out.push_str(&format!("let mut v_{n}: {} = {c}; ", t.rust()));
                    env.insert(n.clone(), t);
                }
                Stmt::SetIndex(n, idx, e) => {
                    let tv = env
                        .get(n)
                        .cloned()
                        .ok_or_else(|| self.unsupported(format!("unknown variable `{n}`")))?;
                    let Type::Arr(elem) = &tv else {
                        return Err(
                            self.unsupported(format!("`{n}[...] = ...` on a {}", tv.name()))
                        );
                    };
                    let (ic, it) = self.expr(idx, env)?;
                    if it != Type::Int {
                        return Err(
                            self.unsupported(format!("array index is {}, not int", it.name()))
                        );
                    }
                    let (xc, xt) = self.expr(e, env)?;
                    let xc = convert(xc, &xt, elem).ok_or_else(|| {
                        self.unsupported(format!(
                            "storing a {} into `{n}`, a {}",
                            xt.name(),
                            tv.name()
                        ))
                    })?;
                    let (ti, tx) = (self.tmp(), self.tmp());
                    out.push_str(&format!(
                        "{{ let {ti} = {ic}; let {tx} = {xc}; h_set(&mut v_{n}, {ti}, {tx}); }} "
                    ));
                }
                Stmt::Assign(n, e) => {
                    let tv = env
                        .get(n)
                        .cloned()
                        .ok_or_else(|| self.unsupported(format!("unknown variable `{n}`")))?;
                    if let Expr::Call(f, args) = e {
                        if f == "push" && args.len() == 2 && args[0] == Expr::Var(n.clone()) {
                            let Type::Arr(elem) = &tv else {
                                return Err(
                                    self.unsupported(format!("push onto `{n}`, a {}", tv.name()))
                                );
                            };
                            let (xc, xt) = self.expr(&args[1], env)?;
                            let xc = convert(xc, &xt, elem).ok_or_else(|| {
                                self.unsupported(format!(
                                    "push of a {} onto `{n}`, a {}",
                                    xt.name(),
                                    tv.name()
                                ))
                            })?;
                            let t = self.tmp();
                            out.push_str(&format!(
                                "{{ let {t} = {xc}; h_push_in(&*bb, &mut v_{n}, {t}); }} "
                            ));
                            continue;
                        }
                    }
                    if let Expr::Bin(op, l, r) = e {
                        if op == "+" && tv == Type::Str && **l == Expr::Var(n.clone()) {
                            let (rc, rt) = self.expr(r, env)?;
                            if rt == Type::Str {
                                let t = self.tmp();
                                out.push_str(&format!(
                                    "{{ let {t} = {rc}; h_append(&*bb, &mut v_{n}, &{t}); }} "
                                ));
                                continue;
                            }
                        }
                    }
                    let (c, t) = self.expr(e, env)?;
                    let c = convert(c, &t, &tv).ok_or_else(|| {
                        let hint = if tv == Type::Int && t == Type::Float {
                            format!(" (declare it as a float, e.g. let {n} = 0.0)")
                        } else {
                            String::new()
                        };
                        self.unsupported(format!(
                            "variable `{n}` changes type from {} to {}{hint}; compiled variables keep one type",
                            tv.name(),
                            t.name()
                        ))
                    })?;
                    out.push_str(&format!("v_{n} = {c}; "));
                }
                Stmt::While(c, body) => {
                    let cond = self.truthy(c, env)?;
                    let inner = self.loop_body(body, env, None)?;
                    out.push_str(&format!("while {cond} {{ {inner}}} "));
                }
                Stmt::ForRange(v, lo, hi, inclusive, body) => {
                    let (lc, lt) = self.expr(lo, env)?;
                    let (hc, ht) = self.expr(hi, env)?;
                    if lt != Type::Int || ht != Type::Int {
                        return Err(self.unsupported(format!(
                            "range bounds are {} and {}, not ints",
                            lt.name(),
                            ht.name()
                        )));
                    }
                    let inner = self.loop_body(body, env, Some((v, Type::Int)))?;
                    let (tl, th) = (self.tmp(), self.tmp());
                    let dots = if *inclusive { "..=" } else { ".." };
                    out.push_str(&format!(
                        "{{ let {tl}: i64 = {lc}; let {th}: i64 = {hc}; for mut v_{v} in {tl}{dots}{th} {{ {inner}}} }} "
                    ));
                }
                Stmt::ForEach(v, xs, body) => {
                    let (xc, xt) = self.expr(xs, env)?;
                    if xt == Type::Str {
                        // Bytes, as ints, like the interpreter.
                        let inner = self.loop_body(body, env, Some((v, Type::Int)))?;
                        let (t, b) = (self.tmp(), self.tmp());
                        out.push_str(&format!(
                            "{{ let {t}: Vec<u8> = ({xc}).into_bytes(); for {b} in {t} {{ let mut v_{v}: i64 = {b} as i64; {inner}}} }} "
                        ));
                        continue;
                    }
                    let Type::Arr(elem) = xt else {
                        return Err(
                            self.unsupported(format!("`for {v} in ...` over a {}", xt.name()))
                        );
                    };
                    let inner = self.loop_body(body, env, Some((v, *elem.clone())))?;
                    let t = self.tmp();
                    out.push_str(&format!(
                        "{{ let {t}: {} = {xc}; for mut v_{v} in {t} {{ {inner}}} }} ",
                        Type::Arr(elem).rust()
                    ));
                }
                Stmt::Break => out.push_str("break; "),
                Stmt::Continue => out.push_str("continue; "),
                Stmt::Return(e) => {
                    let (c, t) = self.expr(e, env)?;
                    let c = self.to_ret(c, &t, "the `return` value")?;
                    out.push_str(&format!("break 'fbody {c}; "));
                }
                Stmt::Expr(e) => {
                    let (c, _) = self.expr(e, env)?;
                    out.push_str(&format!("let _ = {c}; "));
                }
            }
        }
        Ok(())
    }

    fn call(&mut self, n: &str, args: &[Expr], env: &Env) -> G {
        let one = |g: &mut Self| -> G {
            args.first()
                .ok_or_else(|| g.unsupported(format!("`{n}` needs an argument")))
                .and_then(|a| g.expr(a, env))
        };
        match n {
            "len" => {
                let (c, t) = self.borrow(&args[0], env)?;
                match t {
                    Type::Str | Type::Arr(_) => Ok((format!("({c}.len() as i64)"), Type::Int)),
                    other => Err(self.unsupported(format!("len of a {}", other.name()))),
                }
            }
            "sum_arr" | "mean_arr" => {
                let (c, t) = self.borrow(&args[0], env)?;
                let elem = match &t {
                    Type::Arr(e) => (**e).clone(),
                    other => return Err(self.unsupported(format!("{n} of a {}", other.name()))),
                };
                match (n, elem) {
                    ("sum_arr", Type::Int) => Ok((format!("h_sum_i({c})"), Type::Int)),
                    ("sum_arr", Type::Float) => Ok((format!("h_sum_f({c})"), Type::Float)),
                    ("mean_arr", Type::Int) => Ok((format!("h_mean_i({c})"), Type::Float)),
                    ("mean_arr", Type::Float) => Ok((format!("h_mean_f({c})"), Type::Float)),
                    _ => Err(self.unsupported(format!("{n} of a {}", t.name()))),
                }
            }
            "abs" => match one(self)? {
                (c, Type::Int) => Ok((format!("({c}).wrapping_abs()"), Type::Int)),
                (c, Type::Float) => Ok((format!("({c}).abs()"), Type::Float)),
                (_, t) => Err(self.unsupported(format!("abs of a {}", t.name()))),
            },
            "min" | "max" => {
                let (ac, at) = self.expr(&args[0], env)?;
                let (bc, bt) = self.expr(&args[1], env)?;
                if at == Type::Int && bt == Type::Int {
                    Ok((format!("h_{n}_i({ac}, {bc})"), Type::Int))
                } else if is_num(&at) && is_num(&bt) {
                    let ac = convert(ac, &at, &Type::Float).unwrap_or_default();
                    let bc = convert(bc, &bt, &Type::Float).unwrap_or_default();
                    Ok((format!("h_{n}_f({ac}, {bc})"), Type::Float))
                } else {
                    Err(self.unsupported(format!("{n} of {} and {}", at.name(), bt.name())))
                }
            }
            "push" => {
                let (ac, at) = self.expr(&args[0], env)?;
                let (xc, xt) = self.expr(&args[1], env)?;
                let Type::Arr(elem) = &at else {
                    return Err(self.unsupported(format!("push onto a {}", at.name())));
                };
                let xc = convert(xc, &xt, elem).ok_or_else(|| {
                    self.unsupported(format!("push of a {} onto a {}", xt.name(), at.name()))
                })?;
                let (t1, t2) = (self.tmp(), self.tmp());
                Ok((
                    format!("{{ let {t1} = {ac}; let {t2} = {xc}; h_push(&*bb, {t1}, {t2}) }}"),
                    at.clone(),
                ))
            }
            "int" => match self.borrow(&args[0], env)? {
                (c, Type::Int) => Ok((format!("(*{c})"), Type::Int)),
                (c, Type::Float) => Ok((format!("((*{c}) as i64)"), Type::Int)),
                (c, Type::Str) => Ok((format!("h_parse_i({c})"), Type::Int)),
                (_, t) => Err(self.unsupported(format!("int of a {}", t.name()))),
            },
            "float" => match self.borrow(&args[0], env)? {
                (c, Type::Int) => Ok((format!("((*{c}) as f64)"), Type::Float)),
                (c, Type::Float) => Ok((format!("(*{c})"), Type::Float)),
                (c, Type::Str) => Ok((format!("h_parse_f({c})"), Type::Float)),
                (_, t) => Err(self.unsupported(format!("float of a {}", t.name()))),
            },
            "str" => match self.borrow(&args[0], env)? {
                (c, Type::Int) => Ok((format!("({c}).to_string()"), Type::Str)),
                (c, Type::Float) => Ok((format!("format!(\"{{:?}}\", {c})"), Type::Str)),
                (c, Type::Str) => Ok((format!("({c}).clone()"), Type::Str)),
                (_, t) => Err(self.unsupported(format!("str of a {}", t.name()))),
            },
            "code" | "chr" | "substr" | "find" => {
                // Evaluate every argument into a temporary first, then
                // borrow the strings (no borrow is live across a call).
                let mut s = String::from("{ ");
                let mut names = Vec::new();
                for a in args {
                    // A string variable is borrowed, not cloned, so
                    // `code(s, i)` in a loop stays O(1).
                    let (c, t) = match a {
                        Expr::Var(n) if env.get(n).is_some_and(|t| t.is_heap()) => {
                            self.borrow(a, env)?
                        }
                        _ => self.expr(a, env)?,
                    };
                    let tn = self.tmp();
                    s.push_str(&format!("let {tn} = {c}; "));
                    names.push((tn, t));
                }
                let sig: Vec<&Type> = names.iter().map(|(_, t)| t).collect();
                let v = |i: usize| names[i].0.clone();
                let (call, ty) = match (n, sig.as_slice()) {
                    ("code", [Type::Str, Type::Int]) => {
                        (format!("h_code(&{}, {})", v(0), v(1)), Type::Int)
                    }
                    ("chr", [Type::Int]) => (format!("h_chr({})", v(0)), Type::Str),
                    ("substr", [Type::Str, Type::Int, Type::Int]) => (
                        format!("h_substr(&{}, {}, {})", v(0), v(1), v(2)),
                        Type::Str,
                    ),
                    ("find", [Type::Str, Type::Str]) => {
                        (format!("h_find(&{}, &{})", v(0), v(1)), Type::Int)
                    }
                    _ => {
                        let ts: Vec<String> = sig.iter().map(|t| t.name()).collect();
                        return Err(self.unsupported(format!("{n}({})", ts.join(", "))));
                    }
                };
                s.push_str(&call);
                s.push_str(" }");
                Ok((s, ty))
            }
            _ => {
                let def = self
                    .prog
                    .get(n)
                    .ok_or_else(|| self.unsupported(format!("unknown function `{n}`")))?;
                if def.params.len() != args.len() {
                    return Err(self.unsupported(format!("wrong number of arguments to `{n}`")));
                }
                let mut s = String::from("{ ");
                let mut names = Vec::new();
                for (i, a) in args.iter().enumerate() {
                    let (c, t) = self.expr(a, env)?;
                    let want = param_ty(def, i);
                    let c = convert(c, &t, &want).ok_or_else(|| {
                        self.unsupported(format!(
                            "argument {} of `{n}` is a {} but the parameter is {}",
                            i + 1,
                            t.name(),
                            want.name()
                        ))
                    })?;
                    let tn = self.tmp();
                    s.push_str(&format!("let {tn} = {c}; "));
                    names.push(tn);
                }
                s.push_str(&format!(
                    "f_{n}(bb{}{}) }}",
                    if names.is_empty() { "" } else { ", " },
                    names.join(", ")
                ));
                Ok((s, self.ret_ty(n)))
            }
        }
    }

    fn binary(&mut self, op: &str, l: &Expr, r: &Expr, env: &Env) -> G {
        if op == "&&" || op == "||" {
            let lc = self.truthy(l, env)?;
            let rc = self.truthy(r, env)?;
            return Ok((format!("(({lc} {op} {rc}) as i64)"), Type::Int));
        }
        let (lc, lt) = self.borrow(l, env)?;
        let (rc, rt) = self.borrow(r, env)?;
        let (t1, t2) = (self.tmp(), self.tmp());
        // Evaluate both operands into temporaries first (left to
        // right, like the interpreter), so calls in them can use the
        // budget mutably.
        let wrap = |body: String| format!("{{ let {t1} = {lc}; let {t2} = {rc}; {body} }}");
        let num = is_num(&lt) && is_num(&rt);
        let both_int = lt == Type::Int && rt == Type::Int;
        let f = |t: &str, ty: &Type| {
            if *ty == Type::Int {
                format!("(*{t} as f64)")
            } else {
                format!("(*{t})")
            }
        };
        match op {
            "==" | "!=" => {
                let body = if both_int {
                    format!("((*{t1} {op} *{t2}) as i64)")
                } else if num {
                    format!("(({} {op} {}) as i64)", f(&t1, &lt), f(&t2, &rt))
                } else if lt == rt {
                    format!("(({t1} {op} {t2}) as i64)")
                } else {
                    // Arrays of different element types, or a str
                    // with a number (a type error in the interpreter).
                    return Err(self.unsupported(format!(
                        "comparing {} with {}",
                        lt.name(),
                        rt.name()
                    )));
                };
                Ok((wrap(body), Type::Int))
            }
            "<" | "<=" | ">" | ">=" => {
                let body = if both_int {
                    format!("((*{t1} {op} *{t2}) as i64)")
                } else if num {
                    format!("(({} {op} {}) as i64)", f(&t1, &lt), f(&t2, &rt))
                } else if lt == Type::Str && rt == Type::Str {
                    format!("(({t1} {op} {t2}) as i64)")
                } else {
                    return Err(self.unsupported(format!(
                        "`{op}` between {} and {}",
                        lt.name(),
                        rt.name()
                    )));
                };
                Ok((wrap(body), Type::Int))
            }
            "+" if lt == Type::Str && rt == Type::Str => {
                Ok((wrap(format!("h_concat(&*bb, {t1}, {t2})")), Type::Str))
            }
            "+" | "-" | "*" | "/" | "%" if both_int => {
                let body = match op {
                    "+" => format!("(*{t1}).wrapping_add(*{t2})"),
                    "-" => format!("(*{t1}).wrapping_sub(*{t2})"),
                    "*" => format!("(*{t1}).wrapping_mul(*{t2})"),
                    "/" => format!("h_div_i(*{t1}, *{t2})"),
                    _ => format!("h_rem_i(*{t1}, *{t2})"),
                };
                Ok((wrap(body), Type::Int))
            }
            "+" | "-" | "*" | "/" if num => {
                let (a, b) = (f(&t1, &lt), f(&t2, &rt));
                let body = match op {
                    "/" => format!("h_div_f({a}, {b})"),
                    _ => format!("({a} {op} {b})"),
                };
                Ok((wrap(body), Type::Float))
            }
            _ => Err(self.unsupported(format!("`{op}` between {} and {}", lt.name(), rt.name()))),
        }
    }

    /// Convert a value of type `t` to the function's return type.
    fn to_ret(&self, code: String, t: &Type, what: &str) -> Result<String, String> {
        convert(code, t, &self.ret).ok_or_else(|| {
            if self.ret_annotated {
                self.unsupported(format!(
                    "{what} is a {} but the function is declared -> {}",
                    t.name(),
                    self.ret.name()
                ))
            } else {
                self.unsupported(format!(
                    "it returns a {} but has no return type; add -> {} to optimize it",
                    t.name(),
                    t.name()
                ))
            }
        })
    }

    /// The Rust statements for one loop iteration: a step, then the
    /// body, with `extra` (the loop variable) in scope.
    fn loop_body(
        &mut self,
        body: &Expr,
        env: &Env,
        extra: Option<(&str, Type)>,
    ) -> Result<String, String> {
        let mut env2 = env.clone();
        if let Some((n, t)) = extra {
            env2.insert(n.to_string(), t);
        }
        let mut inner = String::from("h_step(bb); ");
        match body {
            Expr::Block(bs, tail) => {
                self.stmts(bs, &mut env2, &mut inner)?;
                let (tc, _) = self.expr(tail, &env2)?;
                inner.push_str(&format!("let _ = {tc}; "));
            }
            other => {
                let (tc, _) = self.expr(other, &env2)?;
                inner.push_str(&format!("let _ = {tc}; "));
            }
        }
        Ok(inner)
    }

    fn function(&mut self, def: &FnDef) -> Result<String, String> {
        self.current = def.name.clone();
        self.ret = def.ret.clone();
        self.ret_annotated = def.ret_annotated;
        let mut env = Env::new();
        let mut params = Vec::new();
        for p in &def.params {
            env.insert(p.name.clone(), p.ty.clone());
            params.push(format!("mut v_{}: {}", p.name, p.ty.rust()));
        }
        let (body, bt) = self.expr(&def.body, &env)?;
        let body = self.to_ret(body, &bt, "the body")?;
        // `return e` is `break 'fbody e`, so the depth is still
        // restored after an early return.
        Ok(format!(
            "fn f_{}(bb: &mut B{}{}) -> {} {{\n    h_enter(bb);\n    let r: {} = 'fbody: {{ {body} }};\n    bb.depth -= 1;\n    r\n}}\n",
            def.name,
            if params.is_empty() { "" } else { ", " },
            params.join(", "),
            def.ret.rust(),
            def.ret.rust(),
        ))
    }
}

fn wrapper(def: &FnDef) -> String {
    let mut conv = Vec::new();
    for (i, p) in def.params.iter().enumerate() {
        let f = match &p.ty {
            Type::Int => "a_i",
            Type::Float => "a_f",
            Type::Str => "a_s",
            Type::Arr(e) if **e == Type::Int => "a_ai",
            _ => "a_af",
        };
        conv.push(format!("{f}(&args[{i}])"));
    }
    let ret = match &def.ret {
        Type::Int => "R::I",
        Type::Float => "R::F",
        Type::Str => "R::S",
        Type::Arr(e) if **e == Type::Int => "R::AI",
        _ => "R::AF",
    };
    format!(
        r#"
#[no_mangle]
pub unsafe extern "C" fn {sym}(args: *const ForgeArg, nargs: usize, ctl: *mut ForgeCtl) {{
    let ctl = &mut *ctl;
    let args: &[ForgeArg] = if nargs == 0 {{ &[] }} else {{ std::slice::from_raw_parts(args, nargs) }};
    let mut bb = h_budget(ctl);
    if nargs != {arity} {{
        let e: Box<dyn std::any::Any + Send> = Box::new(FE {{ kind: 1, msg: "wrong number of arguments".to_string() }});
        h_finish(ctl, &bb, Err(e));
        return;
    }}
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {{
        {ret}(f_{name}(&mut bb{sep}{args}))
    }}));
    h_finish(ctl, &bb, r);
}}
"#,
        sym = entry_symbol(&def.name),
        arity = def.params.len(),
        name = def.name,
        sep = if conv.is_empty() { "" } else { ", " },
        args = conv.join(", "),
    )
}

/// Generate the Rust library for `root` and every function it can
/// reach. Errors explain why the function cannot be compiled.
pub fn gen_rust(program: &Program, root: &str) -> Result<String, String> {
    let def = program
        .get(root)
        .ok_or_else(|| format!("unknown function `{root}`"))?;
    for p in &def.params {
        if !abi_type_ok(&p.ty) {
            return Err(format!(
                "`{root}`: parameter `{}` is a {}; optimized functions take int, float, str, [int] or [float]",
                p.name,
                p.ty.name()
            ));
        }
    }
    if !abi_type_ok(&def.ret) {
        return Err(format!(
            "`{root}` returns a {}; optimized functions return int, float, str, [int] or [float]",
            def.ret.name()
        ));
    }
    let mut g = Gen {
        prog: program,
        tmp: 0,
        current: root.to_string(),
        ret: Type::Int,
        ret_annotated: false,
    };
    let mut out = PRELUDE.replace("ABI_VERSION_VALUE", &ABI_VERSION.to_string());
    for name in program.reachable(root) {
        let f = &program.funcs[&name];
        out.push_str(&g.function(f)?);
    }
    out.push_str(&wrapper(def));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::parse_program;

    #[test]
    fn generates_only_reachable_functions() {
        let p = parse_program(
            "fn a(n) = b(n) + 1\nfn b(n) = n * 2\nfn unrelated(s: str) -> str = s + s",
        )
        .unwrap();
        let src = gen_rust(&p, "a").unwrap();
        assert!(src.contains("fn f_a("));
        assert!(src.contains("fn f_b("));
        assert!(!src.contains("fn f_unrelated("));
        assert!(src.contains("forge_entry_a"));
        assert!(!src.contains("forge_entry_b"));
    }

    #[test]
    fn refuses_what_typed_rust_cannot_express() {
        let p = parse_program("fn g(n) = n / 2.0").unwrap();
        let e = gen_rust(&p, "g").unwrap_err();
        assert!(e.contains("add -> float"), "{e}");
        let p = parse_program("fn h(n: int) -> int = { let s = 0; s = s + 0.5; 1 }").unwrap();
        let e = gen_rust(&p, "h").unwrap_err();
        assert!(e.contains("changes type from int to float"), "{e}");
        let p = parse_program("fn k(xs: [str]) -> int = len(xs)").unwrap();
        assert!(gen_rust(&p, "k").unwrap_err().contains("parameter `xs`"));
    }
}
