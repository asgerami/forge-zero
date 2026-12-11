//! ForgeLang: a tiny pure expression language for hot functions.
//!
//! Values are `Int(i64) | Float(f64) | Str(String) | Arr(Vec<Value>)`.
//! Arithmetic promotes Int to Float when either side is Float. Strings
//! support `+` (concat), comparison and `len`. Arrays support literals
//! `[1, 2, 3]`, indexing `a[i]` and the builtins below.
//!
//! Types can be annotated, e.g.
//!   fn float_sum(n: int) -> float = { let s = 0.0; ... s }
//!   fn str_len(s: str) -> int = len(s)
//!   fn arr_total(a: [int]) -> int = sum_arr(a)
//! Annotated parameters and returns are checked (and Int is promoted
//! to Float where a float is declared). Unannotated ones are dynamic
//! in the interpreter and `int` for the optimizer, so every older
//! program still parses and runs unchanged.
//!
//! Builtins: len, sum_arr, mean_arr, abs, min, max, push, int, float,
//! str. `true` / `false` are the ints 1 / 0.
//!
//! Safety: every evaluation runs under a [`Limits`] budget. A *step*
//! is one user-function call or one `while` iteration. The compiled
//! (optimized) code counts steps at exactly the same places, so both
//! engines stop at the same point and the optimizer's proof can
//! compare errors as well as values. Recursion depth, wall time and
//! string/array size are bounded too, so no input can hang or exhaust
//! the host.
//!
//! The tree-walking interpreter is deliberately simple (HashMap env
//! lookups, boxed AST, per-call profiling); the optimizer is the fast
//! path.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::optimizer::Registry;
use crate::profiler::Profiler;

pub const DEFAULT_PROGRAM: &str = r#"
fn fib(n) = if n < 2 { n } else { fib(n-1) + fib(n-2) }
fn sum(n) = { let s = 0; let i = 1; while i <= n { s = s + i; i = i + 1; } s }
fn is_prime(n) = if n < 2 { 0 } else { let d = 2; let p = 1; while d * d <= n { if n % d == 0 { p = 0; } d = d + 1; } p }
fn is_prime_from(n, d) = if d * d > n { 1 } else if n % d == 0 { 0 } else { is_prime_from(n, d + 1) }
fn gcd(a, b) = if b == 0 { a } else { gcd(b, a % b) }
fn float_sum(n: int) -> float = { let s = 0.0; let i = 1; while i <= n { s = s + i; i = i + 1; } s }
fn float_mean(a: int, b: int, c: int, d: int) -> float = (a + b + c + d) / 4.0
fn str_len(s: str) -> int = len(s)
fn concat_len(a: str, b: str) -> int = len(a + b)
fn arr_total(a: [int]) -> int = sum_arr(a)
fn arr_mean(a: [float]) -> float = mean_arr(a)
fn arr_sum_n(n: int) -> int = { let a = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]; let s = 0; let i = 0; while i < n { s = s + a[i]; i = i + 1; } s }
"#;

/// Builtin functions and their arity.
pub const BUILTINS: &[(&str, usize)] = &[
    ("len", 1),
    ("sum_arr", 1),
    ("mean_arr", 1),
    ("abs", 1),
    ("min", 2),
    ("max", 2),
    ("push", 2),
    ("int", 1),
    ("float", 1),
    ("str", 1),
    ("code", 2),
    ("chr", 1),
    ("substr", 3),
    ("find", 2),
];

// String builtins. Strings are UTF-8 and indexed by byte, like `len`.
// Compiled code uses copies of these (codegen PRELUDE), so the two
// engines agree by construction; the proof checks it anyway.

/// `code(s, i)`: the byte at index `i`, as an int.
pub fn str_code(s: &str, i: i64) -> Result<i64, String> {
    if i < 0 || i as usize >= s.len() {
        return Err(format!("string index {i} out of bounds (len {})", s.len()));
    }
    Ok(s.as_bytes()[i as usize] as i64)
}

/// `chr(n)`: the one-character string for code point `n`.
pub fn str_chr(n: i64) -> Result<String, String> {
    u32::try_from(n)
        .ok()
        .and_then(char::from_u32)
        .map(|c| c.to_string())
        .ok_or_else(|| format!("chr(): {n} is not a valid character code"))
}

/// `substr(s, start, n)`: up to `n` bytes from `start`, clamped to the
/// string; an error if the range splits a multi-byte character.
pub fn str_substr(s: &str, start: i64, n: i64) -> Result<String, String> {
    let len = s.len() as i64;
    let a = start.clamp(0, len);
    let b = a.saturating_add(n.max(0)).min(len);
    s.get(a as usize..b as usize)
        .map(|x| x.to_string())
        .ok_or_else(|| format!("substr(): bytes {a}..{b} split a multi-byte character"))
}

/// `find(s, sub)`: byte index of the first `sub` in `s`, or -1.
pub fn str_find(s: &str, sub: &str) -> i64 {
    s.find(sub).map(|i| i as i64).unwrap_or(-1)
}

pub fn builtin_arity(name: &str) -> Option<usize> {
    BUILTINS.iter().find(|(n, _)| *n == name).map(|(_, a)| *a)
}

const KEYWORDS: &[&str] = &[
    "fn", "let", "mut", "while", "if", "else", "true", "false", "return", "for", "loop", "break",
    "continue",
];

/// `x op= e` operators, desugared to `x = x op e`.
const COMPOUND_OPS: &[&str] = &["+=", "-=", "*=", "/=", "%="];

// ---------------------------------------------------------------- Values / types

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Int(i64),
    Float(f64),
    Str(String),
    Arr(Vec<Value>),
}

impl Value {
    pub fn as_int(&self) -> Result<i64, String> {
        match self {
            Value::Int(n) => Ok(*n),
            other => Err(format!("expected int, got {}", describe(other))),
        }
    }
    pub fn as_float(&self) -> Result<f64, String> {
        match self {
            Value::Float(f) => Ok(*f),
            Value::Int(n) => Ok(*n as f64),
            other => Err(format!("expected a number, got {}", describe(other))),
        }
    }
    pub fn as_str(&self) -> Result<&str, String> {
        match self {
            Value::Str(s) => Ok(s),
            other => Err(format!("expected str, got {}", describe(other))),
        }
    }
    pub fn truthy(&self) -> bool {
        match self {
            Value::Int(n) => *n != 0,
            Value::Float(f) => *f != 0.0,
            Value::Str(s) => !s.is_empty(),
            Value::Arr(a) => !a.is_empty(),
        }
    }
    pub fn type_name(&self) -> &'static str {
        match self {
            Value::Int(_) => "int",
            Value::Float(_) => "float",
            Value::Str(_) => "str",
            Value::Arr(_) => "array",
        }
    }
    /// Exact equality, used by the optimizer's proof. The interpreter
    /// coerces annotated returns to their declared type, and the
    /// compiled code returns typed values, so exact comparison is
    /// the right check: `Int(1)` and `Float(1.0)` are different
    /// answers to a caller.
    pub fn exact_eq(&self, other: &Value) -> bool {
        match (self, other) {
            // NaN cannot be produced from the language's operations on
            // finite inputs except via float("nan"); treat identical
            // bit patterns as equal so a NaN result can be proven too.
            (Value::Float(a), Value::Float(b)) => a == b || a.to_bits() == b.to_bits(),
            (Value::Arr(a), Value::Arr(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.exact_eq(y))
            }
            _ => self == other,
        }
    }
}

/// Language-level equality for `==` / `!=`: numbers compare by value
/// (an int equals the same float), strings and arrays element-wise.
pub fn values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Int(_) | Value::Float(_), Value::Int(_) | Value::Float(_)) => {
            a.as_float().unwrap_or(f64::NAN) == b.as_float().unwrap_or(f64::NAN)
        }
        (Value::Str(x), Value::Str(y)) => x == y,
        (Value::Arr(x), Value::Arr(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| values_equal(p, q))
        }
        _ => false,
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Int(n) => write!(f, "{n}"),
            Value::Float(x) => write!(f, "{x:?}"),
            Value::Str(s) => write!(f, "{s}"),
            Value::Arr(a) => {
                let parts: Vec<String> = a.iter().map(literal).collect();
                write!(f, "[{}]", parts.join(", "))
            }
        }
    }
}

/// A value written the way it would appear in source code.
pub fn literal(v: &Value) -> String {
    match v {
        Value::Str(s) => format!("{s:?}"),
        other => format!("{other}"),
    }
}

/// Short, typed description of a value for error messages.
pub fn describe(v: &Value) -> String {
    let mut s = literal(v);
    if s.len() > 60 {
        let cut = (0..=57).rev().find(|i| s.is_char_boundary(*i)).unwrap_or(0);
        s.truncate(cut);
        s.push_str("...");
    }
    format!("{} {s}", v.type_name())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Type {
    Int,
    Float,
    Str,
    Arr(Box<Type>),
}

impl Type {
    pub fn rust(&self) -> String {
        match self {
            Type::Int => "i64".into(),
            Type::Float => "f64".into(),
            Type::Str => "String".into(),
            Type::Arr(e) => format!("Vec<{}>", e.rust()),
        }
    }
    pub fn name(&self) -> String {
        match self {
            Type::Int => "int".into(),
            Type::Float => "float".into(),
            Type::Str => "str".into(),
            Type::Arr(e) => format!("[{}]", e.name()),
        }
    }
    pub fn is_heap(&self) -> bool {
        matches!(self, Type::Str | Type::Arr(_))
    }
}

/// Convert `v` to the declared type `ty`, promoting Int to Float.
/// Used for annotated parameters and returns.
pub fn coerce(ty: &Type, v: &Value) -> Result<Value, String> {
    match (ty, v) {
        (Type::Int, Value::Int(_))
        | (Type::Float, Value::Float(_))
        | (Type::Str, Value::Str(_)) => Ok(v.clone()),
        (Type::Float, Value::Int(n)) => Ok(Value::Float(*n as f64)),
        (Type::Arr(elem), Value::Arr(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for (i, item) in items.iter().enumerate() {
                out.push(coerce(elem, item).map_err(|_| {
                    format!(
                        "expected {}, but element {i} is {}",
                        ty.name(),
                        describe(item)
                    )
                })?);
            }
            Ok(Value::Arr(out))
        }
        _ => Err(format!("expected {}, got {}", ty.name(), describe(v))),
    }
}

// ---------------------------------------------------------------- Limits / errors

/// Budget for one top-level call. A step is one user-function call
/// or one `while` loop iteration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_steps: u64,
    pub max_depth: u64,
    /// Wall-clock limit in milliseconds; 0 means none.
    pub timeout_ms: u64,
    pub max_str_bytes: usize,
    pub max_array_len: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_steps: 100_000_000,
            max_depth: 2_000,
            timeout_ms: 10_000,
            max_str_bytes: 16 << 20,
            max_array_len: 4 << 20,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrKind {
    Runtime,
    Type,
    StepLimit,
    DepthLimit,
    Timeout,
    SizeLimit,
}

impl ErrKind {
    pub fn code(self) -> u32 {
        match self {
            ErrKind::Runtime => 0,
            ErrKind::Type => 1,
            ErrKind::StepLimit => 2,
            ErrKind::DepthLimit => 3,
            ErrKind::Timeout => 4,
            ErrKind::SizeLimit => 5,
        }
    }
    pub fn from_code(c: u32) -> Self {
        match c {
            1 => ErrKind::Type,
            2 => ErrKind::StepLimit,
            3 => ErrKind::DepthLimit,
            4 => ErrKind::Timeout,
            5 => ErrKind::SizeLimit,
            _ => ErrKind::Runtime,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            ErrKind::Runtime => "runtime_error",
            ErrKind::Type => "type_error",
            ErrKind::StepLimit => "step_limit",
            ErrKind::DepthLimit => "depth_limit",
            ErrKind::Timeout => "timeout",
            ErrKind::SizeLimit => "size_limit",
        }
    }
}

/// A runtime error with the call trace that led to it (innermost
/// call first) and, where we can tell, a hint on how to fix it.
#[derive(Debug, Clone, PartialEq)]
pub struct EvalError {
    pub kind: ErrKind,
    pub message: String,
    pub trace: Vec<String>,
    /// Set for `break`, `continue` and `return`, which travel up the
    /// interpreter like errors until a loop or the function call
    /// catches them. Never seen outside the interpreter.
    flow: Option<Box<Flow>>,
}

#[derive(Debug, Clone, PartialEq)]
enum Flow {
    Break,
    Continue,
    Return(Value),
}

impl EvalError {
    pub fn new(kind: ErrKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            trace: Vec::new(),
            flow: None,
        }
    }
    fn flow(f: Flow) -> Self {
        Self {
            kind: ErrKind::Runtime,
            message: String::new(),
            trace: Vec::new(),
            flow: Some(Box::new(f)),
        }
    }
    pub fn runtime(message: impl Into<String>) -> Self {
        Self::new(ErrKind::Runtime, message)
    }
    pub fn type_err(message: impl Into<String>) -> Self {
        Self::new(ErrKind::Type, message)
    }
    pub fn hint(&self) -> Option<String> {
        hint_for(self)
    }
}

impl fmt::Display for EvalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)?;
        if !self.trace.is_empty() {
            write!(f, " (in {})", self.trace.join(" <- "))?;
        }
        Ok(())
    }
}

impl From<String> for EvalError {
    fn from(s: String) -> Self {
        EvalError::type_err(s)
    }
}

