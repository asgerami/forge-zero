//! Forge Zero CLI: `forge run|bench|profile|optimize|demo|serve`
//!
//! Single binary, local only, no cloud, no network.

mod app;
mod caps;
mod cases;
mod codegen;
mod eval;
mod kv;
mod lang;
mod mcp;
mod optimizer;
mod profiler;
mod sandbox;
mod watch;

use std::io::Write;
use std::time::Instant;

use clap::{Parser, Subcommand};
use serde_json::json;

use app::ForgeApp;
use lang::Value;
use optimizer::fmt_ns;

#[derive(Parser)]
#[command(
    name = "forge",
    version,
    about = "Forge Zero: a local sandbox where AI agents run code safely, and hot functions get compiled after a proof"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Run a WASM guest (.wat/.wasm) in the sandbox
    Run {
        file: String,
        #[arg(long, default_value_t = 1_000_000)]
        fuel: u64,
        #[arg(long, default_value_t = 16)]
        memory: usize,
        /// Use the persistent string KV store (.forge/kv.json) instead of in-memory KV
        #[arg(long)]
        persistent_kv: bool,
        /// Capability manifest (JSON). Without it: no fs, no network, no env.
        #[arg(long)]
        caps: Option<String>,
        /// Run the guest once per case in a cases file, report pass/fail.
        /// Cases seed the guest's KV: arg i at key i, arg count at key 100.
        #[arg(long)]
        cases: Option<String>,
    },
    /// Run several WASM guests in one process, each in its own sandbox
    RunMulti {
        files: Vec<String>,
        #[arg(long, default_value_t = 1_000_000)]
        fuel: u64,
        #[arg(long, default_value_t = 16)]
        memory: usize,
        /// Capability manifest (JSON), applied to every guest.
        #[arg(long)]
        caps: Option<String>,
    },
    /// Persistent string KV store (.forge/kv.json, or $FORGE_KV_PATH)
    Kv {
        #[command(subcommand)]
        command: KvCommands,
    },
    /// Watch a ForgeLang file, profile it, auto-optimize hot functions on change
    Watch {
        file: String,
        /// Run one profile-optimize cycle and exit (for testing)
        #[arg(long)]
        once: bool,
    },
    /// Benchmark interpreter vs optimized for fib/sum/is_prime
    Bench,
    /// Profile the built-in ForgeLang functions
    Profile {
        #[arg(long)]
        file: Option<String>,
    },
    /// Prove then hot-swap one function to compiled Rust
    Optimize {
        #[arg(long = "fn")]
        function: String,
        #[arg(long)]
        file: Option<String>,
    },
    /// One-command end-to-end demo
    Demo,
    /// Define, test and (when hot) optimize ForgeLang functions in one step
    ///
    /// Example: forge eval -e 'fn sq(n: int) -> int = n * n' --args '[7]'
    Eval {
        /// ForgeLang source file (or use -e)
        file: Option<String>,
        /// Inline ForgeLang source
        #[arg(short = 'e', long = "expr")]
        source: Option<String>,
        /// Function to run (default: the source's entry function)
        #[arg(long = "fn")]
        function: Option<String>,
        /// Arguments for one call, as a JSON array, e.g. '[[1,2,3], "x"]'
        #[arg(long)]
        args: Option<String>,
        /// Test cases: JSON file with [{"args": [...], "expect": ...}] or {"cases": [...]}
        #[arg(long)]
        cases: Option<String>,
        /// auto (compile when hot and cases pass), always, never
        #[arg(long, default_value = "auto")]
        optimize: String,
        #[arg(long)]
        max_steps: Option<u64>,
        #[arg(long)]
        timeout_ms: Option<u64>,
        #[arg(long)]
        seed: Option<u64>,
        /// Print the full JSON result (what forge_eval returns over MCP)
        #[arg(long)]
        json: bool,
    },
    /// MCP server over stdio (JSON-RPC 2.0)
    Serve,
}

#[derive(Subcommand)]
enum KvCommands {
    /// Set a persistent string KV pair
    Set { key: String, value: String },
    /// Get a persistent string KV value (exit 1 if missing)
    Get { key: String },
    /// Set a persistent numeric KV pair (i32 key and value)
    SetNum { key: i32, value: i32 },
    /// Get a persistent numeric KV value (exit 1 if missing)
    GetNum { key: i32 },
    /// List all persistent KV pairs (strings, then numbers)
    List,
}

#[derive(Debug, Clone)]
pub struct BenchRow {
    pub function: String,
    pub bench_arg: Vec<Value>,
    pub before_ns: u128,
    pub after_ns: u128,
    /// Hand-written Rust, same algorithm as the ForgeLang function.
    pub hand_ns: u128,
    pub speedup: f64,
    pub swapped: bool,
    pub tested: usize,
    /// Set when optimization could not run at all (e.g. rustc missing),
    /// so before/after are meaningless and must not be printed as 0 ns.
    pub error: Option<String>,
}

