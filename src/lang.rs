//! ForgeLang: a tiny pure expression language for hot functions.
//!
//! v0.3 types: values are `Int(i64) | Float(f64) | Str(String) |
//! Arr(Vec<Value>)`. Arithmetic promotes Int to Float when either
//! side is Float. Strings support `+` (concat) and `len`. Arrays
//! support literals `[1, 2, 3]`, indexing `a[i]`, `len`, and the
//! builtins `sum_arr` / `mean_arr`.
//!
//! Types can be annotated, e.g.
//!   fn float_sum(n: int) -> float = { let s = 0.0; ... s }
//!   fn str_len(s: str) -> int = len(s)
//!   fn arr_total(a: [int]) -> int = sum_arr(a)
//! Unannotated params / returns default to `int`, so every v0.1/v0.2
//! program still parses and runs unchanged.
//!
//! The tree-walking interpreter is deliberately slow (HashMap env
//! lookups, boxed AST, per-call profiling) so the compiled Rust
//! version is genuinely much faster.

use std::collections::HashMap;
use std::fmt;
use std::time::Instant;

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
            other => Err(format!("expected int, got {other:?}")),
        }
    }
    pub fn as_float(&self) -> Result<f64, String> {
        match self {
            Value::Float(f) => Ok(*f),
            Value::Int(n) => Ok(*n as f64),
            other => Err(format!("expected number, got {other:?}")),
        }
    }
    pub fn as_str(&self) -> Result<&str, String> {
        match self {
            Value::Str(s) => Ok(s),
            other => Err(format!("expected string, got {other:?}")),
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
    /// Exact equality for proof: floats compare with `==`, which is
    /// correct here because every float the language computes from
    /// the tested inputs is deterministic (integer-valued sums,
    /// halves/quarters of small ints, means of .5 fractions).
    pub fn exact_eq(&self, other: &Value) -> bool {
        self == other
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Int(n) => write!(f, "{n}"),
            Value::Float(x) => write!(f, "{x:?}"),
            Value::Str(s) => write!(f, "{s}"),
            Value::Arr(a) => {
                let parts: Vec<String> = a.iter().map(|v| format!("{v}")).collect();
                write!(f, "[{}]", parts.join(", "))
            }
        }
    }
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
    /// One-char code used in generated FFI wrapper names.
    pub fn code(&self) -> char {
        match self {
            Type::Int => 'i',
            Type::Float => 'f',
            Type::Str => 's',
            Type::Arr(e) => match **e {
                Type::Int => 'A',
                Type::Float => 'B',
                _ => 'C',
            },
        }
    }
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
    While(Expr, Box<Expr>),
    Expr(Expr),
}

#[derive(Debug, Clone)]
pub struct Param {
    pub name: String,
    pub ty: Type,
}

#[derive(Debug, Clone)]
pub struct FnDef {
    pub name: String,
    pub params: Vec<Param>,
    pub ret: Type,
    pub body: Expr,
}

impl FnDef {
    pub fn arity(&self) -> usize {
        self.params.len()
    }
    /// FFI wrapper name for this signature, e.g. `forge_float_sum_1_if`.
    /// Legacy int->int functions keep the old short names
    /// (`forge_fib_1`, `forge_gcd_2`) for backward compatibility.
    pub fn wrapper_name(&self) -> Option<String> {
        if self.ret == Type::Str || matches!(self.ret, Type::Arr(_)) {
            // Returning a heap value through the C ABI would need an
            // out-buffer protocol; no demo function does this, and
            // the optimizer reports it instead of faking it.
            return None;
        }
        let all_int = self.params.iter().all(|p| p.ty == Type::Int) && self.ret == Type::Int;
        if all_int {
            return Some(format!("forge_{}_{}", self.name, self.params.len()));
        }
        let mut code = String::new();
        for p in &self.params {
            code.push(p.ty.code());
        }
        code.push(self.ret.code());
        Some(format!(
            "forge_{}_{}_{}",
            self.name,
            self.params.len(),
            code
        ))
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

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let mut toks = Vec::new();
    let mut chars = src.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        if c == '#' {
            while let Some(&c2) = chars.peek() {
                if c2 == '\n' {
                    break;
                }
                chars.next();
            }
            continue;
        }
        if c == '"' {
            chars.next();
            let mut s = String::new();
            loop {
                match chars.next() {
                    None => return Err("unterminated string".into()),
                    Some('"') => break,
                    Some('\\') => match chars.next() {
                        Some('n') => s.push('\n'),
                        Some('t') => s.push('\t'),
                        Some('"') => s.push('"'),
                        Some('\\') => s.push('\\'),
                        Some(other) => {
                            s.push('\\');
                            s.push(other);
                        }
                        None => return Err("unterminated string".into()),
                    },
                    Some(ch) => s.push(ch),
                }
            }
            toks.push(Tok::Str(s));
            continue;
        }
        if c.is_ascii_digit() {
            let mut n = String::new();
            while let Some(&d) = chars.peek() {
                if d.is_ascii_digit() {
                    n.push(d);
                    chars.next();
                } else {
                    break;
                }
            }
            // float literal: digits '.' digits
            if chars.peek() == Some(&'.') {
                let mut rest = chars.clone();
                rest.next();
                if rest.peek().map(|d| d.is_ascii_digit()).unwrap_or(false) {
                    chars.next();
                    n.push('.');
                    while let Some(&d) = chars.peek() {
                        if d.is_ascii_digit() {
                            n.push(d);
                            chars.next();
                        } else {
                            break;
                        }
                    }
                    toks.push(Tok::Float(n.parse::<f64>().map_err(|e| e.to_string())?));
                    continue;
                }
            }
            toks.push(Tok::Num(n.parse::<i64>().map_err(|e| e.to_string())?));
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' {
            let mut s = String::new();
            while let Some(&d) = chars.peek() {
                if d.is_ascii_alphanumeric() || d == '_' {
                    s.push(d);
                    chars.next();
                } else {
                    break;
                }
            }
            toks.push(Tok::Ident(s));
            continue;
        }
        let two: String = chars.clone().take(2).collect();
        if ["==", "!=", "<=", ">=", "&&", "||", "->"].contains(&two.as_str()) {
            chars.next();
            chars.next();
            toks.push(Tok::Sym(two));
            continue;
        }
        if "(){}[];,=<>+-*/%!:".contains(c) {
            chars.next();
            toks.push(Tok::Sym(c.to_string()));
            continue;
        }
        return Err(format!("unexpected character: {c}"));
    }
    toks.push(Tok::Eof);
    Ok(toks)
}