fn hint_for(e: &EvalError) -> Option<String> {
    let m = e.message.as_str();
    let h = match e.kind {
        ErrKind::StepLimit => "the call ran more loop iterations or function calls than allowed; check that every while condition eventually becomes false and recursion reaches its base case, or raise max_steps",
        ErrKind::DepthLimit => "recursion went too deep; check the base case, or rewrite the recursion as a while loop",
        ErrKind::Timeout => "the call took longer than the time limit; check for loops that never end, or raise timeout_ms",
        ErrKind::SizeLimit => "a string or array grew past the size limit; check loops that keep appending",
        ErrKind::Type if m.contains("has no type annotation") => return None,
        ErrKind::Type if m.starts_with("cannot compare") && m.contains("str") => "characters are ints (byte values), from code(s, i), for c in s and char literals: compare them as c == 'a'; to compare strings use substr(s, i, 1) == \"a\"",
        ErrKind::Type if m.contains("+") && m.contains("str") => "to join text and numbers, convert first: \"n=\" + str(n); a char literal like 'a' is an int, so append chr('a') or \"a\"",
        ErrKind::Type if m.starts_with("cannot loop over") => "for x in xs takes an array; to count, use a range: for i in 0..n { ... }",
        ErrKind::Type if m.starts_with("argument") => "annotate parameter types to say what a function takes, e.g. fn f(xs: [int], s: str) -> float",
        ErrKind::Type if m.contains("declared to return") => "return a value of the declared type, or change the -> annotation",
        _ if m.contains("division by zero") || m.contains("modulo by zero") => {
            "guard the divisor, e.g. if b == 0 { 0 } else { a / b }"
        }
        _ if m.contains("out of bounds") => {
            "valid indexes are 0 to len(a) - 1; check the index with i < len(a) first"
        }
        _ if m.contains("mean_arr of an empty") => "check len(a) > 0 before taking the mean",
        _ => return None,
    };
    Some(h.to_string())
}

// ---------------------------------------------------------------- Diagnostics (static errors)

/// A syntax or static-check error at a position in the source.
#[derive(Debug, Clone, PartialEq)]
pub struct Diagnostic {
    pub message: String,
    pub line: usize,
    pub col: usize,
    /// Width of the caret under the error.
    pub len: usize,
    /// The source line the error is on.
    pub line_text: String,
    pub hint: Option<String>,
}

impl Diagnostic {
    pub fn render(&self) -> String {
        let mut out = format!(
            "error: {}\n --> line {}, column {}\n",
            self.message, self.line, self.col
        );
        if !self.line_text.is_empty() {
            let num = self.line.to_string();
            let pad = " ".repeat(num.len());
            out.push_str(&format!(
                "{pad} |\n{num} | {}\n{pad} | {}{}\n",
                self.line_text,
                " ".repeat(self.col.saturating_sub(1)),
                "^".repeat(self.len.max(1))
            ));
        }
        if let Some(h) = &self.hint {
            out.push_str(&format!("hint: {h}\n"));
        }
        out
    }
}

pub fn render_diagnostics(d: &[Diagnostic]) -> String {
    d.iter().map(|x| x.render()).collect::<Vec<_>>().join("\n")
}

fn line_text(src: &str, line: usize) -> String {
    src.lines()
        .nth(line.saturating_sub(1))
        .unwrap_or("")
        .to_string()
}

/// Closest name by edit distance, for "did you mean" hints.
fn did_you_mean<'a>(name: &str, candidates: impl Iterator<Item = &'a String>) -> Option<String> {
    let mut best: Option<(usize, &String)> = None;
    for c in candidates {
        let d = edit_distance(name, c);
        let limit = (name.len().max(c.len()) / 3).max(1);
        if d <= limit && best.map(|(bd, _)| d < bd).unwrap_or(true) {
            best = Some((d, c));
        }
    }
    best.map(|(_, c)| c.clone())
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        prev = cur;
    }
    prev[b.len()]
}

// ---------------------------------------------------------------- AST

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Num(i64),
    Float(f64),
    Str(String),
    Arr(Vec<Expr>),
    Var(String),
    Call(String, Vec<Expr>),
    Bin(String, Box<Expr>, Box<Expr>),
    Unary(String, Box<Expr>),
    If(Box<Expr>, Box<Expr>, Box<Expr>),
    Index(Box<Expr>, Box<Expr>),
    Block(Vec<Stmt>, Box<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    Let(String, Expr),
    Assign(String, Expr),
    /// `xs[i] = v`: replace one element of an array variable.
    SetIndex(String, Expr, Expr),
    While(Expr, Box<Expr>),
    /// `for v in lo..hi { body }` (`..=` when the bool is true): the
    /// bounds are evaluated once; assigning `v` in the body does not
    /// change the iteration.
    ForRange(String, Expr, Expr, bool, Box<Expr>),
    /// `for x in xs { body }`: iterates over a copy of the array, or
    /// over the bytes of a string (as ints, like `code(s, i)`).
    ForEach(String, Expr, Box<Expr>),
    Break,
    Continue,
    Return(Expr),
    Expr(Expr),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub name: String,
    pub ty: Type,
    /// Whether the type was written in the source. Unannotated
    /// parameters are dynamic in the interpreter.
    pub annotated: bool,
}

/// A call site, kept so calls can be re-checked when the program
/// changes (a session can redefine a function another one calls).
#[derive(Debug, Clone, PartialEq)]
pub struct CallSite {
    pub name: String,
    pub argc: usize,
    pub line: usize,
    pub col: usize,
    pub line_text: String,
}

#[derive(Debug, Clone)]
pub struct FnDef {
    pub name: String,
    pub params: Vec<Param>,
    pub ret: Type,
    pub ret_annotated: bool,
    pub body: Expr,
    /// Where the definition starts, and its source text.
    pub line: usize,
    pub src: String,
    pub calls: Vec<CallSite>,
}

impl FnDef {
    pub fn arity(&self) -> usize {
        self.params.len()
    }

    /// `name(a: int, b: [float]) -> float`, as written (unannotated
    /// parts are left out).
    pub fn signature(&self) -> String {
        let ps: Vec<String> = self
            .params
            .iter()
            .map(|p| {
                if p.annotated {
                    format!("{}: {}", p.name, p.ty.name())
                } else {
                    p.name.clone()
                }
            })
            .collect();
        let mut s = format!("{}({})", self.name, ps.join(", "));
        if self.ret_annotated {
            s.push_str(&format!(" -> {}", self.ret.name()));
        }
        s
    }

    /// Identity of the definition's meaning (not its position), used
    /// to tell when a compiled version is out of date.
    pub fn fingerprint(&self) -> String {
        format!(
            "{:?}|{:?}|{}|{:?}",
            self.params, self.ret, self.ret_annotated, self.body
        )
    }

    /// User functions this one calls directly.
    pub fn callees(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for c in &self.calls {
            if builtin_arity(&c.name).is_none() && !out.contains(&c.name) {
                out.push(c.name.clone());
            }
        }
        out
    }
}

#[derive(Debug, Clone, Default)]
pub struct Program {
    pub funcs: HashMap<String, FnDef>,
}

impl Program {
    pub fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = self.funcs.keys().cloned().collect();
        v.sort();
        v
    }
    pub fn get(&self, name: &str) -> Option<&FnDef> {
        self.funcs.get(name)
    }
    /// `root` and every user function reachable from it, sorted.
    pub fn reachable(&self, root: &str) -> Vec<String> {
        let mut seen: Vec<String> = Vec::new();
        let mut stack = vec![root.to_string()];
        while let Some(n) = stack.pop() {
            if seen.contains(&n) {
                continue;
            }
            if let Some(def) = self.get(&n) {
                stack.extend(def.callees());
                seen.push(n);
            }
        }
        seen.sort();
        seen
    }
}

// ---------------------------------------------------------------- Lexer

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(i64),
    Float(f64),
    Str(String),
    Ident(String),
    Sym(String),
    Eof,
}

impl Tok {
    fn show(&self) -> String {
        match self {
            Tok::Num(n) => format!("`{n}`"),
            Tok::Float(x) => format!("`{x}`"),
            Tok::Str(s) => format!("string {s:?}"),
            Tok::Ident(s) => format!("`{s}`"),
            Tok::Sym(s) => format!("`{s}`"),
            Tok::Eof => "the end of the source".into(),
        }
    }
}

#[derive(Debug, Clone)]
struct Token {
    tok: Tok,
    line: usize,
    col: usize,
    start: usize,
    end: usize,
}

struct Cursor<'a> {
    src: &'a str,
    chars: Vec<(usize, char)>,
    i: usize,
    line: usize,
    col: usize,
}

impl<'a> Cursor<'a> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.i).map(|c| c.1)
    }
    fn peek_at(&self, k: usize) -> Option<char> {
        self.chars.get(self.i + k).map(|c| c.1)
    }
    fn offset(&self) -> usize {
        self.chars
            .get(self.i)
            .map(|c| c.0)
            .unwrap_or(self.src.len())
    }
    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.i += 1;
        if c == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(c)
    }
    fn diag(
        &self,
        line: usize,
        col: usize,
        len: usize,
        msg: String,
        hint: Option<&str>,
    ) -> Diagnostic {
        Diagnostic {
            message: msg,
            line,
            col,
            len,
            line_text: line_text(self.src, line),
            hint: hint.map(|h| h.to_string()),
        }
    }
}

/// A char literal such as `'a'` or `'\n'`: its byte value, an int
/// (strings are byte strings, and `code(s, i)` returns ints).
fn lex_char(cur: &mut Cursor, line: usize, col: usize) -> Result<i64, Diagnostic> {
    cur.bump(); // opening '
    let bad = |cur: &Cursor, msg: &str| {
        cur.diag(
            line,
            col,
            1,
            msg.into(),
            Some("a char literal is one ASCII character, like 'a' or '\\n', and is an int (its byte value); strings use double quotes: \"text\""),
        )
    };
    let v = match cur.bump() {
        None | Some('\n') => return Err(bad(cur, "unterminated char literal")),
        Some('\'') => return Err(bad(cur, "empty char literal")),
        Some('\\') => match cur.bump() {
            Some('n') => b'\n',
            Some('t') => b'\t',
            Some('r') => b'\r',
            Some('0') => 0,
            Some('\\') => b'\\',
            Some('\'') => b'\'',
            Some('"') => b'"',
            _ => return Err(bad(cur, "unknown escape in char literal")),
        },
        Some(ch) if ch.is_ascii() => ch as u8,
        Some(_) => {
            return Err(bad(
                cur,
                "char literals must be ASCII (strings are indexed by byte)",
            ))
        }
    };
    if cur.peek() != Some('\'') {
        return Err(bad(cur, "a char literal holds exactly one character"));
    }
    cur.bump();
    Ok(v as i64)
}

fn lex(src: &str) -> Result<Vec<Token>, Diagnostic> {
    let mut cur = Cursor {
        src,
        chars: src.char_indices().collect(),
        i: 0,
        line: 1,
        col: 1,
    };
    let mut toks = Vec::new();
    while let Some(c) = cur.peek() {
        let (line, col, start) = (cur.line, cur.col, cur.offset());
        if c.is_whitespace() {
            cur.bump();
            continue;
        }
        if c == '#' || (c == '/' && cur.peek_at(1) == Some('/')) {
            while let Some(c2) = cur.peek() {
                if c2 == '\n' {
                    break;
                }
                cur.bump();
            }
            continue;
        }
        let push = |toks: &mut Vec<Token>, tok: Tok, end: usize| {
            toks.push(Token {
                tok,
                line,
                col,
                start,
                end,
            })
        };
        if c == '"' {
            cur.bump();
            let mut s = String::new();
            loop {
                match cur.bump() {
                    None => {
                        return Err(cur.diag(
                            line,
                            col,
                            1,
                            "unterminated string".into(),
                            Some("close the string with a double quote \""),
                        ))
                    }
                    Some('"') => break,
                    Some('\\') => match cur.bump() {
                        Some('n') => s.push('\n'),
                        Some('t') => s.push('\t'),
                        Some('"') => s.push('"'),
                        Some('\\') => s.push('\\'),
                        Some(other) => {
                            s.push('\\');
                            s.push(other);
                        }
                        None => {
                            return Err(cur.diag(
                                line,
                                col,
                                1,
                                "unterminated string".into(),
                                Some("close the string with a double quote \""),
                            ))
                        }
                    },
                    Some(ch) => s.push(ch),
                }
            }
            push(&mut toks, Tok::Str(s), cur.offset());
            continue;
        }
        if c.is_ascii_digit() {
            let mut n = String::new();
            while let Some(d) = cur.peek() {
                if d.is_ascii_digit() || d == '_' {
                    if d != '_' {
                        n.push(d);
                    }
                    cur.bump();
                } else {
                    break;
                }
            }
            if cur.peek() == Some('.')
                && cur.peek_at(1).map(|d| d.is_ascii_digit()).unwrap_or(false)
            {
                cur.bump();
                n.push('.');
                while let Some(d) = cur.peek() {
                    if d.is_ascii_digit() {
                        n.push(d);
                        cur.bump();
                    } else {
                        break;
                    }
                }
                let x = n.parse::<f64>().map_err(|e| {
                    cur.diag(line, col, n.len(), format!("bad float literal: {e}"), None)
                })?;
                push(&mut toks, Tok::Float(x), cur.offset());
                continue;
            }
            let v = n.parse::<i64>().map_err(|_| {
                cur.diag(
                    line,
                    col,
                    n.len(),
                    format!("integer literal {n} is too large for int"),
                    Some("ints are 64-bit: the largest is 9223372036854775807; use a float for bigger numbers"),
                )
            })?;
            push(&mut toks, Tok::Num(v), cur.offset());
            continue;
        }
        if c.is_alphabetic() || c == '_' {
            let mut s = String::new();
            while let Some(d) = cur.peek() {
                if d.is_alphanumeric() || d == '_' {
                    s.push(d);
                    cur.bump();
                } else {
                    break;
                }
            }
            if !s.is_ascii() {
                return Err(cur.diag(
                    line,
                    col,
                    s.chars().count(),
                    format!("identifier `{s}` is not ASCII"),
                    Some("names may use a-z, A-Z, 0-9 and _"),
                ));
            }
            push(&mut toks, Tok::Ident(s), cur.offset());
            continue;
        }
        if c == '\'' {
            let v = lex_char(&mut cur, line, col)?;
            push(&mut toks, Tok::Num(v), cur.offset());
            continue;
        }
        let next = cur.peek_at(1);
        let two: String = [Some(c), next].iter().flatten().collect();
        if two == ".." {
            cur.bump();
            cur.bump();
            let sym = if cur.peek() == Some('=') {
                cur.bump();
                "..="
            } else {
                ".."
            };
            push(&mut toks, Tok::Sym(sym.into()), cur.offset());
            continue;
        }
        if COMPOUND_OPS.contains(&two.as_str())
            || ["==", "!=", "<=", ">=", "&&", "||", "->"].contains(&two.as_str())
        {
            cur.bump();
            cur.bump();
            push(&mut toks, Tok::Sym(two), cur.offset());
            continue;
        }
        if "(){}[];,=<>+-*/%!:".contains(c) {
            cur.bump();
            push(&mut toks, Tok::Sym(c.to_string()), cur.offset());
            continue;
        }
        let hint = match c {
            '.' => Some(
                "there are no methods or fields: write len(s), not s.len(); push(xs, x), not xs.push(x); a[i] for indexing",
            ),
            '&' => Some("logical and is `&&`"),
            '|' => Some("logical or is `||`"),
            '?' => Some("there is no `? :`; use if c { a } else { b }"),
            _ => None,
        };
        return Err(cur.diag(line, col, 1, format!("unexpected character `{c}`"), hint));
    }
    toks.push(Token {
        tok: Tok::Eof,
        line: cur.line,
        col: cur.col,
        start: src.len(),
        end: src.len(),
    });
    Ok(toks)
}

