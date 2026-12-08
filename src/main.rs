//! Forge Zero CLI: `forge run|bench|profile|optimize|demo|serve`
//!
//! Single binary, local only, no cloud, no network.

mod app;
mod lang;
mod mcp;
mod optimizer;
mod profiler;
mod sandbox;

use std::io::Write;
use std::time::Instant;

use clap::{Parser, Subcommand};
use serde_json::json;

use app::ForgeApp;
use optimizer::fmt_ns;

#[derive(Parser)]
#[command(name = "forge", version = "0.1.0", about = "Forge Zero: self-optimizing WASM sandbox for agents")]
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
    /// MCP server over stdio (JSON-RPC 2.0)
    Serve,
}

#[derive(Debug, Clone)]
pub struct BenchRow {
    pub function: String,
    pub bench_arg: Vec<i64>,
    pub before_ns: u128,
    pub after_ns: u128,
    pub speedup: f64,
    pub swapped: bool,
    pub tested: usize,
}

fn time_interp(app: &ForgeApp, name: &str, arg: &[i64], reps: usize) -> u128 {
    let mut interp = lang::Interp::new(&app.program);
    let start = Instant::now();
    for _ in 0..reps {
        let _ = interp.call(name, arg);
    }
    start.elapsed().as_nanos() / reps as u128
}

fn time_opt(app: &ForgeApp, name: &str, arg: &[i64], reps: usize) -> u128 {
    let start = Instant::now();
    for _ in 0..reps {
        let _ = app.registry.call(name, arg);
    }
    start.elapsed().as_nanos() / reps as u128
}

fn bench_one(app: &mut ForgeApp, name: &str) -> BenchRow {
    let bench_arg = match name {
        "fib" => vec![25],
        "sum" => vec![10000],
        "is_prime" => vec![7919],
        _ => vec![10],
    };
    let swapped = app.is_optimized(name);
    if !swapped {
        match app.optimize(name) {
            Ok(rep) => {
                return BenchRow {
                    function: name.to_string(),
                    bench_arg,
                    before_ns: rep.before_ns_per_call,
                    after_ns: rep.after_ns_per_call,
                    speedup: rep.speedup,
                    swapped: rep.swapped,
                    tested: rep.tested,
                };
            }
            Err(e) => {
                eprintln!("optimize {name} failed: {e}");
                return BenchRow {
                    function: name.to_string(),
                    bench_arg,
                    before_ns: 0,
                    after_ns: 0,
                    speedup: 0.0,
                    swapped: false,
                    tested: 0,
                };
            }
        }
    }
    let reps_interp = if name == "fib" { 3 } else { 20 };
    let before = time_interp(app, name, &bench_arg, reps_interp);
    let after = time_opt(app, name, &bench_arg, 1000);
    let speedup = if after == 0 { f64::INFINITY } else { before as f64 / after as f64 };
    BenchRow { function: name.to_string(), bench_arg, before_ns: before, after_ns: after, speedup, swapped, tested: 0 }
}

pub fn bench_all(app: &mut ForgeApp) -> Vec<BenchRow> {
    ["fib", "sum", "is_prime"].iter().map(|n| bench_one(app, n)).collect()
}

pub fn bench_json(app: &mut ForgeApp) -> serde_json::Value {
    let rows = bench_all(app);
    let out: Vec<serde_json::Value> = rows
        .iter()
        .map(|r| {
            json!({
                "function": r.function, "bench_arg": r.bench_arg,
                "before_ns_per_call": r.before_ns, "after_ns_per_call": r.after_ns,
                "before": fmt_ns(r.before_ns), "after": fmt_ns(r.after_ns),
                "speedup": r.speedup, "swapped": r.swapped, "proof_tested": r.tested,
            })
        })
        .collect();
    json!({"bench": out})
}