// ---------------------------------------------------------------- Parser

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> &Tok {
        &self.toks[self.pos]
    }
    fn peek2(&self) -> &Tok {
        if self.pos + 1 < self.toks.len() {
            &self.toks[self.pos + 1]
        } else {
            &Tok::Eof
        }
    }
    fn next(&mut self) -> Tok {
        let t = self.toks[self.pos].clone();
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        t
    }
    fn is_sym(&self, s: &str) -> bool {
        matches!(self.peek(), Tok::Sym(x) if x == s)
    }
    fn is_ident(&self, s: &str) -> bool {
        matches!(self.peek(), Tok::Ident(x) if x == s)
    }
    fn expect_sym(&mut self, s: &str) -> Result<(), String> {
        if self.is_sym(s) {
            self.next();
            Ok(())
        } else {
            Err(format!("expected '{s}', got {:?}", self.peek()))
        }
    }
    fn expect_ident(&mut self) -> Result<String, String> {
        match self.next() {
            Tok::Ident(s) => Ok(s),
            t => Err(format!("expected identifier, got {t:?}")),
        }
    }

    fn parse_program(&mut self) -> Result<Program, String> {
        let mut prog = Program::default();
        while !matches!(self.peek(), Tok::Eof) {
            let f = self.parse_fn()?;
            prog.funcs.insert(f.name.clone(), f);
        }
        Ok(prog)
    }

    fn parse_type(&mut self) -> Result<Type, String> {
        if self.is_sym("[") {
            self.next();
            let inner = self.parse_type()?;
            self.expect_sym("]")?;
            return Ok(Type::Arr(Box::new(inner)));
        }
        let name = self.expect_ident()?;
        match name.as_str() {
            "int" => Ok(Type::Int),
            "float" => Ok(Type::Float),
            "str" => Ok(Type::Str),
            other => Err(format!("unknown type: {other}")),
        }
    }

    fn parse_fn(&mut self) -> Result<FnDef, String> {
        if !self.is_ident("fn") {
            return Err(format!("expected 'fn', got {:?}", self.peek()));
        }
        self.next();
        let name = self.expect_ident()?;
        self.expect_sym("(")?;
        let mut params = Vec::new();
        if !self.is_sym(")") {
            loop {
                let pname = self.expect_ident()?;
                let pty = if self.is_sym(":") {
                    self.next();
                    self.parse_type()?
                } else {
                    Type::Int
                };
                params.push(Param {
                    name: pname,
                    ty: pty,
                });
                if self.is_sym(",") {
                    self.next();
                } else {
                    break;
                }
            }
        }
        self.expect_sym(")")?;
        let ret = if self.is_sym("->") {
            self.next();
            self.parse_type()?
        } else {
            Type::Int
        };
        self.expect_sym("=")?;
        let body = self.parse_expr();
        if self.is_sym(";") {
            self.next();
        }
        Ok(FnDef {
            name,
            params,
            ret,
            body,
        })
    }

    fn parse_expr(&mut self) -> Expr {
        self.parse_or()
    }
    fn parse_or(&mut self) -> Expr {
        let mut e = self.parse_and();
        while self.is_sym("||") {
            self.next();
            let r = self.parse_and();
            e = Expr::Bin("||".into(), Box::new(e), Box::new(r));
        }
        e
    }
    fn parse_and(&mut self) -> Expr {
        let mut e = self.parse_eq();
        while self.is_sym("&&") {
            self.next();
            let r = self.parse_eq();
            e = Expr::Bin("&&".into(), Box::new(e), Box::new(r));
        }
        e
    }
    fn parse_eq(&mut self) -> Expr {
        let mut e = self.parse_cmp();
        while self.is_sym("==") || self.is_sym("!=") {
            let op = match self.next() {
                Tok::Sym(s) => s,
                _ => unreachable!(),
            };
            let r = self.parse_cmp();
            e = Expr::Bin(op, Box::new(e), Box::new(r));
        }
        e
    }
    fn parse_cmp(&mut self) -> Expr {
        let mut e = self.parse_add();
        while ["<", "<=", ">", ">="].iter().any(|s| self.is_sym(s)) {
            let op = match self.next() {
                Tok::Sym(s) => s,
                _ => unreachable!(),
            };
            let r = self.parse_add();
            e = Expr::Bin(op, Box::new(e), Box::new(r));
        }
        e
    }
    fn parse_add(&mut self) -> Expr {
        let mut e = self.parse_mul();
        while self.is_sym("+") || self.is_sym("-") {
            let op = match self.next() {
                Tok::Sym(s) => s,
                _ => unreachable!(),
            };
            let r = self.parse_mul();
            e = Expr::Bin(op, Box::new(e), Box::new(r));
        }
        e
    }
    fn parse_mul(&mut self) -> Expr {
        let mut e = self.parse_unary();
        while self.is_sym("*") || self.is_sym("/") || self.is_sym("%") {
            let op = match self.next() {
                Tok::Sym(s) => s,
                _ => unreachable!(),
            };
            let r = self.parse_unary();
            e = Expr::Bin(op, Box::new(e), Box::new(r));
        }
        e
    }
    fn parse_unary(&mut self) -> Expr {
        if self.is_sym("-") {
            self.next();
            return Expr::Unary("-".into(), Box::new(self.parse_unary()));
        }
        if self.is_sym("!") {
            self.next();
            return Expr::Unary("!".into(), Box::new(self.parse_unary()));
        }
        let base = self.parse_primary();
        // postfix indexing: a[i], f()[i]
        let mut e = base;
        while self.is_sym("[") {
            self.next();
            let idx = self.parse_expr();
            let _ = self.expect_sym("]");
            e = Expr::Index(Box::new(e), Box::new(idx));
        }
        e
    }
    fn parse_primary(&mut self) -> Expr {
        match self.peek().clone() {
            Tok::Num(n) => {
                self.next();
                Expr::Num(n)
            }
            Tok::Float(x) => {
                self.next();
                Expr::Float(x)
            }
            Tok::Str(s) => {
                self.next();
                Expr::Str(s)
            }
            Tok::Sym(s) if s == "[" => {
                self.next();
                let mut elems = Vec::new();
                if !self.is_sym("]") {
                    loop {
                        elems.push(self.parse_expr());
                        if self.is_sym(",") {
                            self.next();
                        } else {
                            break;
                        }
                    }
                }
                let _ = self.expect_sym("]");
                Expr::Arr(elems)
            }
            Tok::Ident(s) => {
                if s == "if" {
                    self.next();
                    let cond = self.parse_expr();
                    let then_e = self.parse_expr();
                    if !self.is_ident("else") {
                        return Expr::If(Box::new(cond), Box::new(then_e), Box::new(Expr::Num(0)));
                    }
                    self.next(); // else
                    let else_e = self.parse_expr();
                    Expr::If(Box::new(cond), Box::new(then_e), Box::new(else_e))
                } else {
                    self.next();
                    if self.is_sym("(") {
                        self.next();
                        let mut args = Vec::new();
                        if !self.is_sym(")") {
                            loop {
                                args.push(self.parse_expr());
                                if self.is_sym(",") {
                                    self.next();
                                } else {
                                    break;
                                }
                            }
                        }
                        if self.is_sym(")") {
                            self.next();
                        }
                        Expr::Call(s, args)
                    } else {
                        Expr::Var(s)
                    }
                }
            }
            Tok::Sym(s) if s == "(" => {
                self.next();
                let e = self.parse_expr();
                if self.is_sym(")") {
                    self.next();
                }
                e
            }
            Tok::Sym(s) if s == "{" => self.parse_block(),
            other => {
                let _ = other;
                Expr::Num(0)
            }
        }
    }

    fn parse_block(&mut self) -> Expr {
        self.next(); // '{'
        let mut stmts = Vec::new();
        let mut tail = Expr::Num(0);
        loop {
            if self.is_sym("}") {
                self.next();
                break;
            }
            if matches!(self.peek(), Tok::Eof) {
                break;
            }
            if self.is_ident("let") {
                self.next();
                let name = self.expect_ident().unwrap_or_default();
                let _ = self.expect_sym("=");
                let e = self.parse_expr();
                let _ = self.expect_sym(";");
                stmts.push(Stmt::Let(name, e));
                continue;
            }
            if self.is_ident("while") {
                self.next();
                let cond = self.parse_expr();
                let body = self.parse_expr();
                stmts.push(Stmt::While(cond, Box::new(body)));
                continue;
            }
            if let Tok::Ident(name) = self.peek().clone() {
                if matches!(self.peek2(), Tok::Sym(s) if s == "=") {
                    self.next();
                    self.next(); // =
                    let e = self.parse_expr();
                    let _ = self.expect_sym(";");
                    stmts.push(Stmt::Assign(name, e));
                    continue;
                }
            }
            let e = self.parse_expr();
            if self.is_sym(";") {
                self.next();
                stmts.push(Stmt::Expr(e));
                continue;
            }
            if self.is_sym("}") {
                tail = e;
                self.next();
                break;
            }
            // No semicolon and not the end of the block: this was a
            // statement (e.g. an `if` used as a statement, as in the
            // iterative is_prime), not the tail expression. Keep
            // going; the tail is whatever comes last before `}`.
            stmts.push(Stmt::Expr(e));
        }
        Expr::Block(stmts, Box::new(tail))
    }
}