// ---------------------------------------------------------------- Parser

struct Parser<'a> {
    src: &'a str,
    toks: Vec<Token>,
    pos: usize,
    /// Variables in scope, innermost last. Index 0 holds the params.
    scopes: Vec<Vec<String>>,
    /// Static errors that do not stop parsing (unknown variables...).
    sem: Vec<Diagnostic>,
    calls: Vec<CallSite>,
    fn_names: HashSet<String>,
    /// How many loops enclose the current position (for `break`).
    loop_depth: usize,
}

type PResult<T> = Result<T, Diagnostic>;

impl<'a> Parser<'a> {
    fn tok(&self) -> &Tok {
        &self.toks[self.pos].tok
    }
    fn token(&self) -> &Token {
        &self.toks[self.pos]
    }
    fn tok2(&self) -> &Tok {
        self.tok_at(1)
    }
    fn tok_at(&self, k: usize) -> &Tok {
        self.toks
            .get(self.pos + k)
            .map(|t| &t.tok)
            .unwrap_or(&Tok::Eof)
    }
    fn next(&mut self) -> Token {
        let t = self.toks[self.pos].clone();
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        t
    }
    fn prev_end(&self) -> usize {
        if self.pos == 0 {
            0
        } else {
            self.toks[self.pos - 1].end
        }
    }
    fn is_sym(&self, s: &str) -> bool {
        matches!(self.tok(), Tok::Sym(x) if x == s)
    }
    fn is_ident(&self, s: &str) -> bool {
        matches!(self.tok(), Tok::Ident(x) if x == s)
    }
    fn diag_at(&self, t: &Token, msg: String, hint: Option<String>) -> Diagnostic {
        Diagnostic {
            message: msg,
            line: t.line,
            col: t.col,
            len: self.src[t.start..t.end].chars().count().max(1),
            line_text: line_text(self.src, t.line),
            hint,
        }
    }
    fn err_here(&self, msg: String, hint: Option<&str>) -> Diagnostic {
        self.diag_at(self.token(), msg, hint.map(|h| h.to_string()))
    }
    fn expect_sym(&mut self, s: &str, context: &str, hint: Option<&str>) -> PResult<()> {
        if self.is_sym(s) {
            self.next();
            Ok(())
        } else {
            Err(self.err_here(
                format!("expected `{s}` {context}, found {}", self.tok().show()),
                hint,
            ))
        }
    }
    fn expect_ident(&mut self, what: &str) -> PResult<String> {
        match self.tok().clone() {
            Tok::Ident(s) if !KEYWORDS.contains(&s.as_str()) => {
                self.next();
                Ok(s)
            }
            Tok::Ident(s) => Err(self.err_here(
                format!("`{s}` is a keyword and cannot be used as {what}"),
                None,
            )),
            other => Err(self.err_here(format!("expected {what}, found {}", other.show()), None)),
        }
    }

    fn declare(&mut self, name: &str) {
        if let Some(top) = self.scopes.last_mut() {
            top.push(name.to_string());
        }
    }
    fn in_scope(&self, name: &str) -> bool {
        self.scopes.iter().any(|s| s.iter().any(|n| n == name))
    }
    fn scope_error(&mut self, t: &Token, name: &str, assigning: bool) {
        let visible: Vec<String> = self.scopes.iter().flatten().cloned().collect();
        let hint = if self.fn_names.contains(name) || builtin_arity(name).is_some() {
            Some(format!("`{name}` is a function; call it like {name}(...)"))
        } else if let Some(s) = did_you_mean(name, visible.iter()) {
            Some(format!("did you mean `{s}`?"))
        } else if assigning {
            Some(format!("declare it first: let {name} = ...;"))
        } else {
            None
        };
        let msg = if assigning {
            format!("assignment to undeclared variable `{name}`")
        } else {
            format!("unknown variable `{name}`")
        };
        let d = self.diag_at(t, msg, hint);
        self.sem.push(d);
    }

    fn parse_program(&mut self) -> PResult<Vec<FnDef>> {
        let mut out = Vec::new();
        while !matches!(self.tok(), Tok::Eof) {
            out.push(self.parse_fn()?);
        }
        Ok(out)
    }

    fn parse_type(&mut self) -> PResult<Type> {
        if self.is_sym("[") {
            self.next();
            let inner = self.parse_type()?;
            self.expect_sym(
                "]",
                "to close the array type",
                Some("array types look like [int]"),
            )?;
            return Ok(Type::Arr(Box::new(inner)));
        }
        let t = self.token().clone();
        let name = match &t.tok {
            Tok::Ident(s) => s.clone(),
            other => {
                return Err(self.err_here(
                    format!("expected a type, found {}", other.show()),
                    Some("types are int, float, str and arrays like [int]"),
                ))
            }
        };
        self.next();
        match name.as_str() {
            "int" | "i64" | "integer" | "bool" => Ok(Type::Int),
            "float" | "f64" | "number" => Ok(Type::Float),
            "str" | "string" | "String" => Ok(Type::Str),
            other => Err(self.diag_at(
                &t,
                format!("unknown type `{other}`"),
                Some("types are int, float, str and arrays like [int]".into()),
            )),
        }
    }

    fn parse_fn(&mut self) -> PResult<FnDef> {
        let start_tok = self.token().clone();
        if !self.is_ident("fn") {
            return Err(self.err_here(
                format!(
                    "expected `fn` to start a function, found {}",
                    self.tok().show()
                ),
                Some("every top-level item is a function: fn name(args) = expression"),
            ));
        }
        self.next();
        let name_tok = self.token().clone();
        let name = self.expect_ident("a function name")?;
        if builtin_arity(&name).is_some() {
            let d = self.diag_at(
                &name_tok,
                format!("`{name}` is a builtin function and cannot be redefined"),
                Some("pick another name".into()),
            );
            self.sem.push(d);
        }
        self.expect_sym(
            "(",
            &format!("after the function name `{name}`"),
            Some("a function with no parameters is written fn name() = ..."),
        )?;
        let mut params: Vec<Param> = Vec::new();
        while !self.is_sym(")") {
            let pt = self.token().clone();
            let pname = self.expect_ident("a parameter name")?;
            if params.iter().any(|p| p.name == pname) {
                let d = self.diag_at(&pt, format!("duplicate parameter `{pname}`"), None);
                self.sem.push(d);
            }
            let (ty, annotated) = if self.is_sym(":") {
                self.next();
                (self.parse_type()?, true)
            } else {
                (Type::Int, false)
            };
            params.push(Param {
                name: pname,
                ty,
                annotated,
            });
            if self.is_sym(",") {
                self.next();
            } else if !self.is_sym(")") {
                return Err(self.err_here(
                    format!(
                        "expected `,` or `)` in the parameter list, found {}",
                        self.tok().show()
                    ),
                    None,
                ));
            }
        }
        self.next(); // ')'
        let (ret, ret_annotated) = if self.is_sym("->") {
            self.next();
            (self.parse_type()?, true)
        } else {
            (Type::Int, false)
        };
        if !self.is_sym("=") {
            let hint = if self.is_sym("{") {
                format!("put `=` before the body: fn {name}(...) = {{ ... }}")
            } else {
                "a function is written fn name(args) = expression".into()
            };
            return Err(self.err_here(
                format!(
                    "expected `=` before the body of `{name}`, found {}",
                    self.tok().show()
                ),
                Some(&hint),
            ));
        }
        self.next();
        self.scopes = vec![params.iter().map(|p| p.name.clone()).collect()];
        self.calls = Vec::new();
        self.loop_depth = 0;
        let body = self.parse_expr()?;
        if self.is_sym(";") {
            self.next();
        }
        let end = self.prev_end();
        if !matches!(self.tok(), Tok::Eof) && !self.is_ident("fn") {
            return Err(self.err_here(
                format!(
                    "unexpected {} after the body of `{name}`",
                    self.tok().show()
                ),
                Some("the body is a single expression; wrap several statements in { ... }"),
            ));
        }
        Ok(FnDef {
            name,
            params,
            ret,
            ret_annotated,
            body,
            line: start_tok.line,
            src: self.src[start_tok.start..end].to_string(),
            calls: std::mem::take(&mut self.calls),
        })
    }

    fn parse_expr(&mut self) -> PResult<Expr> {
        self.parse_or()
    }
    fn parse_binary_level(
        &mut self,
        ops: &[&str],
        next: fn(&mut Self) -> PResult<Expr>,
    ) -> PResult<Expr> {
        let mut e = next(self)?;
        loop {
            let op = match self.tok() {
                Tok::Sym(s) if ops.contains(&s.as_str()) => s.clone(),
                _ => break,
            };
            self.next();
            let r = next(self)?;
            e = Expr::Bin(op, Box::new(e), Box::new(r));
        }
        Ok(e)
    }
    fn parse_or(&mut self) -> PResult<Expr> {
        self.parse_binary_level(&["||"], Self::parse_and)
    }
    fn parse_and(&mut self) -> PResult<Expr> {
        self.parse_binary_level(&["&&"], Self::parse_eq)
    }
    fn parse_eq(&mut self) -> PResult<Expr> {
        self.parse_binary_level(&["==", "!="], Self::parse_cmp)
    }
    fn parse_cmp(&mut self) -> PResult<Expr> {
        self.parse_binary_level(&["<", "<=", ">", ">="], Self::parse_add)
    }
    fn parse_add(&mut self) -> PResult<Expr> {
        self.parse_binary_level(&["+", "-"], Self::parse_mul)
    }
    fn parse_mul(&mut self) -> PResult<Expr> {
        self.parse_binary_level(&["*", "/", "%"], Self::parse_unary)
    }
    fn parse_unary(&mut self) -> PResult<Expr> {
        if self.is_sym("-") || self.is_sym("!") {
            let op = match self.next().tok {
                Tok::Sym(s) => s,
                _ => unreachable!(),
            };
            let inner = self.parse_unary()?;
            // Fold `-literal` so `-5` is a literal (and i64::MIN can
            // be written as -9223372036854775807 - 1).
            if op == "-" {
                match inner {
                    Expr::Num(n) => return Ok(Expr::Num(n.wrapping_neg())),
                    Expr::Float(x) => return Ok(Expr::Float(-x)),
                    _ => {}
                }
            }
            return Ok(Expr::Unary(op, Box::new(inner)));
        }
        let mut e = self.parse_primary()?;
        while self.is_sym("[") {
            self.next();
            let idx = self.parse_expr()?;
            self.expect_sym("]", "to close the index", None)?;
            e = Expr::Index(Box::new(e), Box::new(idx));
        }
        Ok(e)
    }

    fn parse_primary(&mut self) -> PResult<Expr> {
        let t = self.token().clone();
        match t.tok.clone() {
            Tok::Num(n) => {
                self.next();
                Ok(Expr::Num(n))
            }
            Tok::Float(x) => {
                self.next();
                Ok(Expr::Float(x))
            }
            Tok::Str(s) => {
                self.next();
                Ok(Expr::Str(s))
            }
            Tok::Sym(s) if s == "[" => {
                self.next();
                let mut elems = Vec::new();
                while !self.is_sym("]") {
                    elems.push(self.parse_expr()?);
                    if self.is_sym(",") {
                        self.next();
                    } else if !self.is_sym("]") {
                        return Err(self.err_here(
                            format!("expected `,` or `]` in the array, found {}", self.tok().show()),
                            None,
                        ));
                    }
                }
                self.next();
                Ok(Expr::Arr(elems))
            }
            Tok::Sym(s) if s == "(" => {
                self.next();
                let e = self.parse_expr()?;
                self.expect_sym(")", "to close the parenthesis", None)?;
                Ok(e)
            }
            Tok::Sym(s) if s == "{" => self.parse_block(),
            Tok::Ident(s) => match s.as_str() {
                "if" => self.parse_if(),
                "true" => {
                    self.next();
                    Ok(Expr::Num(1))
                }
                "false" => {
                    self.next();
                    Ok(Expr::Num(0))
                }
                "let" | "while" | "for" | "loop" | "break" | "continue" => Err(self.err_here(
                    format!("`{s}` is a statement and can only be used inside a block"),
                    Some("wrap statements in braces: { let s = 0; for i in 0..n { s += i; } s }"),
                )),
                "return" => Err(self.err_here(
                    "`return` is a statement and can only be used inside a block".into(),
                    Some("a function's body is already its value (fn f(x) = x * 2); for an early exit use a block: { if x < 0 { return 0; } x * 2 }"),
                )),
                "else" => Err(self.err_here("`else` without a matching `if`".into(), None)),
                "fn" => Err(self.err_here(
                    "expected an expression, found `fn`".into(),
                    Some("the previous function's body looks unfinished"),
                )),
                _ => {
                    self.next();
                    if self.is_sym("(") {
                        self.next();
                        let mut args = Vec::new();
                        while !self.is_sym(")") {
                            args.push(self.parse_expr()?);
                            if self.is_sym(",") {
                                self.next();
                            } else if !self.is_sym(")") {
                                return Err(self.err_here(
                                    format!(
                                        "expected `,` or `)` in the call to `{s}`, found {}",
                                        self.tok().show()
                                    ),
                                    None,
                                ));
                            }
                        }
                        self.next();
                        self.calls.push(CallSite {
                            name: s.clone(),
                            argc: args.len(),
                            line: t.line,
                            col: t.col,
                            line_text: line_text(self.src, t.line),
                        });
                        Ok(Expr::Call(s, args))
                    } else {
                        if !self.in_scope(&s) {
                            self.scope_error(&t, &s, false);
                        }
                        Ok(Expr::Var(s))
                    }
                }
            },
            other => {
                let hint = match &other {
                    Tok::Sym(s) if s == "=" => Some("`=` assigns; compare with `==`"),
                    Tok::Sym(s) if s == ";" => Some("a `;` here leaves the expression empty"),
                    Tok::Eof => Some("the source ends in the middle of an expression"),
                    _ => None,
                };
                Err(self.err_here(format!("expected an expression, found {}", other.show()), hint))
            }
        }
    }