// ---------------------------------------------------------------------------
// Hand-written Rust baselines (same algorithm as the ForgeLang versions).
// These are what a human would write in Rust for the same job: recursive
// fib, loop sum, trial-division prime test. Comparing Forge-optimized
// against them shows whether the generated code is as good as
// hand-written Rust for the same algorithm -- not whether Forge
// invented a better algorithm (it does not; that would be a different
// claim and an unfair one).

fn hand_fib(n: i64) -> i64 {
    if n < 2 {
        n
    } else {
        hand_fib(n - 1) + hand_fib(n - 2)
    }
}

fn hand_sum(n: i64) -> i64 {
    let mut s = 0;
    let mut i = 1;
    while i <= n {
        s += i;
        i += 1;
    }
    s
}

fn hand_is_prime_from(n: i64, d: i64) -> i64 {
    if d * d > n {
        1
    } else if n % d == 0 {
        0
    } else {
        hand_is_prime_from(n, d + 1)
    }
}

fn hand_is_prime(n: i64) -> i64 {
    if n < 2 {
        0
    } else {
        hand_is_prime_from(n, 2)
    }
}

fn hand_float_sum(n: i64) -> f64 {
    let mut s = 0.0f64;
    let mut i = 1;
    while i <= n {
        s += i as f64;
        i += 1;
    }
    s
}

fn hand_float_mean(a: i64, b: i64, c: i64, d: i64) -> f64 {
    (a + b + c + d) as f64 / 4.0
}

fn hand_str_len(s: &str) -> i64 {
    s.len() as i64
}

fn hand_concat_len(a: &str, b: &str) -> i64 {
    format!("{a}{b}").len() as i64
}

fn hand_arr_total(a: &[i64]) -> i64 {
    a.iter().sum()
}

fn hand_arr_mean(a: &[f64]) -> f64 {
    a.iter().sum::<f64>() / a.len() as f64
}

fn hand_arr_sum_n(n: i64) -> i64 {
    let a = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
    let mut s = 0;
    let mut i = 0;
    while i < n {
        s += a[i as usize];
        i += 1;
    }
    s
}

/// Compact arg list for tables: "10, 20, 30, 40" or "[1, 2, 3, …]".
/// Long array/string args are truncated so the bench table stays
/// aligned; the full values are in the JSON output.
pub fn fmt_args(args: &[Value]) -> String {
    let s = args
        .iter()
        .map(|v| format!("{v}"))
        .collect::<Vec<_>>()
        .join(", ");
    if s.chars().count() > 20 {
        format!("{}…", s.chars().take(19).collect::<String>())
    } else {
        s
    }
}

pub use eval::value_to_json;

fn hand_call(name: &str, arg: &[Value]) -> Value {
    match (name, arg) {
        ("fib", [Value::Int(a)]) => Value::Int(hand_fib(*a)),
        ("sum", [Value::Int(a)]) => Value::Int(hand_sum(*a)),
        ("is_prime", [Value::Int(a)]) => Value::Int(hand_is_prime(*a)),
        ("float_sum", [Value::Int(a)]) => Value::Float(hand_float_sum(*a)),
        ("float_mean", [Value::Int(a), Value::Int(b), Value::Int(c), Value::Int(d)]) => {
            Value::Float(hand_float_mean(*a, *b, *c, *d))
        }
        ("str_len", [Value::Str(a)]) => Value::Int(hand_str_len(a)),
        ("concat_len", [Value::Str(a), Value::Str(b)]) => Value::Int(hand_concat_len(a, b)),
        ("arr_total", [Value::Arr(a)]) => Value::Int(hand_arr_total(
            &a.iter()
                .map(|v| v.as_int().unwrap_or(0))
                .collect::<Vec<_>>(),
        )),
        ("arr_mean", [Value::Arr(a)]) => Value::Float(hand_arr_mean(
            &a.iter()
                .map(|v| v.as_float().unwrap_or(0.0))
                .collect::<Vec<_>>(),
        )),
        ("arr_sum_n", [Value::Int(a)]) => Value::Int(hand_arr_sum_n(*a)),
        _ => Value::Int(0),
    }
}

fn time_hand(name: &str, arg: &[Value], reps: usize) -> u128 {
    let start = Instant::now();
    for _ in 0..reps {
        let _ = hand_call(name, arg);
    }
    start.elapsed().as_nanos() / reps as u128
}

fn time_interp(app: &ForgeApp, name: &str, arg: &[Value], reps: usize) -> u128 {
    let mut interp = lang::Interp::new(&app.program);
    let start = Instant::now();
    for _ in 0..reps {
        let _ = interp.call_value(name, arg);
    }
    start.elapsed().as_nanos() / reps as u128
}