pub fn parse_program(src: &str) -> Result<Program, String> {
    let toks = lex(src)?;
    let mut p = Parser { toks, pos: 0 };
    p.parse_program()
}

/// Run `f` on a thread with a 64 MiB stack. Recursive ForgeLang
/// evaluation can go hundreds of frames deep (is_prime_from on a
/// large prime is ~324 levels); the 2 MiB stack of debug test
/// threads overflowed on that, while a 64 MiB stack does not.
/// The main thread's 8 MiB stack is fine for normal use, but this
/// helper is the honest fix for deep recursion in tests/profiling.
pub fn run_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let h = std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(f)
        .expect("spawn big-stack thread");
    h.join().expect("big-stack thread panicked")
}

// ---------------------------------------------------------------- Interpreter

pub struct Interp<'a> {
    pub program: &'a Program,
    pub profiler: Profiler,
    pub depth: usize,
}

impl<'a> Interp<'a> {
    pub fn new(program: &'a Program) -> Self {
        Self {
            program,
            profiler: Profiler::new(),
            depth: 0,
        }
    }

    /// Legacy i64 entry point, used by the unit tests.
    #[cfg(test)]
    pub fn call(&mut self, name: &str, args: &[i64]) -> Result<i64, String> {
        let vals: Vec<Value> = args.iter().map(|a| Value::Int(*a)).collect();
        self.call_value(name, &vals)?.as_int()
    }