    fn parse_if(&mut self) -> PResult<Expr> {
        self.next(); // if
        let cond = self.parse_expr()?;
        if !self.is_sym("{") {
            return Err(self.err_here(
                format!(
                    "expected `{{` after the `if` condition, found {}",
                    self.tok().show()
                ),
                Some("if branches are blocks: if c { a } else { b }"),
            ));
        }
        let then_e = self.parse_block()?;
        if !self.is_ident("else") {
            return Ok(Expr::If(
                Box::new(cond),
                Box::new(then_e),
                Box::new(Expr::Num(0)),
            ));
        }
        self.next(); // else
        let else_e = if self.is_ident("if") {
            self.parse_if()?
        } else if self.is_sym("{") {
            self.parse_block()?
        } else {
            return Err(self.err_here(
                format!(
                    "expected `{{` or `if` after `else`, found {}",
                    self.tok().show()
                ),
                Some("if c { a } else { b }"),
            ));
        };
        Ok(Expr::If(Box::new(cond), Box::new(then_e), Box::new(else_e)))
    }

    /// `;` ends a statement; it may be left out right before `}`.
    fn end_stmt(&mut self, what: &str) -> PResult<()> {
        if self.is_sym(";") {
            self.next();
            Ok(())
        } else if self.is_sym("}") {
            Ok(())
        } else {
            Err(self.err_here(
                format!("expected `;` after {what}, found {}", self.tok().show()),
                Some("statements in a block are separated by `;`"),
            ))
        }
    }

    /// The `{ ... }` body of a loop; `break` and `continue` are
    /// allowed inside it.
    fn parse_loop_body(&mut self, after: &str, hint: &str) -> PResult<Expr> {
        if !self.is_sym("{") {
            return Err(self.err_here(
                format!("expected `{{` after {after}, found {}", self.tok().show()),
                Some(hint),
            ));
        }
        self.loop_depth += 1;
        let body = self.parse_block();
        self.loop_depth -= 1;
        let body = body?;
        if self.is_sym(";") {
            self.next();
        }
        Ok(body)
    }

    /// `for v in lo..hi { }`, `for v in lo..=hi { }`, `for x in xs { }`.
    fn parse_for(&mut self) -> PResult<Stmt> {
        self.next(); // for
        let var = self.expect_ident("a loop variable after `for`")?;
        if !self.is_ident("in") {
            return Err(self.err_here(
                format!(
                    "expected `in` after `for {var}`, found {}",
                    self.tok().show()
                ),
                Some("for i in 0..n { ... } or for x in xs { ... }"),
            ));
        }
        self.next(); // in
        let first = self.parse_expr()?;
        let range = if self.is_sym("..") || self.is_sym("..=") {
            let inclusive = self.is_sym("..=");
            self.next();
            Some((self.parse_expr()?, inclusive))
        } else {
            None
        };
        self.scopes.push(vec![var.clone()]);
        let body = self.parse_loop_body(
            "the `for` range",
            "for i in 0..n { ... } (0 to n-1) or for x in xs { ... }",
        );
        self.scopes.pop();
        let body = Box::new(body?);
        Ok(match range {
            Some((last, inclusive)) => Stmt::ForRange(var, first, last, inclusive, body),
            None => Stmt::ForEach(var, first, body),
        })
    }

    fn parse_block(&mut self) -> PResult<Expr> {
        let open = self.next(); // '{'
        self.scopes.push(Vec::new());
        let mut stmts = Vec::new();
        let mut tail = Expr::Num(0);
        loop {
            if self.is_sym("}") {
                self.next();
                break;
            }
            if matches!(self.tok(), Tok::Eof) {
                return Err(self.diag_at(
                    &open,
                    "this `{` is never closed".into(),
                    Some("add a matching `}`".into()),
                ));
            }
            if self.is_ident("let") {
                self.next();
                if self.is_ident("mut") {
                    self.next();
                }
                let name = self.expect_ident("a variable name after `let`")?;
                if self.is_sym(":") {
                    // Accept and ignore a type on let: `let x: int = 0;`
                    self.next();
                    self.parse_type()?;
                }
                self.expect_sym("=", &format!("after `let {name}`"), None)?;
                let e = self.parse_expr()?;
                self.declare(&name);
                self.end_stmt(&format!("`let {name} = ...`"))?;
                stmts.push(Stmt::Let(name, e));
                continue;
            }
            if self.is_ident("while") {
                self.next();
                // `break` in a while condition is not allowed (as in
                // Rust), even inside an outer loop.
                let outer = std::mem::replace(&mut self.loop_depth, 0);
                let cond = self.parse_expr();
                self.loop_depth = outer;
                let cond = cond?;
                let body = self.parse_loop_body("the `while` condition", "while c { ... }")?;
                stmts.push(Stmt::While(cond, Box::new(body)));
                continue;
            }
            if self.is_ident("loop") {
                self.next();
                let body = self.parse_loop_body("`loop`", "loop { ... if done { break; } }")?;
                stmts.push(Stmt::While(Expr::Num(1), Box::new(body)));
                continue;
            }
            if self.is_ident("for") {
                stmts.push(self.parse_for()?);
                continue;
            }
            if self.is_ident("break") || self.is_ident("continue") {
                let t = self.next();
                let word = if matches!(&t.tok, Tok::Ident(w) if w == "break") {
                    "break"
                } else {
                    "continue"
                };
                if self.loop_depth == 0 {
                    let d = self.diag_at(
                        &t,
                        format!("`{word}` outside a loop"),
                        Some("`break` and `continue` work inside while, for and loop bodies; to leave a function early use `return`".into()),
                    );
                    self.sem.push(d);
                }
                if !self.is_sym(";") && !self.is_sym("}") {
                    return Err(self.err_here(
                        format!("expected `;` after `{word}`, found {}", self.tok().show()),
                        Some("`break` takes no value here; set a variable before breaking"),
                    ));
                }
                self.end_stmt(&format!("`{word}`"))?;
                stmts.push(if word == "break" {
                    Stmt::Break
                } else {
                    Stmt::Continue
                });
                continue;
            }
            if self.is_ident("return") {
                self.next();
                let e = if self.is_sym(";") || self.is_sym("}") {
                    Expr::Num(0)
                } else {
                    self.parse_expr()?
                };
                self.end_stmt("the `return` value")?;
                stmts.push(Stmt::Return(e));
                continue;
            }
            if let Tok::Ident(name) = self.tok().clone() {
                let assign_op = match self.tok2() {
                    Tok::Sym(s) if s == "=" || COMPOUND_OPS.contains(&s.as_str()) => {
                        Some(s.clone())
                    }
                    _ => None,
                };
                if let Some(op) = assign_op.filter(|_| !KEYWORDS.contains(&name.as_str())) {
                    let t = self.next();
                    self.next(); // = or op=
                    if !self.in_scope(&name) {
                        self.scope_error(&t, &name, true);
                    }
                    let e = self.parse_expr()?;
                    self.end_stmt(&format!("the assignment to `{name}`"))?;
                    let e = if op == "=" {
                        e
                    } else {
                        Expr::Bin(
                            op[..1].to_string(),
                            Box::new(Expr::Var(name.clone())),
                            Box::new(e),
                        )
                    };
                    stmts.push(Stmt::Assign(name, e));
                    continue;
                }
                let incr = match (self.tok2(), self.tok_at(2)) {
                    (Tok::Sym(a), Tok::Sym(b)) if a == b && (a == "+" || a == "-") => {
                        Some(a.clone())
                    }
                    _ => None,
                };
                if let Some(op) = incr {
                    self.next();
                    return Err(self.err_here(
                        format!("there is no `{op}{op}` operator"),
                        Some(&format!("write {name} {op}= 1;")),
                    ));
                }
            }
            let start = self.token().clone();
            let e = self.parse_expr()?;
            let compound = match self.tok() {
                Tok::Sym(s) if COMPOUND_OPS.contains(&s.as_str()) => Some(s.clone()),
                _ => None,
            };
            if self.is_sym("=") || compound.is_some() {
                let eq = self.next();
                match e {
                    Expr::Index(base, idx) if matches!(*base, Expr::Var(_)) => {
                        let Expr::Var(name) = *base else { unreachable!() };
                        let v = self.parse_expr()?;
                        self.end_stmt(&format!("the assignment to `{name}[...]`"))?;
                        let v = match compound {
                            None => v,
                            Some(op) => Expr::Bin(
                                op[..1].to_string(),
                                Box::new(Expr::Index(
                                    Box::new(Expr::Var(name.clone())),
                                    idx.clone(),
                                )),
                                Box::new(v),
                            ),
                        };
                        stmts.push(Stmt::SetIndex(name, *idx, v));
                        continue;
                    }
                    Expr::Index(..) => {
                        return Err(self.diag_at(
                            &start,
                            "only one level of indexing can be assigned (`xs[i] = v`)".into(),
                            Some("copy the inner array out, change it, put it back: let row = m[i]; row[j] = v; m[i] = row;".into()),
                        ))
                    }
                    _ => {
                        return Err(self.diag_at(
                            &eq,
                            "the left side of `=` must be a variable or `xs[i]`".into(),
                            Some("use `==` to compare".into()),
                        ))
                    }
                }
            }
            if self.is_sym(";") {
                self.next();
                stmts.push(Stmt::Expr(e));
                continue;
            }
            if self.is_sym("}") {
                self.next();
                tail = e;
                break;
            }
            // An `if` or block used as a statement needs no `;`
            // (as in the iterative is_prime).
            if matches!(e, Expr::If(..) | Expr::Block(..)) {
                stmts.push(Stmt::Expr(e));
                continue;
            }
            return Err(self.err_here(
                format!(
                    "expected `;` or `}}` after the expression, found {}",
                    self.tok().show()
                ),
                Some("statements in a block are separated by `;`"),
            ));
        }
        self.scopes.pop();
        Ok(Expr::Block(stmts, Box::new(tail)))
    }
}

/// Parse function definitions: syntax plus scope checks (unknown or
/// undeclared variables, duplicate names). Calls are checked against
/// a whole program by [`check_program`], because a session can call
/// functions defined earlier.
pub fn parse_defs(src: &str) -> Result<Vec<FnDef>, Vec<Diagnostic>> {
    let toks = lex(src).map_err(|d| vec![d])?;
    let mut fn_names = HashSet::new();
    for w in toks.windows(2) {
        if let (Tok::Ident(a), Tok::Ident(b)) = (&w[0].tok, &w[1].tok) {
            if a == "fn" {
                fn_names.insert(b.clone());
            }
        }
    }
    let mut p = Parser {
        src,
        toks,
        pos: 0,
        scopes: Vec::new(),
        sem: Vec::new(),
        calls: Vec::new(),
        fn_names,
        loop_depth: 0,
    };
    let defs = p.parse_program().map_err(|d| vec![d])?;
    let mut diags = p.sem;
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for d in &defs {
        if let Some(first) = seen.get(d.name.as_str()) {
            diags.push(Diagnostic {
                message: format!(
                    "function `{}` is defined twice (first on line {first})",
                    d.name
                ),
                line: d.line,
                col: 1,
                len: 2,
                line_text: line_text(src, d.line),
                hint: Some("remove or rename one of them".into()),
            });
        } else {
            seen.insert(&d.name, d.line);
        }
    }
    if diags.is_empty() {
        Ok(defs)
    } else {
        Err(diags)
    }
}

/// Check every call in the program: the callee exists and gets the
/// right number of arguments.
pub fn check_program(prog: &Program) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    let names: Vec<String> = prog
        .names()
        .into_iter()
        .chain(BUILTINS.iter().map(|(n, _)| n.to_string()))
        .collect();
    for fname in prog.names() {
        let def = &prog.funcs[&fname];
        for c in &def.calls {
            let want = builtin_arity(&c.name).or_else(|| prog.get(&c.name).map(|d| d.arity()));
            let (message, hint) = match want {
                None if c.name == "range" => (
                    "unknown function `range`".to_string(),
                    Some("loop over a range directly: for i in 0..n { ... } (0 to n-1), or 0..=n to include n".into()),
                ),
                None => (
                    format!("unknown function `{}`", c.name),
                    did_you_mean(&c.name, names.iter())
                        .map(|s| format!("did you mean `{s}`?"))
                        .or_else(|| {
                            Some(format!(
                                "define it with fn {}(...) = ..., or use a builtin: {}",
                                c.name,
                                BUILTINS.iter().map(|b| b.0).collect::<Vec<_>>().join(", ")
                            ))
                        }),
                ),
                Some(n) if n != c.argc => {
                    let sig = prog
                        .get(&c.name)
                        .map(|d| d.signature())
                        .unwrap_or_else(|| format!("{}(x)", c.name));
                    (
                        format!(
                            "`{}` takes {n} argument{} but is called with {}",
                            c.name,
                            if n == 1 { "" } else { "s" },
                            c.argc
                        ),
                        Some(format!("its signature is {sig}")),
                    )
                }
                _ => continue,
            };
            diags.push(Diagnostic {
                message: format!("{message} (in `{fname}`)"),
                line: c.line,
                col: c.col,
                len: c.name.len(),
                line_text: c.line_text.clone(),
                hint,
            });
        }
    }
    diags
}