fn time_opt(app: &ForgeApp, name: &str, arg: &[Value], reps: usize) -> u128 {
    let start = Instant::now();
    for _ in 0..reps {
        let _ = app.registry.call_value(name, arg);
    }
    start.elapsed().as_nanos() / reps as u128
}

fn bench_one(app: &mut ForgeApp, name: &str) -> BenchRow {
    let bench_arg = optimizer::bench_arg_for(name);
    let swapped = app.is_optimized(name);
    let hand = time_hand(name, &bench_arg, 1000);
    if !swapped {
        match app.optimize(name) {
            Ok(rep) => {
                return BenchRow {
                    function: name.to_string(),
                    bench_arg,
                    before_ns: rep.before_ns_per_call,
                    after_ns: rep.after_ns_per_call,
                    hand_ns: hand,
                    speedup: rep.speedup,
                    swapped: rep.swapped,
                    tested: rep.tested,
                    error: None,
                };
            }
            Err(e) => {
                eprintln!("optimize {name} failed: {e}");
                if e.contains("rustc") {
                    eprintln!("hint: self-optimization needs rustc on PATH (install Rust); sandbox, profiler and hand-written bench still work");
                }
                return BenchRow {
                    function: name.to_string(),
                    bench_arg,
                    before_ns: 0,
                    after_ns: 0,
                    hand_ns: hand,
                    speedup: 0.0,
                    swapped: false,
                    tested: 0,
                    error: Some(e),
                };
            }
        }
    }
    let reps_interp = if name == "fib" { 3 } else { 20 };
    let before = time_interp(app, name, &bench_arg, reps_interp);
    let after = time_opt(app, name, &bench_arg, 1000);
    let speedup = if after == 0 {
        f64::INFINITY
    } else {
        before as f64 / after as f64
    };
    BenchRow {
        function: name.to_string(),
        bench_arg,
        before_ns: before,
        after_ns: after,
        hand_ns: hand,
        speedup,
        swapped,
        tested: 0,
        error: None,
    }
}

pub fn bench_all(app: &mut ForgeApp) -> Vec<BenchRow> {
    [
        "fib",
        "sum",
        "is_prime",
        "float_sum",
        "float_mean",
        "str_len",
        "concat_len",
        "arr_total",
        "arr_mean",
        "arr_sum_n",
    ]
    .iter()
    .map(|n| bench_one(app, n))
    .collect()
}

pub fn bench_json(app: &mut ForgeApp) -> serde_json::Value {
    let rows = bench_all(app);
    let out: Vec<serde_json::Value> = rows
        .iter()
        .map(|r| {
            json!({
                "function": r.function, "bench_arg": r.bench_arg.iter().map(value_to_json).collect::<Vec<_>>(),
                "before_ns_per_call": r.before_ns, "after_ns_per_call": r.after_ns,
                "hand_ns_per_call": r.hand_ns,
                "before": fmt_ns(r.before_ns), "after": fmt_ns(r.after_ns),
                "hand_written": fmt_ns(r.hand_ns),
                "opt_vs_hand": if r.hand_ns == 0 { 0.0 } else { r.after_ns as f64 / r.hand_ns as f64 },
                "speedup": r.speedup, "swapped": r.swapped, "proof_tested": r.tested, "error": r.error,
            })
        })
        .collect();
    json!({"bench": out})
}

fn print_bench_table(rows: &[BenchRow]) {
    println!(
        "{:<10} {:<22} {:>12} {:>12} {:>12} {:>9} {:>10}",
        "function", "arg", "interpreted", "optimized", "hand-written", "speedup", "opt/hand"
    );
    for r in rows {
        if let Some(err) = &r.error {
            println!(
                "{:<10} {:<22} {:>12} {:>12} {:>12} {:>9} {:>10}",
                r.function,
                fmt_args(&r.bench_arg),
                "n/a",
                "n/a",
                fmt_ns(r.hand_ns),
                "n/a",
                "n/a"
            );
            println!("  optimized unavailable for {}: {}", r.function, err);
            continue;
        }
        let opt_vs_hand = if r.hand_ns == 0 {
            f64::NAN
        } else {
            r.after_ns as f64 / r.hand_ns as f64
        };
        println!(
            "{:<10} {:<22} {:>12} {:>12} {:>12} {:>8.1}x {:>9.2}x",
            r.function,
            fmt_args(&r.bench_arg),
            fmt_ns(r.before_ns),
            fmt_ns(r.after_ns),
            fmt_ns(r.hand_ns),
            r.speedup,
            opt_vs_hand
        );
    }
    println!("hand-written = same algorithm, written by hand in Rust, with no limits. Compiled ForgeLang counts every call and loop");
    println!("iteration against its step budget (so it cannot hang, and so the proof can compare step counts), which costs");
    println!("a few ns per step and blocks some loop optimizations: opt/hand is the price of that guarantee.");
    if rows.iter().any(|r| r.error.is_some()) {
        println!("note: optimized column is n/a when self-optimization cannot run (e.g. rustc not on PATH). Install Rust to enable `forge optimize`; sandbox, profiler and hand-written bench still work.");
    }
}