    pub fn call_value(&mut self, name: &str, args: &[Value]) -> Result<Value, String> {
        let def = self
            .program
            .get(name)
            .ok_or_else(|| format!("unknown function: {name}"))?;
        if def.params.len() != args.len() {
            return Err(format!(
                "{} expects {} args, got {}",
                name,
                def.params.len(),
                args.len()
            ));
        }
        if self.depth > 4000 {
            return Err("recursion depth exceeded (limit 4000)".into());
        }
        let start = Instant::now();
        self.depth += 1;
        let mut env: Vec<HashMap<String, Value>> = vec![HashMap::new()];
        for (p, a) in def.params.iter().zip(args.iter()) {
            // Promote an Int argument to a Float parameter.
            let v = match (&p.ty, a) {
                (Type::Float, Value::Int(n)) => Value::Float(*n as f64),
                _ => a.clone(),
            };
            env[0].insert(p.name.clone(), v);
        }
        let r = self.eval(&def.body, &mut env);
        self.depth -= 1;
        let elapsed = start.elapsed();
        self.profiler.record(name, elapsed);
        r
    }

    fn lookup(env: &[HashMap<String, Value>], name: &str) -> Result<Value, String> {
        for scope in env.iter().rev() {
            if let Some(v) = scope.get(name) {
                return Ok(v.clone());
            }
        }
        Err(format!("unknown variable: {name}"))
    }

    fn assign(env: &mut [HashMap<String, Value>], name: &str, v: Value) {
        for scope in env.iter_mut().rev() {
            if scope.contains_key(name) {
                scope.insert(name.to_string(), v);
                return;
            }
        }
        if let Some(top) = env.last_mut() {
            top.insert(name.to_string(), v);
        }
    }

