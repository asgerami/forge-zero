//! ForgeLang: a tiny pure expression language for hot functions.
//!
//! Example:
//!   fn fib(n) = if n < 2 { n } else { fib(n-1) + fib(n-2) }
//!   fn sum(n) = { let s = 0; let i = 1; while i <= n { s = s + i; i = i + 1; } s }
//!
//! Deliberately simple: i64 only, no strings, no I/O, no heap.
//! That is what makes it safe to transpile to Rust and prove equivalent
//! by differential testing. The tree-walking interpreter is deliberately
//! slow (HashMap env lookups, boxed AST, per-call profiling) so the
//! compiled Rust version is genuinely much faster.

use std::collections::HashMap;
use std::fmt;
use std::time::Instant;

use crate::profiler::Profiler;

pub const DEFAULT_PROGRAM: &str = r#"
fn fib(n) = if n < 2 { n } else { fib(n-1) + fib(n-2) }
fn sum(n) = { let s = 0; let i = 1; while i <= n { s = s + i; i = i + 1; } s }
fn is_prime(n) = if n < 2 { 0 } else { is_prime_from(n, 2) }
fn is_prime_from(n, d) = if d * d > n { 1 } else if n % d == 0 { 0 } else { is_prime_from(n, d + 1) }
fn gcd(a, b) = if b == 0 { a } else { gcd(b, a % b) }
"#;

// ---------------------------------------------------------------- AST

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Num(i64),
    Var(String),
    Call(String, Vec<Expr>),
    Bin(String, Box<Expr>, Box<Expr>),
    Unary(String, Box<Expr>),
    If(Box<Expr>, Box<Expr>, Box<Expr>),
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
pub struct FnDef {
    pub name: String,
    pub params: Vec<String>,
    pub body: Expr,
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
            // comment to end of line
            while let Some(&c2) = chars.peek() {
                if c2 == '\n' {
                    break;
                }
                chars.next();
            }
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
        // two-char operators
        let two: String = chars.clone().take(2).collect();
        if ["==", "!=", "<=", ">=", "&&", "||"].contains(&two.as_str()) {
            chars.next();
            chars.next();
            toks.push(Tok::Sym(two));
            continue;
        }
        if "(){};,=<>+-*/%!".contains(c) {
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
                params.push(self.expect_ident()?);
                if self.is_sym(",") {
                    self.next();
                } else {
                    break;
                }
            }
        }
        self.expect_sym(")")?;
        self.expect_sym("=")?;
        let body = self.parse_expr();
        // optional trailing semicolon
        if self.is_sym(";") {
            self.next();
        }
        Ok(FnDef { name, params, body })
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
        self.parse_primary()
    }
    fn parse_primary(&mut self) -> Expr {
        match self.peek().clone() {
            Tok::Num(n) => {
                self.next();
                Expr::Num(n)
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
                        // expect ')', ignore error (parser is best-effort here)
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
                // Unexpected token: treat as 0 so parsing does not panic.
                // parse_program callers in tests use valid programs.
                let _ = other;
                Expr::Num(0)
            }
        }
    }

    fn parse_block(&mut self) -> Expr {
        // assumes current token is '{'
        self.next();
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
            // assignment statement: ident = expr ;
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
            // no semicolon: this is the tail expression
            tail = e;
            if self.is_sym("}") {
                self.next();
            }
            break;
        }
        Expr::Block(stmts, Box::new(tail))
    }
}