fn load_app(file: &Option<String>) -> ForgeApp {
    match file {
        Some(p) => match std::fs::read_to_string(p) {
            Ok(src) => ForgeApp::from_source(&src),
            Err(e) => {
                eprintln!("cannot read {p}: {e}, using built-in program");
                ForgeApp::new()
            }
        },
        None => ForgeApp::new(),
    }
}

const HELLO_WAT: &str = r#"
(module
  (import "host" "log" (func $log (param i32)))
  (import "host" "kv_put" (func $put (param i32 i32)))
  (import "host" "kv_get" (func $get (param i32) (result i32)))
  (func (export "main") (result i32)
    (call $log (i32.const 42))
    (call $put (i32.const 3) (i32.const 99))
    (call $get (i32.const 3))))
"#;

const LOOP_BOMB_WAT: &str =
    r#"(module (func (export "main") (result i32) (loop $l (br $l)) (i32.const 0)))"#;

fn run_demo() {
    println!(
        "Forge Zero {} -- safe code runner for agents, with proven self-optimization",
        env!("CARGO_PKG_VERSION")
    );
    println!("Local only. Single binary. No cloud. No network.");
    println!();
    println!("== 1. WASM sandbox ==");
    let wasm = wat::parse_str(HELLO_WAT).expect("hello wat parses");
    match sandbox::run_wasm_bytes(&wasm, 1_000_000, 16) {
        Ok(out) => {
            println!(
                "guest hello: result={} export={} boot={:.2} ms fuel_used={}/{} logs={:?} kv={:?}",
                out.result,
                out.export,
                out.boot_ms,
                out.fuel_used,
                out.fuel_limit,
                out.logs,
                out.kv
            );
        }
        Err(e) => println!("guest hello failed: {e}"),
    }
    if std::path::Path::new("examples/hello.wat").exists() {
        match sandbox::run_wasm_file("examples/hello.wat", 1_000_000, 16) {
            Ok(out) => println!(
                "examples/hello.wat: result={} boot={:.2} ms",
                out.result, out.boot_ms
            ),
            Err(e) => println!("examples/hello.wat failed: {e}"),
        }
    }
    if std::path::Path::new("examples/hello_str.wat").exists() {
        match sandbox::run_wasm_file("examples/hello_str.wat", 1_000_000, 16) {
            Ok(out) => println!(
                "examples/hello_str.wat: str_result={:?} logs_str={:?} str_kv={:?} boot={:.2} ms",
                out.str_result, out.logs_str, out.str_kv, out.boot_ms
            ),
            Err(e) => println!("examples/hello_str.wat failed: {e}"),
        }
    }
    println!("-- loop bomb (infinite loop guest, fuel=10_000) --");
    let bomb = wat::parse_str(LOOP_BOMB_WAT).expect("bomb wat parses");
    match sandbox::run_wasm_bytes(&bomb, 10_000, 16) {
        Ok(out) => println!("UNEXPECTED: loop bomb finished with {}", out.result),
        Err(e) => println!("killed as designed: {e}"),
    }
    println!();
    println!("== 2. ForgeLang profiler (tree-walking interpreter) ==");
    let mut app = ForgeApp::new();
    let calls = ForgeApp::default_profile_calls();
    let stats = app.profile(&calls);
    println!(
        "{:<16} {:>8} {:>14} {:>12}",
        "function", "calls", "total", "avg/call"
    );
    for (n, s) in &stats {
        println!(
            "{:<16} {:>8} {:>14} {:>12}",
            n,
            s.calls,
            fmt_ns(s.total_ns),
            fmt_ns(s.avg_ns())
        );
    }
    println!(
        "Hottest function: {}",
        stats.first().map(|(n, _)| n.as_str()).unwrap_or("?")
    );
    println!();
    println!("== 3. Self-optimizer: proof before hot-swap (fib) ==");
    match app.optimize("fib") {
        Ok(rep) => {
            println!(
                "proof: tested={} inputs (1000+ deterministic + edge + large), mismatches={}",
                rep.tested, rep.mismatches
            );
            println!(
                "swapped: {}  before={}  after={}  speedup={:.1}x  bench_arg=[{}]",
                rep.swapped,
                fmt_ns(rep.before_ns_per_call),
                fmt_ns(rep.after_ns_per_call),
                rep.speedup,
                fmt_args(&rep.bench_arg)
            );
            println!("rust source: {}", rep.rust_source_path.display());
            println!("compiled lib: {}", rep.lib_path.display());
            let (v, used_opt) = app.call("fib", &[25]).unwrap();
            println!("after hot-swap, fib(25) = {v} (optimized={used_opt})");
        }
        Err(e) => {
            println!("optimize fib failed: {e}");
            if e.contains("rustc") {
                println!("hint: self-optimization needs rustc on PATH (install Rust); sandbox, profiler and hand-written bench still work");
            }
        }
    }
    println!();
    println!("== 3b. Float / string / array optimization ==");
    for fname in ["float_sum", "str_len", "arr_total"] {
        match app.optimize(fname) {
            Ok(rep) => {
                let (v, used_opt) = app
                    .call_value(fname, &rep.bench_arg)
                    .unwrap_or((Value::Int(0), false));
                println!(
                    "{fname}: proof tested={} mismatches={} swapped={} speedup={:.1}x  {}({}) = {} (optimized={})",
                    rep.tested, rep.mismatches, rep.swapped, rep.speedup, fname, fmt_args(&rep.bench_arg), v, used_opt
                );
            }
            Err(e) => println!("optimize {fname} failed: {e}"),
        }
    }
    println!();
    println!("== 4. Benchmark: interpreter vs optimized ==");
    let rows = bench_all(&mut app);
    print_bench_table(&rows);
    println!();
    println!("== 5. MCP + KV + watch ==");
    println!("Run `forge serve` and send JSON-RPC over stdio.");
    println!("Tools: forge_eval, forge_run, forge_run_multi, forge_run_cases, forge_profile, forge_optimize, forge_bench, forge_list_functions, forge_kv_get, forge_kv_set, forge_kv_list, forge_kv_get_num, forge_kv_set_num");
    println!("Try: forge kv set hello world && forge kv get hello && forge kv list");
    println!("Try: forge kv set-num 3 99 && forge kv get-num 3");
    println!("Try: forge watch examples/fib.forge --once");
    println!();
    println!("== 6. WASM -> ForgeLang bridge ==");
    if std::path::Path::new("examples/bridge.wat").exists() {
        let bapp = ForgeApp::new();
        match bapp.optimize("fib") {
            Ok(rep) => println!(
                "bridge: fib optimized, proof tested={} mismatches={} swapped={}",
                rep.tested, rep.mismatches, rep.swapped
            ),
            Err(e) => println!("bridge: optimize fib failed: {e}"),
        }
        let bridge = bapp.bridge_fn();
        match sandbox::run_wasm_file_with_bridge(
            "examples/bridge.wat",
            sandbox::SandboxOptions::default(),
            Some(bridge),
        ) {
            Ok(out) => println!(
                "bridge guest: result={} logs={:?} logs_str={:?} (fib(10)=55, sum(100)=5050, gcd(1071,462)=21)",
                out.result, out.logs, out.logs_str
            ),
            Err(e) => println!("bridge guest failed: {e}"),
        }
    } else {
        println!("bridge: examples/bridge.wat not found, skipping");
    }
    println!();
    println!("== 7. Safe code runner: caps, multi-guest, cases ==");
    if std::path::Path::new("examples/fib_cases.json").exists()
        && std::path::Path::new("examples/case_fib.wat").exists()
    {
        match cases::load_cases("examples/fib_cases.json") {
            Ok(cf) => {
                let report = cases::run_cases(
                    "examples/case_fib.wat",
                    &cf,
                    &sandbox::SandboxOptions::default(),
                );
                println!(
                    "cases: {} passed, {} failed (fib cases via WASM guest)",
                    report.passed, report.failed
                );
            }
            Err(e) => println!("cases failed to load: {e}"),
        }
    } else {
        println!("cases: examples/fib_cases.json not found, skipping");
    }
    println!("Try: forge run examples/fs.wat --caps examples/caps.json");
    println!("Try: forge run-multi examples/hello.wat examples/bridge.wat");
    println!("Try: forge run examples/case_runner.wat --cases examples/bridge_cases.json");
    println!();
    demo_agent_loop();
    println!();
    println!(
        "Demo done. Try: forge run examples/bridge.wat | forge bench | forge optimize --fn sum"
    );
    let _ = std::io::stdout().flush();
}