fn print_bench_table(rows: &[BenchRow]) {
    println!("{:<10} {:<14} {:>14} {:>14} {:>10}", "function", "arg", "interpreted", "optimized", "speedup");
    for r in rows {
        println!(
            "{:<10} {:<14} {:>14} {:>14} {:>9.1}x",
            r.function,
            format!("{:?}", r.bench_arg),
            fmt_ns(r.before_ns),
            fmt_ns(r.after_ns),
            r.speedup
        );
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

const LOOP_BOMB_WAT: &str = r#"(module (func (export "main") (result i32) (loop $l (br $l)) (i32.const 0)))"#;

fn run_demo() {
    println!("Forge Zero 0.1.0 -- self-optimizing WASM sandbox for agents");
    println!("Local only. Single binary. No cloud. No network.");
    println!();
    println!("== 1. WASM sandbox ==");
    let wasm = wat::parse_str(HELLO_WAT).expect("hello wat parses");
    match sandbox::run_wasm_bytes(&wasm, 1_000_000, 16) {
        Ok(out) => {
            println!("guest hello: result={} export={} boot={:.2} ms fuel_used={}/{} logs={:?} kv={:?}",
                out.result, out.export, out.boot_ms, out.fuel_used, out.fuel_limit, out.logs, out.kv);
        }
        Err(e) => println!("guest hello failed: {e}"),
    }
    if std::path::Path::new("examples/hello.wat").exists() {
        match sandbox::run_wasm_file("examples/hello.wat", 1_000_000, 16) {
            Ok(out) => println!("examples/hello.wat: result={} boot={:.2} ms", out.result, out.boot_ms),
            Err(e) => println!("examples/hello.wat failed: {e}"),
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
    println!("{:<16} {:>8} {:>14} {:>12}", "function", "calls", "total", "avg/call");
    for (n, s) in &stats {
        println!("{:<16} {:>8} {:>14} {:>12}", n, s.calls, fmt_ns(s.total_ns), fmt_ns(s.avg_ns()));
    }
    println!("Hottest function: {}", stats.first().map(|(n, _)| n.as_str()).unwrap_or("?"));
    println!();
    println!("== 3. Self-optimizer: proof before hot-swap (fib) ==");
    match app.optimize("fib") {
        Ok(rep) => {
            println!("proof: tested={} inputs (1000+ deterministic + edge + large), mismatches={}", rep.tested, rep.mismatches);
            println!("swapped: {}  before={}  after={}  speedup={:.1}x  bench_arg={:?}",
                rep.swapped, fmt_ns(rep.before_ns_per_call), fmt_ns(rep.after_ns_per_call), rep.speedup, rep.bench_arg);
            println!("rust source: {}", rep.rust_source_path.display());
            println!("compiled lib: {}", rep.lib_path.display());
            let (v, used_opt) = app.call("fib", &[25]).unwrap();
            println!("after hot-swap, fib(25) = {v} (optimized={used_opt})");
        }
        Err(e) => println!("optimize fib failed: {e}"),
    }
    println!();
    println!("== 4. Benchmark: interpreter vs optimized ==");
    let rows = bench_all(&mut app);
    print_bench_table(&rows);
    println!();
    println!("== 5. MCP ==");
    println!("Run `forge serve` and send JSON-RPC over stdio.");
    println!("Tools: forge_run, forge_profile, forge_optimize, forge_bench, forge_list_functions");
    println!();
    println!("Demo done. Try: forge run examples/hello.wat | forge bench | forge optimize --fn sum");
    let _ = std::io::stdout().flush();
}

fn main() {
    let cli = Cli::parse();
    match cli.command {
        None => run_demo(),
        Some(Commands::Demo) => run_demo(),
        Some(Commands::Run { file, fuel, memory }) => {
            let start = Instant::now();
            match sandbox::run_wasm_file(&file, fuel, memory) {
                Ok(out) => {
                    println!("result: {}", out.result);
                    println!("export: {}", out.export);
                    println!("boot: {:.2} ms", out.boot_ms);
                    println!("fuel: {}/{}", out.fuel_used, out.fuel_limit);
                    println!("logs: {:?}", out.logs);
                    println!("kv: {:?}", out.kv);
                    println!("wall: {:.2} ms", start.elapsed().as_secs_f64() * 1000.0);
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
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
            println!("{:<16} {:>8} {:>14} {:>12}", "function", "calls", "total", "avg/call");
            for (n, s) in &stats {
                println!("{:<16} {:>8} {:>14} {:>12}", n, s.calls, fmt_ns(s.total_ns), fmt_ns(s.avg_ns()));
            }
        }
        Some(Commands::Optimize { function, file }) => {
            let app = load_app(&file);
            match app.optimize(&function) {
                Ok(rep) => {
                    println!("function: {}", rep.function);
                    println!("proof: tested={} (incl. {} large), mismatches={}", rep.tested, rep.large_tested, rep.mismatches);
                    if !rep.mismatch_examples.is_empty() {
                        println!("mismatch examples: {:?}", rep.mismatch_examples);
                    }
                    println!("swapped: {}", rep.swapped);
                    println!("before: {} per call", fmt_ns(rep.before_ns_per_call));
                    println!("after:  {} per call", fmt_ns(rep.after_ns_per_call));
                    println!("speedup: {:.1}x", rep.speedup);
                    println!("rust source: {}", rep.rust_source_path.display());
                    println!("lib: {}", rep.lib_path.display());
                    let bench_arg = rep.bench_arg.clone();
                    let (v, used_opt) = app.call(&function, &bench_arg).unwrap_or((0, false));
                    println!("after hot-swap, {}({:?}) = {} (optimized={})", function, bench_arg, v, used_opt);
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
        Some(Commands::Serve) => {
            let mut app = ForgeApp::new();
            mcp::serve_stdio(&mut app);
        }
    }
}