/// Parse and fully check a standalone program.
pub fn parse_program_diag(src: &str) -> Result<Program, Vec<Diagnostic>> {
    let defs = parse_defs(src)?;
    let mut prog = Program::default();
    for d in defs {
        prog.funcs.insert(d.name.clone(), d);
    }
    let diags = check_program(&prog);
    if diags.is_empty() {
        Ok(prog)
    } else {
        Err(diags)
    }
}

pub fn parse_program(src: &str) -> Result<Program, String> {
    parse_program_diag(src).map_err(|d| render_diagnostics(&d))
}

/// Run `f` on a thread with a 256 MiB stack. Recursive ForgeLang
/// evaluation uses several Rust frames per ForgeLang call, so deep
/// (but within-limit) recursion needs more than the 2-8 MiB of a
/// normal thread. The stack is reserved, not committed: only the
/// pages actually used cost memory.
pub fn run_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let h = std::thread::Builder::new()
        .stack_size(256 * 1024 * 1024)
        .spawn(f)
        .expect("spawn big-stack thread");
    h.join().expect("big-stack thread panicked")
}

// ---------------------------------------------------------------- Interpreter

pub struct Interp<'a> {
    pub program: &'a Program,
    pub profiler: Profiler,
    pub limits: Limits,
    pub depth: u64,
    /// Steps used by the current top-level call.
    pub steps: u64,
    start: Instant,
    /// Optimized functions to dispatch nested calls to. Top-level
    /// calls are dispatched by the caller (see `ForgeApp`).
    pub native: Option<Arc<Registry>>,
    pub native_calls: u64,
}

type Env = Vec<HashMap<String, Value>>;

pub fn frame_label(name: &str, args: &[Value]) -> String {
    let parts: Vec<String> = args
        .iter()
        .map(|a| {
            let mut s = literal(a);
            if s.len() > 40 {
                let cut = (0..=37).rev().find(|i| s.is_char_boundary(*i)).unwrap_or(0);
                s.truncate(cut);
                s.push_str("...");
            }
            s
        })
        .collect();
    format!("{name}({})", parts.join(", "))
}

impl<'a> Interp<'a> {
    pub fn new(program: &'a Program) -> Self {
        Self::with_limits(program, Limits::default())
    }

    pub fn with_limits(program: &'a Program, limits: Limits) -> Self {
        Self {
            program,
            profiler: Profiler::new(),
            limits,
            depth: 0,
            steps: 0,
            start: Instant::now(),
            native: None,
            native_calls: 0,
        }
    }

    /// Legacy i64 entry point, used by the unit tests.
    #[cfg(test)]
    pub fn call(&mut self, name: &str, args: &[i64]) -> Result<i64, String> {
        let vals: Vec<Value> = args.iter().map(|a| Value::Int(*a)).collect();
        self.call_value(name, &vals)?.as_int()
    }

    pub fn call_value(&mut self, name: &str, args: &[Value]) -> Result<Value, String> {
        self.call_checked(name, args).map_err(|e| e.to_string())
    }

    fn step(&mut self) -> Result<(), EvalError> {
        self.steps += 1;
        if self.steps > self.limits.max_steps {
            return Err(EvalError::new(
                ErrKind::StepLimit,
                format!(
                    "step limit exceeded: more than {} steps (function calls + loop iterations)",
                    self.limits.max_steps
                ),
            ));
        }
        if self.steps & 1023 == 0
            && self.limits.timeout_ms > 0
            && self.start.elapsed() > Duration::from_millis(self.limits.timeout_ms)
        {
            return Err(EvalError::new(
                ErrKind::Timeout,
                format!("time limit exceeded ({} ms)", self.limits.timeout_ms),
            ));
        }
        Ok(())
    }

    /// Call a function. A call at depth 0 starts a fresh budget.
    pub fn call_checked(&mut self, name: &str, args: &[Value]) -> Result<Value, EvalError> {
        if self.depth == 0 {
            self.steps = 0;
            self.start = Instant::now();
        }
        let program = self.program;
        let def = program
            .get(name)
            .ok_or_else(|| EvalError::runtime(format!("unknown function `{name}`")))?;
        if def.params.len() != args.len() {
            return Err(EvalError::type_err(format!(
                "`{name}` takes {} argument{}, got {} (signature: {})",
                def.params.len(),
                if def.params.len() == 1 { "" } else { "s" },
                args.len(),
                def.signature()
            )));
        }
        let mut vals = Vec::with_capacity(args.len());
        for (p, a) in def.params.iter().zip(args) {
            if p.annotated {
                vals.push(coerce(&p.ty, a).map_err(|m| {
                    EvalError::type_err(format!("argument `{}` of `{name}`: {m}", p.name))
                })?);
            } else {
                vals.push(a.clone());
            }
        }
        if self.depth > 0 {
            if let Some(reg) = self.native.clone() {
                let budget = crate::optimizer::NativeBudget {
                    steps: self.steps,
                    depth: self.depth,
                    limits: self.limits,
                    elapsed: self.start.elapsed(),
                };
                if let Some(r) = reg.call_budgeted(name, &vals, budget) {
                    self.native_calls += 1;
                    return match r {
                        Ok((v, steps)) => {
                            self.steps = steps;
                            Ok(v)
                        }
                        Err(mut e) => {
                            e.trace.push(frame_label(name, &vals));
                            Err(e)
                        }
                    };
                }
            }
        }
        let r = self.enter(def, &vals);
        r.map_err(|mut e| {
            if e.trace.len() < 8 {
                e.trace.push(frame_label(name, &vals));
            }
            e
        })
    }

    fn enter(&mut self, def: &FnDef, vals: &[Value]) -> Result<Value, EvalError> {
        self.step()?;
        if self.depth >= self.limits.max_depth {
            return Err(EvalError::new(
                ErrKind::DepthLimit,
                format!("recursion depth exceeded (limit {})", self.limits.max_depth),
            ));
        }
        let start = Instant::now();
        self.depth += 1;
        let mut env: Env = vec![HashMap::new()];
        for (p, v) in def.params.iter().zip(vals) {
            env[0].insert(p.name.clone(), v.clone());
        }
        let r = match self.eval(&def.body, &mut env) {
            Err(EvalError { flow: Some(f), .. }) => match *f {
                Flow::Return(v) => Ok(v),
                // The parser only allows break/continue inside loops.
                _ => Err(EvalError::runtime("`break` or `continue` outside a loop")),
            },
            other => other,
        };
        self.depth -= 1;
        self.profiler.record(&def.name, start.elapsed());
        let v = r?;
        if def.ret_annotated {
            coerce(&def.ret, &v).map_err(|m| {
                EvalError::type_err(format!(
                    "`{}` is declared to return {} but returned {} ({m})",
                    def.name,
                    def.ret.name(),
                    describe(&v)
                ))
            })
        } else {
            Ok(v)
        }
    }

    fn lookup(env: &Env, name: &str) -> Result<Value, EvalError> {
        for scope in env.iter().rev() {
            if let Some(v) = scope.get(name) {
                return Ok(v.clone());
            }
        }
        Err(EvalError::runtime(format!("unknown variable `{name}`")))
    }