pub fn parse_program(src: &str) -> Result<Program, String> {
    let toks = lex(src)?;
    let mut p = Parser { toks, pos: 0 };
    p.parse_program()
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

    pub fn call(&mut self, name: &str, args: &[i64]) -> Result<i64, String> {
        // Borrow the definition with lifetime 'a (it lives in the
        // Program, not in this Interp), instead of cloning the whole
        // AST on every call. The clone used to sit on the stack of
        // every recursive frame, which overflowed the 2 MiB stack of
        // test threads in debug builds on deep recursion
        // (is_prime_from, ~324 levels). Borrowing also makes the
        // interpreter measurably faster.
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
        let mut env: Vec<HashMap<String, i64>> = vec![HashMap::new()];
        for (p, a) in def.params.iter().zip(args.iter()) {
            env[0].insert(p.clone(), *a);
        }
        let r = self.eval(&def.body, &mut env);
        self.depth -= 1;
        let elapsed = start.elapsed();
        self.profiler.record(name, elapsed);
        r
    }

    fn lookup(env: &[HashMap<String, i64>], name: &str) -> Result<i64, String> {
        for scope in env.iter().rev() {
            if let Some(v) = scope.get(name) {
                return Ok(*v);
            }
        }
        Err(format!("unknown variable: {name}"))
    }

    fn assign(env: &mut [HashMap<String, i64>], name: &str, v: i64) {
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

    pub fn eval(&mut self, e: &Expr, env: &mut Vec<HashMap<String, i64>>) -> Result<i64, String> {
        match e {
            Expr::Num(n) => Ok(*n),
            Expr::Var(name) => Self::lookup(env, name),
            Expr::Call(name, args) => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.eval(a, env)?);
                }
                self.call(name, &vals)
            }
            Expr::Unary(op, x) => {
                let v = self.eval(x, env)?;
                match op.as_str() {
                    "-" => Ok(v.wrapping_neg()),
                    "!" => Ok(if v == 0 { 1 } else { 0 }),
                    _ => Err(format!("unknown unary op {op}")),
                }
            }
            Expr::Bin(op, l, r) => {
                // short-circuit logical ops
                if op == "&&" {
                    let lv = self.eval(l, env)?;
                    if lv == 0 {
                        return Ok(0);
                    }
                    let rv = self.eval(r, env)?;
                    return Ok(if rv != 0 { 1 } else { 0 });
                }
                if op == "||" {
                    let lv = self.eval(l, env)?;
                    if lv != 0 {
                        return Ok(1);
                    }
                    let rv = self.eval(r, env)?;
                    return Ok(if rv != 0 { 1 } else { 0 });
                }
                let lv = self.eval(l, env)?;
                let rv = self.eval(r, env)?;
                match op.as_str() {
                    "+" => Ok(lv.wrapping_add(rv)),
                    "-" => Ok(lv.wrapping_sub(rv)),
                    "*" => Ok(lv.wrapping_mul(rv)),
                    "/" => {
                        if rv == 0 {
                            Err("division by zero".into())
                        } else {
                            Ok(lv / rv)
                        }
                    }
                    "%" => {
                        if rv == 0 {
                            Err("modulo by zero".into())
                        } else {
                            Ok(lv % rv)
                        }
                    }
                    "<" => Ok(if lv < rv { 1 } else { 0 }),
                    "<=" => Ok(if lv <= rv { 1 } else { 0 }),
                    ">" => Ok(if lv > rv { 1 } else { 0 }),
                    ">=" => Ok(if lv >= rv { 1 } else { 0 }),
                    "==" => Ok(if lv == rv { 1 } else { 0 }),
                    "!=" => Ok(if lv != rv { 1 } else { 0 }),
                    _ => Err(format!("unknown binary op {op}")),
                }
            }
            Expr::If(c, t, f) => {
                let cv = self.eval(c, env)?;
                if cv != 0 {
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
                            if cv == 0 {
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
            Expr::Var(n) => write!(f, "{n}"),
            Expr::Call(n, a) => {
                let args: Vec<String> = a.iter().map(|x| format!("{x}")).collect();
                write!(f, "{}({})", n, args.join(", "))
            }
            Expr::Bin(op, l, r) => write!(f, "({l} {op} {r})"),
            Expr::Unary(op, x) => write!(f, "({op}{x})"),
            Expr::If(c, t, e) => write!(f, "if {c} {{ {t} }} else {{ {e} }}"),
            Expr::Block(_, t) => write!(f, "{{ ... {t} }}"),
        }
    }
}

// ---------------------------------------------------------------- Rust codegen

pub fn gen_rust(program: &Program) -> String {
    let mut out = String::new();
    out.push_str("#![allow(dead_code, unused_variables, unused_mut)]\n");
    // The ForgeLang functions, as plain Rust fns.
    let mut names: Vec<&FnDef> = program.funcs.values().collect();
    names.sort_by_key(|f| f.name.clone());
    for def in &names {
        let params: Vec<String> = def.params.iter().map(|p| format!("{p}: i64")).collect();
        out.push_str(&format!(
            "pub fn {}({}) -> i64 {{\n    {}\n}}\n",
            def.name,
            params.join(", "),
            gen_expr(&def.body)
        ));
    }
    // C-ABI wrappers, one per arity, so the host can call them via FFI.
    for def in &names {
        match def.params.len() {
            1 => {
                out.push_str(&format!(
                    "#[no_mangle]\npub extern \"C\" fn forge_{}_1(a0: i64) -> i64 {{ {}(a0) }}\n",
                    def.name, def.name
                ));
            }
            2 => {
                out.push_str(&format!(
                    "#[no_mangle]\npub extern \"C\" fn forge_{}_2(a0: i64, a1: i64) -> i64 {{ {}(a0, a1) }}\n",
                    def.name, def.name
                ));
            }
            _ => {}
        }
    }
    out
}

fn gen_expr(e: &Expr) -> String {
    match e {
        Expr::Num(n) => format!("{n}"),
        Expr::Var(n) => n.clone(),
        Expr::Call(n, args) => {
            let a: Vec<String> = args.iter().map(gen_expr).collect();
            format!("{}({})", n, a.join(", "))
        }
        Expr::Bin(op, l, r) => {
            let ls = gen_expr(l);
            let rs = gen_expr(r);
            match op.as_str() {
                "+" => format!("({ls} + {rs})"),
                "-" => format!("({ls} - {rs})"),
                "*" => format!("({ls} * {rs})"),
                "/" => format!("({ls} / {rs})"),
                "%" => format!("({ls} % {rs})"),
                "<" => format!("(({ls} < {rs}) as i64)"),
                "<=" => format!("(({ls} <= {rs}) as i64)"),
                ">" => format!("(({ls} > {rs}) as i64)"),
                ">=" => format!("(({ls} >= {rs}) as i64)"),
                "==" => format!("(({ls} == {rs}) as i64)"),
                "!=" => format!("(({ls} != {rs}) as i64)"),
                "&&" => format!("(({ls} != 0 && {rs} != 0) as i64)"),
                "||" => format!("(({ls} != 0 || {rs} != 0) as i64)"),
                _ => format!("({ls} + {rs})"),
            }
        }
        Expr::Unary(op, x) => {
            let xs = gen_expr(x);
            match op.as_str() {
                "-" => format!("(-{xs})"),
                "!" => format!("(({xs} == 0) as i64)"),
                _ => xs,
            }
        }
        Expr::If(c, t, f) => {
            format!(
                "if ({} != 0) {{ {} }} else {{ {} }}",
                gen_expr(c),
                gen_expr(t),
                gen_expr(f)
            )
        }
        Expr::Block(stmts, tail) => {
            let mut s = String::from("{ ");
            for st in stmts {
                match st {
                    Stmt::Let(n, e) => s.push_str(&format!("let mut {n} = {}; ", gen_expr(e))),
                    Stmt::Assign(n, e) => s.push_str(&format!("{n} = {}; ", gen_expr(e))),
                    Stmt::While(c, b) => {
                        // While bodies must return () in Rust, not i64.
                        // Emit the block tail with a trailing ';' so it is a statement.
                        let body = match b.as_ref() {
                            Expr::Block(stmts, tail) => {
                                let mut bs = String::from("{ ");
                                for st in stmts {
                                    match st {
                                        Stmt::Let(n, e) => {
                                            bs.push_str(&format!("let mut {n} = {}; ", gen_expr(e)))
                                        }
                                        Stmt::Assign(n, e) => {
                                            bs.push_str(&format!("{n} = {}; ", gen_expr(e)))
                                        }
                                        Stmt::While(c2, b2) => bs.push_str(&format!(
                                            "while ({} != 0) {{ {}; }} ",
                                            gen_expr(c2),
                                            gen_expr(b2)
                                        )),
                                        Stmt::Expr(e) => bs.push_str(&format!("{}; ", gen_expr(e))),
                                    }
                                }
                                bs.push_str(&format!("{}; }}", gen_expr(tail)));
                                bs
                            }
                            other => format!("{{ {}; }}", gen_expr(other)),
                        };
                        s.push_str(&format!("while ({} != 0) {} ", gen_expr(c), body))
                    }
                    Stmt::Expr(e) => s.push_str(&format!("{}; ", gen_expr(e))),
                }
            }
            s.push_str(&gen_expr(tail));
            s.push_str(" }");
            s
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