/// Section 8: what an agent sees through forge_eval (the same call path
/// as the MCP tool): a compile error, failing cases, a fix, then the
/// function gets hot and is proven and compiled.
fn demo_agent_loop() {
    println!("== 8. The agent loop (forge_eval): write, test, fix, get it compiled ==");
    let mut app = ForgeApp::new();
    let cases = serde_json::json!([
        {"args": ["hello world"], "expect": 2},
        {"args": ["  spaced   out  "], "expect": 2},
        {"args": [""], "expect": 0}
    ]);
    let attempts = [
        (
            "attempt 1",
            "fn words(s: str) -> int = {\n  let n = 0; let i = 0; let prev = 32;\n  while i < len(s) {\n    let c = code(s, i);\n    if c != 32 && prev == 32 { n += 1; }\n    prev = c; i = i + 1;\n  }\n  n\n}",
        ),
        (
            "attempt 2",
            "fn words(s: str) -> int = {\n  let n = 0; let i = 0;\n  while i < len(s) { if code(s, i) == 32 { n = n + 1; } i = i + 1; }\n  n + 1\n}",
        ),
        (
            "attempt 3",
            "fn words(s: str) -> int = {\n  let n = 0; let i = 0; let prev = 32;\n  while i < len(s) {\n    let c = code(s, i);\n    if c != 32 && prev == 32 { n = n + 1; }\n    prev = c; i = i + 1;\n  }\n  n\n}",
        ),
    ];
    for (label, src) in attempts {
        let req = eval::EvalRequest {
            source: Some(src.to_string()),
            cases: serde_json::from_value(cases.clone()).ok(),
            ..Default::default()
        };
        let out = eval::eval(&mut app, &req);
        println!("-- {label}: ok={}", out["ok"]);
        for line in eval::render_text(&out).lines() {
            if !line.starts_with("next:")
                && !line.starts_with("defined")
                && !line.starts_with("replaced")
            {
                println!("   {line}");
            }
        }
    }
    let big = vec!["lorem ipsum dolor"; 4000].join(" ");
    for i in 1..=2 {
        let req = eval::EvalRequest {
            function: Some("words".into()),
            args: Some(vec![serde_json::json!(big)]),
            ..Default::default()
        };
        let out = eval::eval(&mut app, &req);
        let r = &out["results"][0];
        println!(
            "-- big input, call {i}: words(<{} bytes>) = {} in {} ({}); optimization: {}",
            big.len(),
            r["result"],
            r["time"].as_str().unwrap_or(""),
            r["engine"].as_str().unwrap_or(""),
            out["optimization"]["status"].as_str().unwrap_or("")
        );
        if let Some(p) = out["optimization"]
            .get("proof")
            .filter(|p| i == 1 && eval::proof_ran(p))
        {
            println!(
                "   proof: {} inputs agreed (plus {} where both engines failed the same way), {} mismatches",
                p["passed_inputs"], p["both_failed"], p["mismatches"]
            );
        }
        if let Some(b) = out["optimization"].get("benchmark") {
            println!(
                "   benchmark: interpreted {} -> compiled {} ({}x)",
                b["interpreted"].as_str().unwrap_or(""),
                b["compiled"].as_str().unwrap_or(""),
                b["speedup"]
            );
        }
    }
    println!(
        "Try: forge eval -e 'fn sq(n: int) -> int = n * n' --args '[7]'   (or forge_eval over MCP)"
    );
}