    fn lookup_ref<'e>(env: &'e Env, name: &str) -> Result<&'e Value, EvalError> {
        env.iter()
            .rev()
            .find_map(|s| s.get(name))
            .ok_or_else(|| EvalError::runtime(format!("unknown variable `{name}`")))
    }

    fn lookup_mut<'e>(env: &'e mut Env, name: &str) -> Option<&'e mut Value> {
        env.iter_mut().rev().find_map(|s| s.get_mut(name))
    }

    fn assign(env: &mut Env, name: &str, v: Value) {
        if let Some(slot) = Self::lookup_mut(env, name) {
            *slot = v;
        } else if let Some(top) = env.last_mut() {
            top.insert(name.to_string(), v);
        }
    }

    fn check_str_len(&self, n: usize) -> Result<(), EvalError> {
        if n > self.limits.max_str_bytes {
            return Err(EvalError::new(
                ErrKind::SizeLimit,
                format!(
                    "string too long: {n} bytes (limit {})",
                    self.limits.max_str_bytes
                ),
            ));
        }
        Ok(())
    }

    fn check_arr_len(&self, n: usize) -> Result<(), EvalError> {
        if n > self.limits.max_array_len {
            return Err(EvalError::new(
                ErrKind::SizeLimit,
                format!(
                    "array too long: {n} elements (limit {})",
                    self.limits.max_array_len
                ),
            ));
        }
        Ok(())
    }

    fn eval_builtin(
        &mut self,
        name: &str,
        args: &[Expr],
        env: &mut Env,
    ) -> Result<Option<Value>, EvalError> {
        let Some(arity) = builtin_arity(name) else {
            return Ok(None);
        };
        if args.len() != arity {
            return Err(EvalError::type_err(format!(
                "`{name}` takes {arity} argument{}, got {}",
                if arity == 1 { "" } else { "s" },
                args.len()
            )));
        }
        // Variables are borrowed, not copied: `code(s, i)` or `len(xs)`
        // in a loop must not copy the whole string or array each time.
        let mut owned = Vec::with_capacity(arity);
        for a in args {
            owned.push(match a {
                Expr::Var(_) => None,
                _ => Some(self.eval(a, env)?),
            });
        }
        let mut vals: Vec<&Value> = Vec::with_capacity(arity);
        for (a, o) in args.iter().zip(&owned) {
            vals.push(match (a, o) {
                (_, Some(v)) => v,
                (Expr::Var(n), None) => Self::lookup_ref(env, n)?,
                _ => unreachable!(),
            });
        }
        let bad = |what: &str, v: &Value| {
            EvalError::type_err(format!("`{name}` expects {what}, got {}", describe(v)))
        };
        let v =
            match (name, vals.as_slice()) {
                ("len", [Value::Str(s)]) => Value::Int(s.len() as i64),
                ("len", [Value::Arr(a)]) => Value::Int(a.len() as i64),
                ("len", [v]) => return Err(bad("a str or an array", v)),
                ("sum_arr", [Value::Arr(a)]) => {
                    let mut is_float = false;
                    let mut sum_f = 0.0f64;
                    let mut sum_i = 0i64;
                    for el in a {
                        match el {
                            Value::Int(n) => {
                                sum_i = sum_i.wrapping_add(*n);
                                sum_f += *n as f64;
                            }
                            Value::Float(x) => {
                                is_float = true;
                                sum_f += *x;
                            }
                            other => return Err(bad("an array of numbers", other)),
                        }
                    }
                    if is_float {
                        Value::Float(sum_f)
                    } else {
                        Value::Int(sum_i)
                    }
                }
                ("sum_arr", [v]) | ("mean_arr", [v]) if !matches!(v, Value::Arr(_)) => {
                    return Err(bad("an array", v))
                }
                ("mean_arr", [Value::Arr(a)]) => {
                    if a.is_empty() {
                        return Err(EvalError::runtime("mean_arr of an empty array"));
                    }
                    let mut sum = 0.0f64;
                    for el in a {
                        sum += el.as_float()?;
                    }
                    Value::Float(sum / a.len() as f64)
                }
                ("abs", [Value::Int(n)]) => Value::Int(n.wrapping_abs()),
                ("abs", [Value::Float(x)]) => Value::Float(x.abs()),
                ("abs", [v]) => return Err(bad("a number", v)),
                ("min" | "max", [Value::Int(a), Value::Int(b)]) => {
                    let pick_a = if name == "min" { a < b } else { a > b };
                    Value::Int(if pick_a { *a } else { *b })
                }
                ("min" | "max", [a, b])
                    if matches!(a, Value::Int(_) | Value::Float(_))
                        && matches!(b, Value::Int(_) | Value::Float(_)) =>
                {
                    let (x, y) = (a.as_float()?, b.as_float()?);
                    let pick_a = if name == "min" { x < y } else { x > y };
                    Value::Float(if pick_a { x } else { y })
                }
                ("min" | "max", [a, b]) => {
                    let v = if matches!(a, Value::Int(_) | Value::Float(_)) {
                        b
                    } else {
                        a
                    };
                    return Err(bad("two numbers", v));
                }
                ("push", [Value::Arr(a), x]) => {
                    self.check_arr_len(a.len() + 1)?;
                    let mut out = a.clone();
                    out.push((*x).clone());
                    Value::Arr(out)
                }
                ("push", [v, _]) => return Err(bad("an array as its first argument", v)),
                ("int", [Value::Int(n)]) => Value::Int(*n),
                ("int", [Value::Float(x)]) => Value::Int(*x as i64),
                ("int", [Value::Str(s)]) => Value::Int(s.parse::<i64>().map_err(|_| {
                    EvalError::runtime(format!("int(): cannot parse {s:?} as an int"))
                })?),
                ("float", [Value::Int(n)]) => Value::Float(*n as f64),
                ("float", [Value::Float(x)]) => Value::Float(*x),
                ("float", [Value::Str(s)]) => Value::Float(s.parse::<f64>().map_err(|_| {
                    EvalError::runtime(format!("float(): cannot parse {s:?} as a float"))
                })?),
                ("int" | "float", [v]) => return Err(bad("a number or a str", v)),
                ("str", [Value::Int(n)]) => Value::Str(n.to_string()),
                ("str", [Value::Float(x)]) => Value::Str(format!("{x:?}")),
                ("str", [Value::Str(s)]) => Value::Str(s.clone()),
                ("str", [v]) => return Err(bad("a number or a str", v)),
                ("code", [Value::Str(s), Value::Int(i)]) => {
                    Value::Int(str_code(s, *i).map_err(EvalError::runtime)?)
                }
                ("code", [a, b]) => {
                    return Err(bad(
                        "a str and an int index",
                        if matches!(a, Value::Str(_)) { b } else { a },
                    ))
                }
                ("chr", [Value::Int(n)]) => Value::Str(str_chr(*n).map_err(EvalError::runtime)?),
                ("chr", [v]) => return Err(bad("an int code point", v)),
                ("substr", [Value::Str(s), Value::Int(a), Value::Int(n)]) => {
                    Value::Str(str_substr(s, *a, *n).map_err(EvalError::runtime)?)
                }
                ("substr", [a, b, c]) => {
                    let v = if !matches!(a, Value::Str(_)) {
                        a
                    } else if !matches!(b, Value::Int(_)) {
                        b
                    } else {
                        c
                    };
                    return Err(bad("(str, int start, int count)", v));
                }
                ("find", [Value::Str(s), Value::Str(sub)]) => Value::Int(str_find(s, sub)),
                ("find", [a, b]) => {
                    return Err(bad(
                        "two strs",
                        if matches!(a, Value::Str(_)) { b } else { a },
                    ))
                }
                _ => return Err(EvalError::runtime(format!("bad call to builtin `{name}`"))),
            };
        Ok(Some(v))
    }

    pub fn eval(&mut self, e: &Expr, env: &mut Env) -> Result<Value, EvalError> {
        match e {
            Expr::Num(n) => Ok(Value::Int(*n)),
            Expr::Float(x) => Ok(Value::Float(*x)),
            Expr::Str(s) => Ok(Value::Str(s.clone())),
            Expr::Arr(elems) => {
                let mut out = Vec::with_capacity(elems.len());
                let mut weight = 0usize;
                for el in elems {
                    let v = self.eval(el, env)?;
                    if let Value::Arr(inner) = &v {
                        weight += inner.len();
                        self.check_arr_len(weight)?;
                    }
                    out.push(v);
                }
                Ok(Value::Arr(out))
            }
            Expr::Var(name) => Self::lookup(env, name),
            Expr::Index(base, idx) => {
                let i = self.eval(idx, env)?;
                // Borrow a variable base instead of copying it.
                let owned;
                let b: &Value = match &**base {
                    Expr::Var(n) => Self::lookup_ref(env, n)?,
                    _ => {
                        owned = self.eval(base, env)?;
                        &owned
                    }
                };
                let Value::Int(i) = i else {
                    return Err(EvalError::type_err(format!(
                        "array index must be an int, got {}",
                        describe(&i)
                    )));
                };
                match b {
                    Value::Arr(a) => {
                        if i < 0 || i as usize >= a.len() {
                            Err(EvalError::runtime(format!(
                                "array index {i} out of bounds (len {})",
                                a.len()
                            )))
                        } else {
                            Ok(a[i as usize].clone())
                        }
                    }
                    other => Err(EvalError::type_err(format!(
                        "cannot index {}: only arrays can be indexed",
                        describe(other)
                    ))),
                }
            }
            Expr::Call(name, args) => {
                if let Some(v) = self.eval_builtin(name, args, env)? {
                    return Ok(v);
                }
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.eval(a, env)?);
                }
                self.call_checked(name, &vals)
            }
            Expr::Unary(op, x) => {
                let v = self.eval(x, env)?;
                match op.as_str() {
                    "-" => match v {
                        Value::Int(n) => Ok(Value::Int(n.wrapping_neg())),
                        Value::Float(x) => Ok(Value::Float(-x)),
                        other => Err(EvalError::type_err(format!(
                            "cannot negate {}",
                            describe(&other)
                        ))),
                    },
                    "!" => Ok(Value::Int(if v.truthy() { 0 } else { 1 })),
                    _ => Err(EvalError::runtime(format!("unknown unary operator {op}"))),
                }
            }
            Expr::Bin(op, l, r) => {
                if op == "&&" {
                    let lv = self.eval(l, env)?;
                    if !lv.truthy() {
                        return Ok(Value::Int(0));
                    }
                    let rv = self.eval(r, env)?;
                    return Ok(Value::Int(rv.truthy() as i64));
                }
                if op == "||" {
                    let lv = self.eval(l, env)?;
                    if lv.truthy() {
                        return Ok(Value::Int(1));
                    }
                    let rv = self.eval(r, env)?;
                    return Ok(Value::Int(rv.truthy() as i64));
                }
                // Borrow variable operands (`s == t`, `xs[i] < x`).
                let lo = match &**l {
                    Expr::Var(_) => None,
                    _ => Some(self.eval(l, env)?),
                };
                let ro = match &**r {
                    Expr::Var(_) => None,
                    _ => Some(self.eval(r, env)?),
                };
                let lv = match (&lo, &**l) {
                    (Some(v), _) => v,
                    (None, Expr::Var(n)) => Self::lookup_ref(env, n)?,
                    _ => unreachable!(),
                };
                let rv = match (&ro, &**r) {
                    (Some(v), _) => v,
                    (None, Expr::Var(n)) => Self::lookup_ref(env, n)?,
                    _ => unreachable!(),
                };
                self.binary(op, lv, rv)
            }
            Expr::If(c, t, f) => {
                let cv = self.eval(c, env)?;
                if cv.truthy() {
                    self.eval(t, env)
                } else {
                    self.eval(f, env)
                }
            }
            Expr::Block(stmts, tail) => {
                env.push(HashMap::new());
                let r = self.eval_block(stmts, tail, env);
                env.pop();
                r
            }
        }
    }

    /// Run one iteration of a loop body, with the loop variable (if
    /// any) in its own scope. Ok(false) means `break`.
    fn loop_body(
        &mut self,
        body: &Expr,
        env: &mut Env,
        var: Option<(&String, Value)>,
    ) -> Result<bool, EvalError> {
        let pushed = if let Some((name, v)) = var {
            env.push(HashMap::from([(name.clone(), v)]));
            true
        } else {
            false
        };
        let r = self.eval(body, env);
        if pushed {
            env.pop();
        }
        match r {
            Ok(_) => Ok(true),
            Err(e) => match e.flow.as_deref() {
                Some(Flow::Break) => Ok(false),
                Some(Flow::Continue) => Ok(true),
                _ => Err(e),
            },
        }
    }

    fn eval_block(
        &mut self,
        stmts: &[Stmt],
        tail: &Expr,
        env: &mut Env,
    ) -> Result<Value, EvalError> {
        for s in stmts {
            match s {
                Stmt::Let(name, e) => {
                    let v = self.eval(e, env)?;
                    if let Some(top) = env.last_mut() {
                        top.insert(name.clone(), v);
                    }
                }
                Stmt::Assign(name, e) => {
                    // `a = push(a, x)` appends in place instead of
                    // copying the array (same result, linear time).
                    if let Expr::Call(f, args) = e {
                        if f == "push" && args.len() == 2 && args[0] == Expr::Var(name.clone()) {
                            let x = self.eval(&args[1], env)?;
                            let limit = self.limits.max_array_len;
                            if let Some(Value::Arr(a)) = Self::lookup_mut(env, name) {
                                if a.len() + 1 > limit {
                                    return Err(EvalError::new(
                                        ErrKind::SizeLimit,
                                        format!(
                                            "array too long: {} elements (limit {limit})",
                                            a.len() + 1
                                        ),
                                    ));
                                }
                                a.push(x);
                                continue;
                            }
                            let cur = Self::lookup(env, name)?;
                            return Err(EvalError::type_err(format!(
                                "`push` expects an array as its first argument, got {}",
                                describe(&cur)
                            )));
                        }
                    }
                    // `s = s + t` appends in place (linear, not quadratic,
                    // when a loop builds a string).
                    if let Expr::Bin(op, l, r) = e {
                        if op == "+" && **l == Expr::Var(name.clone()) {
                            let rv = self.eval(r, env)?;
                            let max = self.limits.max_str_bytes;
                            if let (Some(Value::Str(cur)), Value::Str(add)) =
                                (Self::lookup_mut(env, name), &rv)
                            {
                                if cur.len() + add.len() > max {
                                    return Err(EvalError::new(
                                        ErrKind::SizeLimit,
                                        format!(
                                            "string too long: {} bytes (limit {max})",
                                            cur.len() + add.len()
                                        ),
                                    ));
                                }
                                cur.push_str(add);
                                continue;
                            }
                            let lv = Self::lookup_ref(env, name)?;
                            let v = self.binary(op, lv, &rv)?;
                            Self::assign(env, name, v);
                            continue;
                        }
                    }
                    let v = self.eval(e, env)?;
                    Self::assign(env, name, v);
                }
                Stmt::SetIndex(name, idx, e) => {
                    let i = self.eval(idx, env)?;
                    let v = self.eval(e, env)?;
                    let Value::Int(i) = i else {
                        return Err(EvalError::type_err(format!(
                            "array index must be an int, got {}",
                            describe(&i)
                        )));
                    };
                    match Self::lookup_mut(env, name) {
                        Some(Value::Arr(a)) => {
                            if i < 0 || i as usize >= a.len() {
                                return Err(EvalError::runtime(format!(
                                    "array index {i} out of bounds (len {})",
                                    a.len()
                                )));
                            }
                            let slot = &mut a[i as usize];
                            // Keep a [float] array all floats (compiled code
                            // converts the same way).
                            *slot = match (&*slot, v) {
                                (Value::Float(_), Value::Int(n)) => Value::Float(n as f64),
                                (_, v) => v,
                            };
                        }
                        Some(other) => {
                            return Err(EvalError::type_err(format!(
                                "cannot assign to `{name}[{i}]`: `{name}` is {}, only arrays can be changed by index",
                                describe(other)
                            )))
                        }
                        None => return Err(EvalError::runtime(format!("unknown variable `{name}`"))),
                    }
                }
                Stmt::While(cond, body) => loop {
                    let cv = self.eval(cond, env)?;
                    if !cv.truthy() {
                        break;
                    }
                    self.step()?;
                    if !self.loop_body(body, env, None)? {
                        break;
                    }
                },
                Stmt::ForRange(var, lo, hi, inclusive, body) => {
                    let lo = self.eval(lo, env)?;
                    let hi = self.eval(hi, env)?;
                    let (Value::Int(mut i), Value::Int(hi)) = (&lo, &hi) else {
                        let bad = if matches!(lo, Value::Int(_)) {
                            &hi
                        } else {
                            &lo
                        };
                        return Err(EvalError::type_err(format!(
                            "range bounds must be ints, got {}",
                            describe(bad)
                        )));
                    };
                    let hi = *hi;
                    loop {
                        if i > hi || (i == hi && !inclusive) {
                            break;
                        }
                        self.step()?;
                        if !self.loop_body(body, env, Some((var, Value::Int(i))))? {
                            break;
                        }
                        if i == hi {
                            break; // inclusive end, and no overflow at i64::MAX
                        }
                        i += 1;
                    }
                }
                Stmt::ForEach(var, xs, body) => {
                    let items = match self.eval(xs, env)? {
                        Value::Arr(items) => items,
                        // A string yields its bytes, as ints (like code()).
                        Value::Str(s) => s.bytes().map(|b| Value::Int(b as i64)).collect(),
                        other => {
                            return Err(EvalError::type_err(format!(
                                "cannot loop over {}: `for x in ...` takes an array or a str",
                                describe(&other)
                            )))
                        }
                    };
                    for item in items {
                        self.step()?;
                        if !self.loop_body(body, env, Some((var, item)))? {
                            break;
                        }
                    }
                }
                Stmt::Break => return Err(EvalError::flow(Flow::Break)),
                Stmt::Continue => return Err(EvalError::flow(Flow::Continue)),
                Stmt::Return(e) => {
                    let v = self.eval(e, env)?;
                    return Err(EvalError::flow(Flow::Return(v)));
                }
                Stmt::Expr(e) => {
                    self.eval(e, env)?;
                }
            }
        }
        self.eval(tail, env)
    }

    fn binary(&self, op: &str, lv: &Value, rv: &Value) -> Result<Value, EvalError> {
        let mismatch = |lv: &Value, rv: &Value| {
            EvalError::type_err(format!(
                "cannot apply `{op}` to {} and {}",
                describe(lv),
                describe(rv)
            ))
        };
        if op == "==" || op == "!=" {
            let comparable = matches!(
                (lv, rv),
                (
                    Value::Int(_) | Value::Float(_),
                    Value::Int(_) | Value::Float(_)
                ) | (Value::Str(_), Value::Str(_))
                    | (Value::Arr(_), Value::Arr(_))
            );
            if !comparable {
                // A str is never equal to a number; saying so beats a
                // silent `false` (e.g. substr(s, i, 1) == 'a').
                return Err(EvalError::type_err(format!(
                    "cannot compare {} with {} using `{op}`",
                    describe(lv),
                    describe(rv)
                )));
            }
            let eq = values_equal(lv, rv);
            return Ok(Value::Int((if op == "==" { eq } else { !eq }) as i64));
        }
        match (&lv, &rv) {
            (Value::Str(a), Value::Str(b)) => {
                return match op {
                    "+" => {
                        self.check_str_len(a.len() + b.len())?;
                        Ok(Value::Str(format!("{a}{b}")))
                    }
                    "<" => Ok(Value::Int((a < b) as i64)),
                    "<=" => Ok(Value::Int((a <= b) as i64)),
                    ">" => Ok(Value::Int((a > b) as i64)),
                    ">=" => Ok(Value::Int((a >= b) as i64)),
                    _ => Err(mismatch(lv, rv)),
                };
            }
            (Value::Int(a), Value::Int(b)) => {
                let (a, b) = (*a, *b);
                return Ok(Value::Int(match op {
                    "+" => a.wrapping_add(b),
                    "-" => a.wrapping_sub(b),
                    "*" => a.wrapping_mul(b),
                    "/" => {
                        if b == 0 {
                            return Err(EvalError::runtime("division by zero"));
                        }
                        a.wrapping_div(b)
                    }
                    "%" => {
                        if b == 0 {
                            return Err(EvalError::runtime("modulo by zero"));
                        }
                        a.wrapping_rem(b)
                    }
                    "<" => (a < b) as i64,
                    "<=" => (a <= b) as i64,
                    ">" => (a > b) as i64,
                    ">=" => (a >= b) as i64,
                    _ => return Err(mismatch(lv, rv)),
                }));
            }
            (Value::Int(_) | Value::Float(_), Value::Int(_) | Value::Float(_)) => {
                let a = lv.as_float()?;
                let b = rv.as_float()?;
                return Ok(match op {
                    "+" => Value::Float(a + b),
                    "-" => Value::Float(a - b),
                    "*" => Value::Float(a * b),
                    "/" => {
                        if b == 0.0 {
                            return Err(EvalError::runtime("division by zero"));
                        }
                        Value::Float(a / b)
                    }
                    "<" => Value::Int((a < b) as i64),
                    "<=" => Value::Int((a <= b) as i64),
                    ">" => Value::Int((a > b) as i64),
                    ">=" => Value::Int((a >= b) as i64),
                    "%" => {
                        return Err(EvalError::type_err(format!(
                            "`%` needs two ints, got {} and {}",
                            describe(lv),
                            describe(rv)
                        )))
                    }
                    _ => return Err(mismatch(lv, rv)),
                });
            }
            _ => {}
        }
        Err(mismatch(lv, rv))
    }
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Expr::Num(n) => write!(f, "{n}"),
            Expr::Float(x) => write!(f, "{x}"),
            Expr::Str(s) => write!(f, "{s:?}"),
            Expr::Arr(a) => {
                let parts: Vec<String> = a.iter().map(|x| format!("{x}")).collect();
                write!(f, "[{}]", parts.join(", "))
            }
            Expr::Var(n) => write!(f, "{n}"),
            Expr::Call(n, a) => {
                let args: Vec<String> = a.iter().map(|x| format!("{x}")).collect();
                write!(f, "{}({})", n, args.join(", "))
            }
            Expr::Bin(op, l, r) => write!(f, "({l} {op} {r})"),
            Expr::Unary(op, x) => write!(f, "({op}{x})"),
            Expr::If(c, t, e) => write!(f, "if {c} {{ {t} }} else {{ {e} }}"),
            Expr::Index(b, i) => write!(f, "{b}[{i}]"),
            Expr::Block(_, t) => write!(f, "{{ ... {t} }}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(src: &str, name: &str, args: &[Value]) -> Value {
        let p = parse_program(src).unwrap();
        let mut it = Interp::new(&p);
        it.call_value(name, args).unwrap()
    }

    fn run_err(src: &str, name: &str, args: &[Value], limits: Limits) -> EvalError {
        let p = parse_program(src).unwrap();
        let mut it = Interp::with_limits(&p, limits);
        it.call_checked(name, args).unwrap_err()
    }

    fn diags(src: &str) -> Vec<Diagnostic> {
        parse_program_diag(src).unwrap_err()
    }

    fn ints(v: &[i64]) -> Value {
        Value::Arr(v.iter().map(|x| Value::Int(*x)).collect())
    }

    #[test]
    fn string_builtins() {
        assert_eq!(str_code("Az", 1), Ok(122));
        assert!(str_code("Az", 2).unwrap_err().contains("out of bounds"));
        assert_eq!(str_chr(65).unwrap(), "A");
        assert_eq!(str_chr(0x1F600).unwrap(), "\u{1F600}");
        assert!(str_chr(-1).is_err() && str_chr(0xD800).is_err());
        assert_eq!(str_substr("hello", 1, 3).unwrap(), "ell");
        assert_eq!(str_substr("hello", -5, 2).unwrap(), "he");
        assert_eq!(str_substr("hello", 3, i64::MAX).unwrap(), "lo");
        assert_eq!(str_substr("hello", 9, 2).unwrap(), "");
        assert_eq!(str_substr("hello", 1, -2).unwrap(), "");
        assert!(str_substr("é", 0, 1).unwrap_err().contains("multi-byte"));
        assert_eq!(str_find("a=b=c", "="), 1);
        assert_eq!(str_find("abc", "z"), -1);
        let src = "fn up(s: str) -> str = { let o = \"\"; let i = 0; while i < len(s) { let c = code(s, i); o = o + if c >= 97 && c <= 122 { chr(c - 32) } else { substr(s, i, 1) }; i = i + 1; } o }";
        assert_eq!(
            run(src, "up", &[Value::Str("hi, you".into())]),
            Value::Str("HI, YOU".into())
        );
        let e = run_err(
            "fn f(s: str) -> int = code(s, 0)",
            "f",
            &[Value::Str("".into())],
            Limits::default(),
        );
        assert_eq!(e.kind, ErrKind::Runtime);
    }

    #[test]
    fn for_loops_break_continue_return() {
        let src = r#"
            fn tri(n: int) -> int = { let s = 0; for i in 0..n { s += i; } s }
            fn tri_incl(n: int) -> int = { let s = 0; for i in 1..=n { s += i; } s }
            fn top(n: int) -> int = { let c = 0; for i in n..=9223372036854775807 { c += 1; } c }
            fn back(n: int) -> int = { let c = 0; for i in n..0 { c += 1; } c }
            fn reassign(n: int) -> int = { let c = 0; for i in 0..n { i = i + 100; c += 1; } c }
            fn first_neg(xs: [int]) -> int = { for i in 0..len(xs) { if xs[i] < 0 { return i; } } -1 }
            fn evens(xs: [int]) -> [int] = { let out = []; for x in xs { if x % 2 != 0 { continue; } out = push(out, x); } out }
            fn until(n: int) -> int = { let i = 0; loop { if i * i > n { break; } i += 1; } i }
            fn pairs(n: int) -> int = { let c = 0; for i in 0..n { for j in 0..n { if j > i { break; } c += 1; } } c }
            fn skip3(n: int) -> int = { let i = 0; let s = 0; while i < n { i += 1; if i % 3 == 0 { continue; } s += i; } s }
            fn find2(m: [[int]], t: int) -> int = { for r in 0..len(m) { for c in 0..len(m[r]) { if m[r][c] == t { return r * 10 + c; } } } -1 }
            fn bytes(s: str) -> [int] = { let out = []; for c in s { out = push(out, c); } out }
            fn shadow(n: int) -> int = { let i = 7; for i in 0..n { } i }
            fn sign(x: int) -> int = { if x < 0 { return -1 } if x == 0 { return 0 } 1 }
            fn bare(x: int) -> int = { if x > 0 { return; } 5 }
            fn ops(x: int) -> int = { x += 3; x -= 1; x *= 10; x /= 4; x %= 7; x }
            fn idx(xs: [int]) -> [int] = { xs[0] += 5; xs[1] *= 2; xs }
            fn up(s: str) -> str = { let o = ""; for c in s { if c >= 'a' && c <= 'z' { o += chr(c - 32); } else { o += chr(c); } } o }
            fn esc() -> [int] = ['\n', '\t', '\'', '\\', '"', '\0', 'A']
            fn mean_ret(xs: [int]) -> float = { if len(xs) == 0 { return 0; } mean_arr(xs) }
        "#;
        let i = Value::Int;
        assert_eq!(run(src, "tri", &[i(10)]), i(45));
        assert_eq!(run(src, "tri_incl", &[i(10)]), i(55));
        assert_eq!(run(src, "top", &[i(i64::MAX - 2)]), i(3));
        assert_eq!(run(src, "back", &[i(5)]), i(0));
        assert_eq!(run(src, "reassign", &[i(4)]), i(4));
        assert_eq!(run(src, "first_neg", &[ints(&[3, 4, -2, 5])]), i(2));
        assert_eq!(run(src, "first_neg", &[ints(&[1])]), i(-1));
        assert_eq!(
            run(src, "evens", &[ints(&[1, 2, 3, 4, 6])]),
            ints(&[2, 4, 6])
        );
        assert_eq!(run(src, "until", &[i(50)]), i(8));
        assert_eq!(run(src, "pairs", &[i(4)]), i(10));
        assert_eq!(run(src, "skip3", &[i(7)]), i(1 + 2 + 4 + 5 + 7));
        let m = Value::Arr(vec![ints(&[1, 2]), ints(&[3, 4, 5])]);
        assert_eq!(run(src, "find2", &[m.clone(), i(5)]), i(12));
        assert_eq!(run(src, "find2", &[m, i(9)]), i(-1));
        assert_eq!(
            run(src, "bytes", &[Value::Str("Az".into())]),
            ints(&[65, 122])
        );
        assert_eq!(run(src, "shadow", &[i(3)]), i(7));
        assert_eq!(run(src, "sign", &[i(-4)]), i(-1));
        assert_eq!(run(src, "sign", &[i(0)]), i(0));
        assert_eq!(run(src, "sign", &[i(4)]), i(1));
        assert_eq!(run(src, "bare", &[i(1)]), i(0));
        assert_eq!(run(src, "bare", &[i(-1)]), i(5));
        assert_eq!(run(src, "ops", &[i(2)]), i(((2 + 3 - 1) * 10 / 4) % 7));
        assert_eq!(run(src, "idx", &[ints(&[1, 2])]), ints(&[6, 4]));
        assert_eq!(
            run(src, "up", &[Value::Str("hi, you".into())]),
            Value::Str("HI, YOU".into())
        );
        assert_eq!(run(src, "esc", &[]), ints(&[10, 9, 39, 92, 34, 0, 65]));
        // A return value is converted to the declared type.
        assert_eq!(run(src, "mean_ret", &[ints(&[])]), Value::Float(0.0));

        // One step per call and per iteration, as for while.
        let p = parse_program(src).unwrap();
        let mut it = Interp::new(&p);
        it.call_value("tri", &[i(10)]).unwrap();
        assert_eq!(it.steps, 11);
        it.call_value("first_neg", &[ints(&[3, 4, -2, 5])]).unwrap();
        assert_eq!(it.steps, 4);

        // Runaway loops stop on the step budget.
        let limits = Limits {
            max_steps: 1_000,
            ..Limits::default()
        };
        let e = run_err("fn f() -> int = { loop { } 0 }", "f", &[], limits);
        assert_eq!(e.kind, ErrKind::StepLimit);
        let e = run_err(
            "fn f(n: int) -> int = { let s = 0; for i in 0..n { s += 1; } s }",
            "f",
            &[i(i64::MAX)],
            limits,
        );
        assert_eq!(e.kind, ErrKind::StepLimit);

        // Type errors that point at the fix.
        let e = run_err(
            "fn f(s: str) -> int = { for c in s { if c == \"a\" { return 1; } } 0 }",
            "f",
            &[Value::Str("abc".into())],
            Limits::default(),
        );
        assert_eq!(e.kind, ErrKind::Type);
        assert!(
            e.message.contains("cannot compare int 97 with str"),
            "{}",
            e.message
        );
        assert!(e.hint().unwrap().contains("c == 'a'"));
        let e = run_err(
            "fn f(n: int) -> int = { for x in n { } 0 }",
            "f",
            &[i(3)],
            Limits::default(),
        );
        assert!(e.hint().unwrap().contains("0..n"), "{:?}", e.hint());
        let e = run_err(
            "fn f(n: float) -> int = { let c = 0; for i in 0..n { c += 1; } c }",
            "f",
            &[Value::Float(2.5)],
            Limits::default(),
        );
        assert!(
            e.message.contains("range bounds must be ints"),
            "{}",
            e.message
        );
    }

    #[test]
    fn new_syntax_errors_point_at_the_fix() {
        let d = diags("fn f(n: int) -> int = { break; n }");
        assert!(d[0].message.contains("`break` outside a loop"));
        let d = diags("fn f(n: int) -> int = { while n > 0 { if n == 3 { break 5; } n -= 1; } n }");
        assert!(d[0].message.contains("expected `;` after `break`"));
        let d = diags("fn f(n: int) -> int = 'ab'");
        assert!(d[0].message.contains("exactly one character"));
        assert!(d[0].hint.as_deref().unwrap().contains("double quotes"));
        let d = diags("fn f(n: int) -> int = '\u{e9}'");
        assert!(d[0].message.contains("ASCII"), "{}", d[0].message);
        let d = diags("fn f(n: int) -> int = return n");
        assert!(d[0].hint.as_deref().unwrap().contains("already its value"));
        let d = diags("fn f(n: int) -> int = { let s = 0; for i in range(n) { s += i; } s }");
        assert!(d[0].hint.as_deref().unwrap().contains("for i in 0..n"));
        let d = diags("fn f(xs: [int]) -> int = { for (i, x) in xs { } 0 }");
        assert!(d[0].message.contains("a loop variable"), "{}", d[0].message);
        let d = diags("fn f(n: int) -> int = { for i 0..n { } 0 }");
        assert!(d[0].message.contains("expected `in`"), "{}", d[0].message);
        let d = diags("fn f(n: int) -> int = { for i in 0..n { while { break; 1 } { } } 0 }");
        assert!(d[0].message.contains("`break` outside a loop"));
        // The loop variable is only visible in the body.
        let d = diags("fn f(n: int) -> int = { for i in 0..n { } i }");
        assert!(d[0].message.contains("unknown variable `i`"));
    }

    #[test]
    fn index_assignment() {
        let src = "fn sort(xs: [int]) -> [int] = {
  let n = len(xs); let i = 0;
  while i < n { let j = 0; while j + 1 < n - i {
    if xs[j] > xs[j + 1] { let t = xs[j]; xs[j] = xs[j + 1]; xs[j + 1] = t; }
    j = j + 1; } i = i + 1; }
  xs }