    pub fn eval(
        &mut self,
        e: &Expr,
        env: &mut Vec<HashMap<String, Value>>,
    ) -> Result<Value, String> {
        match e {
            Expr::Num(n) => Ok(Value::Int(*n)),
            Expr::Float(x) => Ok(Value::Float(*x)),
            Expr::Str(s) => Ok(Value::Str(s.clone())),
            Expr::Arr(elems) => {
                let mut out = Vec::with_capacity(elems.len());
                for el in elems {
                    out.push(self.eval(el, env)?);
                }
                Ok(Value::Arr(out))
            }
            Expr::Var(name) => Self::lookup(env, name),
            Expr::Index(base, idx) => {
                let b = self.eval(base, env)?;
                let i = self.eval(idx, env)?.as_int()?;
                match b {
                    Value::Arr(a) => {
                        if i < 0 || i as usize >= a.len() {
                            Err(format!("array index {i} out of bounds (len {})", a.len()))
                        } else {
                            Ok(a[i as usize].clone())
                        }
                    }
                    other => Err(format!("cannot index {other:?}")),
                }
            }
            Expr::Call(name, args) => {
                // Builtins first: len, sum_arr, mean_arr.
                match name.as_str() {
                    "len" => {
                        if args.len() != 1 {
                            return Err("len expects 1 arg".into());
                        }
                        let v = self.eval(&args[0], env)?;
                        return Ok(match v {
                            Value::Str(s) => Value::Int(s.len() as i64),
                            Value::Arr(a) => Value::Int(a.len() as i64),
                            other => {
                                return Err(format!("len() of {other:?}"));
                            }
                        });
                    }
                    "sum_arr" => {
                        if args.len() != 1 {
                            return Err("sum_arr expects 1 arg".into());
                        }
                        let v = self.eval(&args[0], env)?;
                        let Value::Arr(a) = v else {
                            return Err("sum_arr expects an array".into());
                        };
                        let mut is_float = false;
                        let mut sum_f = 0.0f64;
                        let mut sum_i = 0i64;
                        for el in &a {
                            match el {
                                Value::Int(n) => {
                                    sum_i = sum_i.wrapping_add(*n);
                                    sum_f += *n as f64;
                                }
                                Value::Float(x) => {
                                    is_float = true;
                                    sum_f += *x;
                                }
                                other => {
                                    return Err(format!("sum_arr of non-number {other:?}"));
                                }
                            }
                        }
                        return Ok(if is_float {
                            Value::Float(sum_f)
                        } else {
                            Value::Int(sum_i)
                        });
                    }
                    "mean_arr" => {
                        if args.len() != 1 {
                            return Err("mean_arr expects 1 arg".into());
                        }
                        let v = self.eval(&args[0], env)?;
                        let Value::Arr(a) = v else {
                            return Err("mean_arr expects an array".into());
                        };
                        if a.is_empty() {
                            return Err("mean_arr of empty array".into());
                        }
                        let mut sum = 0.0f64;
                        for el in &a {
                            sum += el.as_float()?;
                        }
                        return Ok(Value::Float(sum / a.len() as f64));
                    }
                    _ => {}
                }
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.eval(a, env)?);
                }
                self.call_value(name, &vals)
            }
            Expr::Unary(op, x) => {
                let v = self.eval(x, env)?;
                match op.as_str() {
                    "-" => match v {
                        Value::Int(n) => Ok(Value::Int(n.wrapping_neg())),
                        Value::Float(x) => Ok(Value::Float(-x)),
                        other => Err(format!("unary - on {other:?}")),
                    },
                    "!" => Ok(Value::Int(if v.truthy() { 0 } else { 1 })),
                    _ => Err(format!("unknown unary op {op}")),
                }
            }
            Expr::Bin(op, l, r) => {
                if op == "&&" {
                    let lv = self.eval(l, env)?;
                    if !lv.truthy() {
                        return Ok(Value::Int(0));
                    }
                    let rv = self.eval(r, env)?;
                    return Ok(Value::Int(if rv.truthy() { 1 } else { 0 }));
                }
                if op == "||" {
                    let lv = self.eval(l, env)?;
                    if lv.truthy() {
                        return Ok(Value::Int(1));
                    }
                    let rv = self.eval(r, env)?;
                    return Ok(Value::Int(if rv.truthy() { 1 } else { 0 }));
                }
                let lv = self.eval(l, env)?;
                let rv = self.eval(r, env)?;
                // String concat.
                if op == "+" {
                    if let (Value::Str(a), Value::Str(b)) = (&lv, &rv) {
                        return Ok(Value::Str(format!("{a}{b}")));
                    }
                }
                // String / array equality.
                match op.as_str() {
                    "==" => return Ok(Value::Int(if lv.exact_eq(&rv) { 1 } else { 0 })),
                    "!=" => return Ok(Value::Int(if lv.exact_eq(&rv) { 0 } else { 1 })),
                    _ => {}
                }
                if matches!(lv, Value::Str(_)) || matches!(rv, Value::Str(_)) {
                    // String ordering (lexicographic).
                    if let (Value::Str(a), Value::Str(b)) = (&lv, &rv) {
                        return Ok(match op.as_str() {
                            "<" => Value::Int(if a < b { 1 } else { 0 }),
                            "<=" => Value::Int(if a <= b { 1 } else { 0 }),
                            ">" => Value::Int(if a > b { 1 } else { 0 }),
                            ">=" => Value::Int(if a >= b { 1 } else { 0 }),
                            _ => return Err(format!("unknown binary op {op} for strings")),
                        });
                    }
                    return Err(format!("unknown binary op {op} for strings"));
                }
                // Numeric ops, with Int->Float promotion.
                let is_float = matches!(lv, Value::Float(_)) || matches!(rv, Value::Float(_));
                if is_float {
                    let a = lv.as_float()?;
                    let b = rv.as_float()?;
                    return Ok(match op.as_str() {
                        "+" => Value::Float(a + b),
                        "-" => Value::Float(a - b),
                        "*" => Value::Float(a * b),
                        "/" => {
                            if b == 0.0 {
                                return Err("division by zero".into());
                            }
                            Value::Float(a / b)
                        }
                        "<" => Value::Int(if a < b { 1 } else { 0 }),
                        "<=" => Value::Int(if a <= b { 1 } else { 0 }),
                        ">" => Value::Int(if a > b { 1 } else { 0 }),
                        ">=" => Value::Int(if a >= b { 1 } else { 0 }),
                        _ => return Err(format!("unknown binary op {op} for floats")),
                    });
                }
                let a = lv.as_int()?;
                let b = rv.as_int()?;
                Ok(match op.as_str() {
                    "+" => Value::Int(a.wrapping_add(b)),
                    "-" => Value::Int(a.wrapping_sub(b)),
                    "*" => Value::Int(a.wrapping_mul(b)),
                    "/" => {
                        if b == 0 {
                            return Err("division by zero".into());
                        }
                        Value::Int(a / b)
                    }
                    "%" => {
                        if b == 0 {
                            return Err("modulo by zero".into());
                        }
                        Value::Int(a % b)
                    }
                    "<" => Value::Int(if a < b { 1 } else { 0 }),
                    "<=" => Value::Int(if a <= b { 1 } else { 0 }),
                    ">" => Value::Int(if a > b { 1 } else { 0 }),
                    ">=" => Value::Int(if a >= b { 1 } else { 0 }),
                    _ => return Err(format!("unknown binary op {op}")),
                })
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
                for s in stmts {
                    match s {
                        Stmt::Let(name, e) => {
                            let v = self.eval(e, env)?;
                            if let Some(top) = env.last_mut() {
                                top.insert(name.clone(), v);
                            }
                        }
                        Stmt::Assign(name, e) => {
                            let v = self.eval(e, env)?;
                            Self::assign(env, name, v);
                        }
                        Stmt::While(cond, body) => loop {
                            let cv = self.eval(cond, env)?;
                            if !cv.truthy() {
                                break;
                            }
                            self.eval(body, env)?;
                        },
                        Stmt::Expr(e) => {
                            self.eval(e, env)?;
                        }
                    }
                }
                let result = self.eval(tail, env);
                env.pop();
                result
            }
        }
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

// ---------------------------------------------------------------- Type inference (for codegen)