fn main() {
    let cli = Cli::parse();
    match cli.command {
        None => run_demo(),
        Some(Commands::Demo) => run_demo(),
        Some(Commands::Run {
            file,
            fuel,
            memory,
            persistent_kv,
            caps,
            cases,
        }) => {
            let start = Instant::now();
            let persistent = persistent_kv
                || std::env::var("FORGE_PERSISTENT_KV")
                    .map(|v| v == "1")
                    .unwrap_or(false);
            let caps = match &caps {
                Some(p) => match caps::Caps::load(p) {
                    Ok(c) => Some(c),
                    Err(e) => {
                        eprintln!("error: {e}");
                        std::process::exit(1);
                    }
                },
                None => None,
            };
            if let Some(cases_path) = &cases {
                let cases_file = match cases::load_cases(cases_path) {
                    Ok(c) => c,
                    Err(e) => {
                        eprintln!("error: {e}");
                        std::process::exit(1);
                    }
                };
                let opts = sandbox::SandboxOptions {
                    fuel,
                    memory_mb: memory,
                    persistent_kv: persistent,
                    caps,
                    ..Default::default()
                };
                let report = cases::run_cases(&file, &cases_file, &opts);
                for r in &report.results {
                    println!(
                        "{} args={:?} expect={} actual={:?} fuel={} logs={:?}{}",
                        if r.passed { "PASS" } else { "FAIL" },
                        r.args,
                        r.expect,
                        r.actual,
                        r.fuel_used,
                        r.logs,
                        r.error
                            .as_ref()
                            .map(|e| format!(" error: {e}"))
                            .unwrap_or_default()
                    );
                }
                println!(
                    "cases: {} passed, {} failed (wall: {:.2} ms)",
                    report.passed,
                    report.failed,
                    start.elapsed().as_secs_f64() * 1000.0
                );
                if !report.all_passed() {
                    std::process::exit(1);
                }
                return;
            }
            let opts = sandbox::SandboxOptions {
                fuel,
                memory_mb: memory,
                persistent_kv: persistent,
                caps,
                ..Default::default()
            };
            // Every `forge run` wires the ForgeLang bridge in, so a
            // guest importing `host.forge_call` can call ForgeLang
            // functions (interpreted, or compiled if hot-swapped).
            // Guests that do not import it are unaffected.
            let bridge_app = ForgeApp::new();
            let bridge = bridge_app.bridge_fn();
            match sandbox::run_wasm_file_with_bridge(&file, opts, Some(bridge)) {
                Ok(out) => {
                    println!("result: {}", out.result);
                    if let Some(s) = &out.str_result {
                        println!("str_result: {s}");
                    }
                    println!("export: {}", out.export);
                    println!("boot: {:.2} ms", out.boot_ms);
                    println!("fuel: {}/{}", out.fuel_used, out.fuel_limit);
                    println!("logs: {:?}", out.logs);
                    if !out.logs_str.is_empty() {
                        println!("logs_str: {:?}", out.logs_str);
                    }
                    println!("kv: {:?}", out.kv);
                    if !out.str_kv.is_empty() {
                        println!("str_kv: {:?}", out.str_kv);
                    }
                    println!("wall: {:.2} ms", start.elapsed().as_secs_f64() * 1000.0);
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            }
        }
        Some(Commands::RunMulti {
            files,
            fuel,
            memory,
            caps,
        }) => {
            if files.is_empty() {
                eprintln!("error: run-multi needs at least one guest file");
                std::process::exit(1);
            }
            let caps = match &caps {
                Some(p) => match caps::Caps::load(p) {
                    Ok(c) => Some(c),
                    Err(e) => {
                        eprintln!("error: {e}");
                        std::process::exit(1);
                    }
                },
                None => None,
            };
            let opts = sandbox::SandboxOptions {
                fuel,
                memory_mb: memory,
                persistent_kv: false,
                caps,
                ..Default::default()
            };
            // Each guest gets a fresh ForgeApp, so its bridge
            // calls and KV namespace are its own.
            let bridges: Vec<Option<sandbox::BridgeFn>> = files
                .iter()
                .map(|_| Some(ForgeApp::new().bridge_fn()))
                .collect();
            let wasms: Vec<Vec<u8>> = match files
                .iter()
                .map(|f| sandbox::load_wasm_bytes(f))
                .collect::<Result<Vec<_>, _>>()
            {
                Ok(w) => w,
                Err(e) => {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            };
            let mut failed = 0usize;
            for (i, (file, outcome)) in files
                .iter()
                .zip(sandbox::run_multiple_bytes(&wasms, &opts, &bridges))
                .enumerate()
            {
                match outcome {
                    Ok(out) => {
                        println!(
                            "guest {i} ({file}): result={} export={} fuel={}/{} logs={:?} kv={:?}",
                            out.result, out.export, out.fuel_used, out.fuel_limit, out.logs, out.kv
                        );
                    }
                    Err(e) => {
                        eprintln!("guest {i} ({file}) failed: {e}");
                        failed += 1;
                    }
                }
            }
            println!("run-multi: {} guests, {} failed", files.len(), failed);
            if failed > 0 {
                std::process::exit(1);
            }
        }
        Some(Commands::Kv { command }) => match command {
            KvCommands::SetNum { key, value } => match kv::KvStore::open() {
                Ok(mut store) => match store.set_num(key, value) {
                    Ok(()) => {
                        println!("set {key} = {value} (stored in {})", store.path().display())
                    }
                    Err(e) => {
                        eprintln!("error: {e}");
                        std::process::exit(1);
                    }
                },
                Err(e) => {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            },
            KvCommands::GetNum { key } => match kv::KvStore::open() {
                Ok(store) => match store.get_num(key) {
                    Some(v) => println!("{v}"),
                    None => {
                        eprintln!("key not found: {key}");
                        std::process::exit(1);
                    }
                },
                Err(e) => {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            },
            KvCommands::Set { key, value } => match kv::KvStore::open() {
                Ok(mut store) => match store.set(&key, &value) {
                    Ok(()) => println!(
                        "set {} = {} (stored in {})",
                        key,
                        value,
                        store.path().display()
                    ),
                    Err(e) => {
                        eprintln!("error: {e}");
                        std::process::exit(1);
                    }
                },
                Err(e) => {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            },
            KvCommands::Get { key } => match kv::KvStore::open() {
                Ok(store) => match store.get(&key) {
                    Some(v) => println!("{v}"),
                    None => {
                        eprintln!("key not found: {key}");
                        std::process::exit(1);
                    }
                },
                Err(e) => {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            },
            KvCommands::List => match kv::KvStore::open() {
                Ok(store) => {
                    for (k, v) in store.list() {
                        println!("{k} = {v}");
                    }
                    for (k, v) in store.list_num() {
                        println!("{k} = {v}");
                    }
                    if store.is_empty() {
                        println!("(empty, stored in {})", store.path().display());
                    } else {
                        println!(
                            "({} string pairs, {} numeric pairs, stored in {})",
                            store.len(),
                            store.len_num(),
                            store.path().display()
                        );
                    }
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            },
        },
        Some(Commands::Watch { file, once }) => {
            if once {
                match watch::watch_once(&file, watch::DEFAULT_THRESHOLD_NS) {
                    Ok(rep) => println!(
                        "watch --once done: function={:?} hottest_total={} swapped={} speedup={:.1}x result={:?} optimized={}",
                        rep.function,
                        fmt_ns(rep.hottest_total_ns),
                        rep.swapped,
                        rep.speedup,
                        rep.result,
                        rep.optimized
                    ),
                    Err(e) => {
                        eprintln!("error: {e}");
                        std::process::exit(1);
                    }
                }
            } else if let Err(e) = watch::watch_loop(&file, watch::DEFAULT_THRESHOLD_NS) {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        }
        Some(Commands::Bench) => {
            let mut app = ForgeApp::new();
            let rows = bench_all(&mut app);
            print_bench_table(&rows);
        }
        Some(Commands::Profile { file }) => {
            let app = load_app(&file);
            let calls = ForgeApp::default_profile_calls();
            let stats = app.profile(&calls);
            println!(
                "{:<16} {:>8} {:>14} {:>12}",
                "function", "calls", "total", "avg/call"
            );
            for (n, s) in &stats {
                println!(
                    "{:<16} {:>8} {:>14} {:>12}",
                    n,
                    s.calls,
                    fmt_ns(s.total_ns),
                    fmt_ns(s.avg_ns())
                );
            }
        }
        Some(Commands::Optimize { function, file }) => {
            let app = load_app(&file);
            match app.optimize(&function) {
                Ok(rep) => {
                    println!("function: {}", rep.function);
                    println!("status: {}", rep.status.name());
                    if let Some(r) = &rep.reason {
                        println!("reason: {r}");
                    }
                    println!(
                        "proof (seed {}): agreed on {} inputs (incl. {} large), both engines failed the same way on {}, inconclusive {}, mismatches {}",
                        rep.seed, rep.tested, rep.large_tested, rep.both_error, rep.skipped, rep.mismatches
                    );
                    for m in &rep.mismatch_examples {
                        println!("  mismatch: {}", m.describe());
                    }
                    println!("swapped: {}", rep.swapped);
                    println!("before: {} per call", fmt_ns(rep.before_ns_per_call));
                    println!("after:  {} per call", fmt_ns(rep.after_ns_per_call));
                    println!("speedup: {:.1}x", rep.speedup);
                    println!("rust source: {}", rep.rust_source_path.display());
                    println!("lib: {}", rep.lib_path.display());
                    let bench_arg = rep.bench_arg.clone();
                    let (v, used_opt) = app
                        .call_value(&function, &bench_arg)
                        .unwrap_or((Value::Int(0), false));
                    println!(
                        "after hot-swap, {}({}) = {} (optimized={})",
                        function,
                        fmt_args(&bench_arg),
                        v,
                        used_opt
                    );
                    if !rep.swapped {
                        std::process::exit(2);
                    }
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            }
        }
        Some(Commands::Eval {
            file,
            source,
            function,
            args,
            cases,
            optimize,
            max_steps,
            timeout_ms,
            seed,
            json,
        }) => {
            let fail = |m: String| -> ! {
                eprintln!("error: {m}");
                std::process::exit(1)
            };
            let source = match (source, file) {
                (Some(s), None) => Some(s),
                (None, Some(f)) => Some(
                    std::fs::read_to_string(&f)
                        .unwrap_or_else(|e| fail(format!("cannot read {f}: {e}"))),
                ),
                (None, None) => None,
                (Some(_), Some(_)) => fail("give a FILE or -e SOURCE, not both".into()),
            };
            let args = args.map(|a| match serde_json::from_str::<serde_json::Value>(&a) {
                Ok(serde_json::Value::Array(v)) => v,
                Ok(other) => vec![other],
                Err(e) => fail(format!("--args is not JSON: {e}")),
            });
            let cases = cases.map(|p| {
                let text = std::fs::read_to_string(&p)
                    .unwrap_or_else(|e| fail(format!("cannot read {p}: {e}")));
                let j: serde_json::Value = serde_json::from_str(&text)
                    .unwrap_or_else(|e| fail(format!("{p} is not JSON: {e}")));
                let arr = j.get("cases").cloned().unwrap_or(j);
                serde_json::from_value::<Vec<eval::CaseSpec>>(arr)
                    .unwrap_or_else(|e| fail(format!("bad cases in {p}: {e}")))
            });
            let req = eval::EvalRequest {
                source,
                function,
                args,
                cases,
                optimize: Some(optimize),
                max_steps,
                timeout_ms,
                seed,
            };
            let mut app = ForgeApp::new();
            let out = eval::eval(&mut app, &req);
            if json {
                println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
            } else {
                print!("{}", eval::render_text(&out));
            }
            if out["ok"] != serde_json::json!(true) {
                std::process::exit(2);
            }
        }
        Some(Commands::Serve) => {
            let mut app = ForgeApp::new();
            mcp::serve_stdio(&mut app);
        }
    }
}