fn set_f(xs: [float]) -> [float] = { xs[0] = 2; xs }";
        let ints = |v: &[i64]| Value::Arr(v.iter().map(|n| Value::Int(*n)).collect());
        assert_eq!(
            run(src, "sort", &[ints(&[3, 1, 2, 1])]),
            ints(&[1, 1, 2, 3])
        );
        // An int stored into a [float] stays a float.
        assert_eq!(
            run(src, "set_f", &[Value::Arr(vec![Value::Float(0.5)])]),
            Value::Arr(vec![Value::Float(2.0)])
        );
        let e = run_err(
            "fn f(xs: [int]) -> [int] = { xs[3] = 1; xs }",
            "f",
            &[ints(&[1])],
            Limits::default(),
        );
        assert_eq!(e.kind, ErrKind::Runtime);
        assert!(e.message.contains("out of bounds"), "{}", e.message);
        let e = run_err(
            "fn f(s: str) -> str = { s[0] = 1; s }",
            "f",
            &[Value::Str("a".into())],
            Limits::default(),
        );
        assert_eq!(e.kind, ErrKind::Type);
        // Nested and non-place assignments are compile errors with hints.
        let d = diags("fn f(m: [[int]]) -> int = { m[0][1] = 2; 0 }");
        assert!(d[0].message.contains("one level"), "{}", d[0].message);
        assert!(d[0].hint.as_deref().unwrap().contains("let row = m[i]"));
        let d = diags("fn f(a: int) -> int = { a + 1 = 2; a }");
        assert!(
            d[0].message.contains("left side of `=`"),
            "{}",
            d[0].message
        );
    }

    #[test]
    fn parses_and_runs_fib() {
        let p = parse_program(DEFAULT_PROGRAM).unwrap();
        let mut it = Interp::new(&p);
        assert_eq!(it.call("fib", &[0]).unwrap(), 0);
        assert_eq!(it.call("fib", &[10]).unwrap(), 55);
        assert_eq!(it.call("fib", &[20]).unwrap(), 6765);
    }

    #[test]
    fn parses_and_runs_sum_and_prime() {
        let p = parse_program(DEFAULT_PROGRAM).unwrap();
        let mut it = Interp::new(&p);
        assert_eq!(it.call("sum", &[100]).unwrap(), 5050);
        assert_eq!(it.call("is_prime", &[7]).unwrap(), 1);
        assert_eq!(it.call("is_prime", &[8]).unwrap(), 0);
        assert_eq!(it.call("is_prime", &[7919]).unwrap(), 1);
        assert_eq!(it.call("gcd", &[12, 18]).unwrap(), 6);
    }

    #[test]
    fn is_prime_large_no_overflow() {
        let p = parse_program(DEFAULT_PROGRAM).unwrap();
        let mut it = Interp::new(&p);
        assert_eq!(it.call("is_prime", &[104729]).unwrap(), 1);
        assert_eq!(it.call("is_prime", &[104730]).unwrap(), 0);
    }

    #[test]
    fn deep_recursion_on_big_stack() {
        // The recursive helper recurses ~324 levels for a large prime.
        let v = run_big_stack(|| {
            let p = parse_program(DEFAULT_PROGRAM).unwrap();
            let mut it = Interp::new(&p);
            it.call("is_prime_from", &[104729, 2]).unwrap()
        });
        assert_eq!(v, 1);
    }

    #[test]
    fn recursion_up_to_the_depth_limit_fits_the_big_stack() {
        // max_depth nested calls must not overflow the interpreter's
        // stack: the limit, not a crash, is what stops recursion.
        let (ok, err) = run_big_stack(|| {
            let p = parse_program("fn down(n) = if n == 0 { 0 } else { 1 + down(n - 1) }").unwrap();
            let mut it = Interp::new(&p);
            let max = it.limits.max_depth as i64;
            let ok = it.call_checked("down", &[Value::Int(max - 1)]);
            let err = it.call_checked("down", &[Value::Int(max + 5)]);
            (ok, err)
        });
        assert!(ok.is_ok(), "{ok:?}");
        assert_eq!(err.unwrap_err().kind, ErrKind::DepthLimit);
    }

    #[test]
    fn float_arithmetic_and_promotion() {
        let p = parse_program(DEFAULT_PROGRAM).unwrap();
        let mut it = Interp::new(&p);
        assert_eq!(
            it.call_value("float_sum", &[Value::Int(100)]).unwrap(),
            Value::Float(5050.0)
        );
        assert_eq!(
            it.call_value(
                "float_mean",
                &[
                    Value::Int(10),
                    Value::Int(20),
                    Value::Int(30),
                    Value::Int(40)
                ]
            )
            .unwrap(),
            Value::Float(25.0)
        );
        let v = run(
            "fn f(x: float) -> float = x * 2.0 + 1",
            "f",
            &[Value::Float(3.5)],
        );
        assert_eq!(v, Value::Float(8.0));
        // Unannotated return stays dynamic.
        let v = run("fn g(n) = n / 2.0", "g", &[Value::Int(7)]);
        assert_eq!(v, Value::Float(3.5));
        // Annotated float return promotes an int result.
        let v = run("fn h(n: int) -> float = n * 2", "h", &[Value::Int(7)]);
        assert_eq!(v, Value::Float(14.0));
    }

    #[test]
    fn string_concat_and_len() {
        let p = parse_program(DEFAULT_PROGRAM).unwrap();
        let mut it = Interp::new(&p);
        assert_eq!(
            it.call_value("str_len", &[Value::Str("hello".into())])
                .unwrap(),
            Value::Int(5)
        );
        assert_eq!(
            it.call_value(
                "concat_len",
                &[Value::Str("hello ".into()), Value::Str("forge".into())]
            )
            .unwrap(),
            Value::Int(11)
        );
        let v = run(
            r#"fn hi(a: str, b: str) -> str = a + b"#,
            "hi",
            &[Value::Str("foo".into()), Value::Str("bar".into())],
        );
        assert_eq!(v, Value::Str("foobar".into()));
    }

    #[test]
    fn arrays_literal_index_len_and_builtins() {
        let p = parse_program(DEFAULT_PROGRAM).unwrap();
        let mut it = Interp::new(&p);
        let arr = |v: &[i64]| Value::Arr(v.iter().map(|n| Value::Int(*n)).collect());
        assert_eq!(
            it.call_value("arr_total", &[arr(&[1, 2, 3])]).unwrap(),
            Value::Int(6)
        );
        assert_eq!(
            it.call_value(
                "arr_mean",
                &[Value::Arr(vec![
                    Value::Float(1.5),
                    Value::Float(2.5),
                    Value::Float(3.5)
                ])]
            )
            .unwrap(),
            Value::Float(2.5)
        );
        assert_eq!(
            it.call_value("arr_sum_n", &[Value::Int(4)]).unwrap(),
            Value::Int(10)
        );
        assert_eq!(
            it.call_value("arr_sum_n", &[Value::Int(10)]).unwrap(),
            Value::Int(55)
        );
        let v = run(
            "fn first(a: [int]) -> int = a[0] + len(a)",
            "first",
            &[arr(&[10, 20])],
        );
        assert_eq!(v, Value::Int(12));
    }

    #[test]
    fn arity_three_four_and_more() {
        let v = run(
            "fn add3(a, b, c) = a + b + c",
            "add3",
            &[Value::Int(1), Value::Int(2), Value::Int(3)],
        );
        assert_eq!(v, Value::Int(6));
        let v = run(
            "fn add5(a, b, c, d, e) = a + b + c + d + e",
            "add5",
            &[
                Value::Int(1),
                Value::Int(2),
                Value::Int(3),
                Value::Int(4),
                Value::Int(5),
            ],
        );
        assert_eq!(v, Value::Int(15));
    }

    #[test]
    fn new_builtins() {
        let src = r#"
            fn evens(n: int) -> [int] = { let out = []; let i = 0; while i < n { if i % 2 == 0 { out = push(out, i); } i = i + 1; } out }
            fn clamp(x: int, lo: int, hi: int) -> int = max(lo, min(x, hi))
            fn label(n: int) -> str = "n=" + str(n)
            fn parse_sum(a: str, b: str) -> int = int(a) + int(b)
            fn dist(a: float, b: float) -> float = abs(a - b)
        "#;
        assert_eq!(
            run(src, "evens", &[Value::Int(7)]),
            Value::Arr(vec![
                Value::Int(0),
                Value::Int(2),
                Value::Int(4),
                Value::Int(6)
            ])
        );
        assert_eq!(
            run(
                src,
                "clamp",
                &[Value::Int(15), Value::Int(0), Value::Int(10)]
            ),
            Value::Int(10)
        );
        assert_eq!(
            run(src, "label", &[Value::Int(4)]),
            Value::Str("n=4".into())
        );
        assert_eq!(
            run(
                src,
                "parse_sum",
                &[Value::Str("40".into()), Value::Str("2".into())]
            ),
            Value::Int(42)
        );
        assert_eq!(
            run(src, "dist", &[Value::Float(1.5), Value::Int(4)]),
            Value::Float(2.5)
        );
        assert_eq!(run("fn t() = true && !false", "t", &[]), Value::Int(1));
    }

    #[test]
    fn infinite_loop_hits_the_step_limit() {
        let limits = Limits {
            max_steps: 10_000,
            ..Limits::default()
        };
        let e = run_err(
            "fn spin(n) = { while 1 { n = n + 1; } n }",
            "spin",
            &[Value::Int(0)],
            limits,
        );
        assert_eq!(e.kind, ErrKind::StepLimit);
        assert!(e.hint().is_some());
        // Exactly max_steps steps are allowed: 1 call + 9_999 iterations.
        let p = parse_program("fn count(k) = { let i = 0; while i < k { i = i + 1; } i }").unwrap();
        let mut it = Interp::with_limits(&p, limits);
        assert!(it.call_checked("count", &[Value::Int(9_999)]).is_ok());
        assert_eq!(it.steps, 10_000);
        assert_eq!(
            it.call_checked("count", &[Value::Int(10_000)])
                .unwrap_err()
                .kind,
            ErrKind::StepLimit
        );
    }

    #[test]
    fn infinite_loop_hits_the_time_limit() {
        let limits = Limits {
            max_steps: u64::MAX,
            timeout_ms: 50,
            ..Limits::default()
        };
        let t = Instant::now();
        let e = run_err(
            "fn spin(n) = { while 1 { n = n + 1; } n }",
            "spin",
            &[Value::Int(0)],
            limits,
        );
        assert_eq!(e.kind, ErrKind::Timeout);
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn string_doubling_hits_the_size_limit() {
        let limits = Limits {
            max_str_bytes: 1 << 16,
            ..Limits::default()
        };
        let e = run_err(
            "fn grow(s: str) -> str = { while 1 { s = s + s; } s }",
            "grow",
            &[Value::Str("ab".into())],
            limits,
        );
        assert_eq!(e.kind, ErrKind::SizeLimit);
    }

    #[test]
    fn min_int_division_does_not_panic() {
        let v = run(
            "fn d(a, b) = a / b + a % b",
            "d",
            &[Value::Int(i64::MIN), Value::Int(-1)],
        );
        assert_eq!(v, Value::Int(i64::MIN));
    }

    #[test]
    fn runtime_errors_carry_a_trace_and_hint() {
        let src = "fn avg(xs: [int]) -> int = sum_arr(xs) / len(xs)\nfn report(xs: [int]) -> int = avg(xs) + 1";
        let e = run_err(src, "report", &[Value::Arr(vec![])], Limits::default());
        assert_eq!(e.message, "division by zero");
        assert_eq!(
            e.trace,
            vec!["avg([])".to_string(), "report([])".to_string()]
        );
        assert!(e.hint().unwrap().contains("guard"));
    }

    #[test]
    fn annotated_types_are_checked() {
        let src = "fn total(xs: [int]) -> int = sum_arr(xs)\nfn name() -> int = \"x\"";
        let e = run_err(src, "total", &[Value::Int(3)], Limits::default());
        assert_eq!(e.kind, ErrKind::Type);
        assert!(
            e.message.contains("argument `xs` of `total`"),
            "{}",
            e.message
        );
        let e = run_err(src, "name", &[], Limits::default());
        assert!(
            e.message.contains("declared to return int"),
            "{}",
            e.message
        );
    }

    #[test]
    fn syntax_errors_have_positions_and_hints() {
        let d = diags("fn f(x) {\n  x + 1\n}");
        assert_eq!((d[0].line, d[0].col), (1, 9));
        assert!(d[0]
            .hint
            .as_deref()
            .unwrap()
            .contains("put `=` before the body"));

        let d = diags("fn f(x) = {\n  let y = x * 2\n  y\n}");
        assert_eq!((d[0].line, d[0].col), (3, 3));
        assert!(d[0].message.contains("expected `;`"), "{}", d[0].message);

        let d = diags("fn f(x) = x +");
        assert!(
            d[0].message.contains("expected an expression"),
            "{}",
            d[0].message
        );

        let d = diags("fn f(x) = { x++; x }");
        assert!(d[0].message.contains("no `++`"), "{}", d[0].message);
        assert_eq!(d[0].hint.as_deref(), Some("write x += 1;"));

        let d = diags("fn f(x) = x.len()");
        assert!(d[0].hint.as_deref().unwrap().contains("not s.len()"));

        let d = diags("fn f(x) = {\n  let y = (x + 1;\n  y }");
        assert_eq!(d[0].line, 2);
        assert!(d[0].message.contains("`)`"));

        let d = diags("fn f(x) = { if x > 0 { 1 } else { 2 }");
        assert!(d[0].message.contains("never closed"), "{}", d[0].message);
        let rendered = d[0].render();
        assert!(rendered.contains("1 | fn f(x)"), "{rendered}");
    }

    #[test]
    fn static_checks_find_unknown_names() {
        let d = diags("fn total(xs: [int]) -> int = {\n  let s = 0;\n  sum = s + 1;\n  sm\n}");
        assert_eq!(d.len(), 2);
        assert!(d[0].message.contains("undeclared variable `sum`"));
        assert_eq!((d[0].line, d[0].col), (3, 3));
        assert!(d[1].message.contains("unknown variable `sm`"));
        assert_eq!(d[1].hint.as_deref(), Some("did you mean `s`?"));

        let d = diags("fn fib(n) = if n < 2 { n } else { fibb(n - 1) + fib(n - 2, 0) }");
        assert_eq!(d.len(), 2);
        assert!(d
            .iter()
            .any(|x| x.message.contains("unknown function `fibb`")
                && x.hint.as_deref() == Some("did you mean `fib`?")));
        assert!(d.iter().any(|x| x
            .message
            .contains("`fib` takes 1 argument but is called with 2")));

        let d = diags("fn f(x) = x\nfn f(y) = y");
        assert!(d[0].message.contains("defined twice"));

        let d = diags("fn len(x) = x");
        assert!(d[0].message.contains("builtin"));

        // Scoping: a let inside an if-block is not visible after it.
        let d = diags("fn f(x) = { if x { let y = 1; } y }");
        assert!(d[0].message.contains("unknown variable `y`"));
    }

    #[test]
    fn friendly_syntax_is_accepted() {
        let src = "// comment\nfn f(xs: [i64], flag: bool) -> String = {\n  let mut n: int = len(xs);\n  if flag { n = n * 2 }\n  str(n)\n}";
        let v = run(
            src,
            "f",
            &[
                Value::Arr(vec![Value::Int(1), Value::Int(2)]),
                Value::Int(1),
            ],
        );
        assert_eq!(v, Value::Str("4".into()));
    }
}