/// Static type of an expression, given the types of in-scope variables.
/// Used only by the Rust codegen, so it can emit typed Rust with
/// explicit Int->Float promotion. Unknown variables default to Int.
fn type_of(e: &Expr, env: &HashMap<String, Type>, prog: &Program) -> Type {
    match e {
        Expr::Num(_) => Type::Int,
        Expr::Float(_) => Type::Float,
        Expr::Str(_) => Type::Str,
        Expr::Arr(elems) => {
            let inner = elems
                .first()
                .map(|x| type_of(x, env, prog))
                .unwrap_or(Type::Int);
            Type::Arr(Box::new(inner))
        }
        Expr::Var(n) => env.get(n).cloned().unwrap_or(Type::Int),
        Expr::Index(b, _) => match type_of(b, env, prog) {
            Type::Arr(inner) => *inner,
            _ => Type::Int,
        },
        Expr::Call(n, args) => match n.as_str() {
            "len" => Type::Int,
            "sum_arr" => args
                .first()
                .map(|a| match type_of(a, env, prog) {
                    Type::Arr(inner) => *inner,
                    _ => Type::Int,
                })
                .unwrap_or(Type::Int),
            "mean_arr" => Type::Float,
            _ => prog.get(n).map(|d| d.ret.clone()).unwrap_or(Type::Int),
        },
        Expr::Unary(_, x) => type_of(x, env, prog),
        Expr::Bin(op, l, r) => match op.as_str() {
            "<" | "<=" | ">" | ">=" | "==" | "!=" | "&&" | "||" => Type::Int,
            "+" => {
                let lt = type_of(l, env, prog);
                let rt = type_of(r, env, prog);
                if lt == Type::Str || rt == Type::Str {
                    Type::Str
                } else if lt == Type::Float || rt == Type::Float {
                    Type::Float
                } else {
                    Type::Int
                }
            }
            "-" | "*" | "/" => {
                if type_of(l, env, prog) == Type::Float || type_of(r, env, prog) == Type::Float {
                    Type::Float
                } else {
                    Type::Int
                }
            }
            "%" => Type::Int,
            _ => Type::Int,
        },
        Expr::If(_, t, f) => {
            let tt = type_of(t, env, prog);
            let ft = type_of(f, env, prog);
            if tt == Type::Float || ft == Type::Float {
                Type::Float
            } else {
                tt
            }
        }
        Expr::Block(_, tail) => type_of(tail, env, prog),
    }
}

fn is_float_ty(t: &Type) -> bool {
    *t == Type::Float
}

// ---------------------------------------------------------------- Rust codegen

pub fn gen_rust(program: &Program) -> String {
    let mut out = String::new();
    out.push_str("#![allow(dead_code, unused_variables, unused_mut)]\n");
    let mut names: Vec<&FnDef> = program.funcs.values().collect();
    names.sort_by_key(|f| f.name.clone());
    for def in &names {
        let mut env: HashMap<String, Type> = HashMap::new();
        for p in &def.params {
            env.insert(p.name.clone(), p.ty.clone());
        }
        let params: Vec<String> = def
            .params
            .iter()
            .map(|p| format!("{}: {}", p.name, p.ty.rust()))
            .collect();
        let (body, _) = gen_expr(&def.body, &env, program);
        out.push_str(&format!(
            "pub fn {}({}) -> {} {{\n    {}\n}}\n",
            def.name,
            params.join(", "),
            def.ret.rust(),
            body
        ));
    }
    // C-ABI wrappers, one per function that has a numeric return.
    for def in &names {
        let Some(wrapper) = def.wrapper_name() else {
            continue;
        };
        out.push_str(&gen_wrapper(def, &wrapper));
    }
    out
}

/// Generate the C wrapper for one function. String params become
/// (ptr, len), array params become (ptr, len) of the element type.
fn gen_wrapper(def: &FnDef, wrapper: &str) -> String {
    let mut c_params: Vec<String> = Vec::new();
    let mut call_args: Vec<String> = Vec::new();
    for (i, p) in def.params.iter().enumerate() {
        match &p.ty {
            Type::Int => {
                c_params.push(format!("a{i}: i64"));
                call_args.push(format!("a{i}"));
            }
            Type::Float => {
                c_params.push(format!("a{i}: f64"));
                call_args.push(format!("a{i}"));
            }
            Type::Str => {
                c_params.push(format!("a{i}_ptr: *const u8, a{i}_len: usize"));
                call_args.push(format!(
                    "unsafe {{ std::str::from_utf8_unchecked(std::slice::from_raw_parts(a{i}_ptr, a{i}_len)).to_string() }}"
                ));
            }
            Type::Arr(elem) => {
                let et = elem.rust();
                c_params.push(format!("a{i}_ptr: *const {et}, a{i}_len: usize"));
                call_args.push(format!(
                    "unsafe {{ std::slice::from_raw_parts(a{i}_ptr, a{i}_len).to_vec() }}"
                ));
            }
        }
    }
    format!(
        "#[no_mangle]\npub extern \"C\" fn {wrapper}({}) -> {} {{ {}({}) }}\n",
        c_params.join(", "),
        def.ret.rust(),
        def.name,
        call_args.join(", ")
    )
}

/// Generate Rust for an expression, returning (code, static type).
/// `env` maps variable names to their types (params + lets seen so far).
fn gen_expr(e: &Expr, env: &HashMap<String, Type>, prog: &Program) -> (String, Type) {
    match e {
        Expr::Num(n) => (format!("{n}"), Type::Int),
        Expr::Float(x) => (format!("{x:?}"), Type::Float),
        Expr::Str(s) => (format!("{s:?}"), Type::Str),
        Expr::Arr(elems) => {
            if elems.is_empty() {
                return ("Vec::<i64>::new()".into(), Type::Arr(Box::new(Type::Int)));
            }
            let parts: Vec<String> = elems.iter().map(|x| gen_expr(x, env, prog).0).collect();
            let t = type_of(e, env, prog);
            (format!("vec![{}]", parts.join(", ")), t)
        }
        Expr::Var(n) => (n.clone(), env.get(n).cloned().unwrap_or(Type::Int)),
        Expr::Index(b, i) => {
            let (bs, bt) = gen_expr(b, env, prog);
            let (is, _) = gen_expr(i, env, prog);
            let elem = match bt {
                Type::Arr(inner) => *inner,
                _ => Type::Int,
            };
            (format!("{bs}[{is} as usize]"), elem)
        }
        Expr::Call(n, args) => {
            if n == "len" {
                let (a, _) = gen_expr(&args[0], env, prog);
                return (format!("({a}.len() as i64)"), Type::Int);
            }
            if n == "sum_arr" {
                let (a, at) = gen_expr(&args[0], env, prog);
                let elem = match at {
                    Type::Arr(inner) => *inner,
                    _ => Type::Int,
                };
                return match elem {
                    Type::Float => (format!("({a}.iter().sum::<f64>())"), Type::Float),
                    _ => (format!("({a}.iter().sum::<i64>())"), Type::Int),
                };
            }
            if n == "mean_arr" {
                let (a, _) = gen_expr(&args[0], env, prog);
                return (
                    format!("({a}.iter().map(|x| *x as f64).sum::<f64>() / {a}.len() as f64)"),
                    Type::Float,
                );
            }
            let def = prog.get(n);
            let mut parts: Vec<String> = Vec::new();
            for (i, a) in args.iter().enumerate() {
                let (code, at) = gen_expr(a, env, prog);
                let want = def.and_then(|d| d.params.get(i).map(|p| p.ty.clone()));
                let code = match (want, at) {
                    (Some(Type::Float), Type::Int) => format!("({code} as f64)"),
                    (Some(Type::Int), Type::Float) => format!("({code} as i64)"),
                    _ => code,
                };
                parts.push(code);
            }
            let ret = def.map(|d| d.ret.clone()).unwrap_or(Type::Int);
            (format!("{}({})", n, parts.join(", ")), ret)
        }
        Expr::Bin(op, l, r) => {
            let (ls, lt) = gen_expr(l, env, prog);
            let (rs, rt) = gen_expr(r, env, prog);
            let t = type_of(e, env, prog);
            match op.as_str() {
                "+" if lt == Type::Str || rt == Type::Str => {
                    (format!("format!(\"{{}}{{}}\", {ls}, {rs})"), Type::Str)
                }
                "&&" => (format!("(({ls} != 0 && {rs} != 0) as i64)"), Type::Int),
                "||" => (format!("(({ls} != 0 || {rs} != 0) as i64)"), Type::Int),
                _ => {
                    let float_ctx = is_float_ty(&lt) || is_float_ty(&rt);
                    let (l2, r2) = if float_ctx {
                        (
                            if is_float_ty(&lt) {
                                ls
                            } else {
                                format!("({ls} as f64)")
                            },
                            if is_float_ty(&rt) {
                                rs
                            } else {
                                format!("({rs} as f64)")
                            },
                        )
                    } else {
                        (ls, rs)
                    };
                    let code = match op.as_str() {
                        "+" => format!("({l2} + {r2})"),
                        "-" => format!("({l2} - {r2})"),
                        "*" => format!("({l2} * {r2})"),
                        "/" => format!("({l2} / {r2})"),
                        "%" => format!("({l2} % {r2})"),
                        "<" => format!("(({l2} < {r2}) as i64)"),
                        "<=" => format!("(({l2} <= {r2}) as i64)"),
                        ">" => format!("(({l2} > {r2}) as i64)"),
                        ">=" => format!("(({l2} >= {r2}) as i64)"),
                        "==" => format!("(({l2} == {r2}) as i64)"),
                        "!=" => format!("(({l2} != {r2}) as i64)"),
                        _ => format!("({l2} + {r2})"),
                    };
                    (code, t)
                }
            }
        }
        Expr::Unary(op, x) => {
            let (xs, xt) = gen_expr(x, env, prog);
            match op.as_str() {
                "-" => (format!("(-{xs})"), xt),
                "!" => {
                    if is_float_ty(&xt) {
                        (format!("(({xs} == 0.0) as i64)"), Type::Int)
                    } else {
                        (format!("(({xs} == 0) as i64)"), Type::Int)
                    }
                }
                _ => (xs, xt),
            }
        }
        Expr::If(c, t, f) => {
            let (cs, ct) = gen_expr(c, env, prog);
            let cond = if is_float_ty(&ct) {
                format!("({cs} != 0.0)")
            } else {
                format!("({cs} != 0)")
            };
            let (ts, tt) = gen_expr(t, env, prog);
            let (fs, ft) = gen_expr(f, env, prog);
            let want_float = is_float_ty(&tt) || is_float_ty(&ft);
            let ts = if want_float && !is_float_ty(&tt) {
                format!("({ts} as f64)")
            } else {
                ts
            };
            let fs = if want_float && !is_float_ty(&ft) {
                format!("({fs} as f64)")
            } else {
                fs
            };
            let ty = if want_float { Type::Float } else { tt };
            (format!("if {cond} {{ {ts} }} else {{ {fs} }}"), ty)
        }
        Expr::Block(stmts, tail) => {
            let mut s = String::from("{ ");
            let mut env2 = env.clone();
            for st in stmts {
                match st {
                    Stmt::Let(n, e) => {
                        let (code, ty) = gen_expr(e, &env2, prog);
                        env2.insert(n.clone(), ty);
                        s.push_str(&format!("let mut {n} = {code}; "));
                    }
                    Stmt::Assign(n, e) => {
                        let (code, ty) = gen_expr(e, &env2, prog);
                        let want = env2.get(n).cloned();
                        let code = match (want, ty) {
                            (Some(Type::Float), Type::Int) => format!("({code} as f64)"),
                            _ => code,
                        };
                        s.push_str(&format!("{n} = {code}; "));
                    }
                    Stmt::While(c, b) => {
                        let (cs, ct) = gen_expr(c, &env2, prog);
                        let cond = if is_float_ty(&ct) {
                            format!("({cs} != 0.0)")
                        } else {
                            format!("({cs} != 0)")
                        };
                        let body = gen_block_body(b, &env2, prog);
                        s.push_str(&format!("while {cond} {body} "));
                    }
                    Stmt::Expr(e) => {
                        let (code, _) = gen_expr(e, &env2, prog);
                        s.push_str(&format!("{code}; "));
                    }
                }
            }
            let (tail_code, tail_ty) = gen_expr(tail, &env2, prog);
            s.push_str(&tail_code);
            s.push_str(" }");
            (s, tail_ty)
        }
    }
}

/// Generate a while-body block as `{ ...; }` (returns `()` in Rust).
fn gen_block_body(b: &Expr, env: &HashMap<String, Type>, prog: &Program) -> String {
    match b {
        Expr::Block(stmts, tail) => {
            let mut s = String::from("{ ");
            let mut env2 = env.clone();
            for st in stmts {
                match st {
                    Stmt::Let(n, e) => {
                        let (code, ty) = gen_expr(e, &env2, prog);
                        env2.insert(n.clone(), ty);
                        s.push_str(&format!("let mut {n} = {code}; "));
                    }
                    Stmt::Assign(n, e) => {
                        let (code, ty) = gen_expr(e, &env2, prog);
                        let want = env2.get(n).cloned();
                        let code = match (want, ty) {
                            (Some(Type::Float), Type::Int) => format!("({code} as f64)"),
                            _ => code,
                        };
                        s.push_str(&format!("{n} = {code}; "));
                    }
                    Stmt::While(c, b2) => {
                        let (cs, ct) = gen_expr(c, &env2, prog);
                        let cond = if is_float_ty(&ct) {
                            format!("({cs} != 0.0)")
                        } else {
                            format!("({cs} != 0)")
                        };
                        let body = gen_block_body(b2, &env2, prog);
                        s.push_str(&format!("while {cond} {body} "));
                    }
                    Stmt::Expr(e) => {
                        let (code, _) = gen_expr(e, &env2, prog);
                        s.push_str(&format!("{code}; "));
                    }
                }
            }
            let (tail_code, _) = gen_expr(tail, &env2, prog);
            s.push_str(&format!("{tail_code}; }}"));
            s
        }
        other => {
            let (code, _) = gen_expr(other, env, prog);
            format!("{{ {code}; }}")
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
        // v0.2 removed is_prime(104729) from the default profile set
        // because the recursive is_prime_from overflowed the 2 MiB
        // stack of debug test threads. v0.3 makes is_prime iterative,
        // so this is cheap, and the recursive helper is exercised
        // separately on a 64 MiB stack below.
        let p = parse_program(DEFAULT_PROGRAM).unwrap();
        let mut it = Interp::new(&p);
        assert_eq!(it.call("is_prime", &[104729]).unwrap(), 1);
        assert_eq!(it.call("is_prime", &[104730]).unwrap(), 0);
    }

    #[test]
    fn deep_recursion_on_big_stack() {
        // The recursive helper still recurses ~324 levels for a
        // large prime. On a 64 MiB stack it completes; that is the
        // fix for deep recursion in tests/profiling.
        let v = run_big_stack(|| {
            let p = parse_program(DEFAULT_PROGRAM).unwrap();
            let mut it = Interp::new(&p);
            it.call("is_prime_from", &[104729, 2]).unwrap()
        });
        assert_eq!(v, 1);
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
        // float literal + int promotion in a one-off program
        let v = run(
            "fn f(x: float) -> float = x * 2.0 + 1",
            "f",
            &[Value::Float(3.5)],
        );
        assert_eq!(v, Value::Float(8.0));
        let v = run("fn g(n) = n / 2.0", "g", &[Value::Int(7)]);
        assert_eq!(v, Value::Float(3.5));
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
        assert_eq!(
            it.call_value(
                "arr_total",
                &[Value::Arr(vec![
                    Value::Int(1),
                    Value::Int(2),
                    Value::Int(3)
                ])]
            )
            .unwrap(),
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
            &[Value::Arr(vec![Value::Int(10), Value::Int(20)])],
        );
        assert_eq!(v, Value::Int(12));
    }

    #[test]
    fn arity_three_and_four() {
        let v = run(
            "fn add3(a, b, c) = a + b + c",
            "add3",
            &[Value::Int(1), Value::Int(2), Value::Int(3)],
        );
        assert_eq!(v, Value::Int(6));
        let v = run(
            "fn add4(a, b, c, d) = a + b + c + d",
            "add4",
            &[Value::Int(1), Value::Int(2), Value::Int(3), Value::Int(4)],
        );
        assert_eq!(v, Value::Int(10));
    }
}
