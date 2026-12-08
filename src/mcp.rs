//! MCP server over stdio (JSON-RPC 2.0, MCP-ish).
//!
//! Handles `initialize`, `tools/list`, `tools/call`.
//! Tools: forge_run, forge_profile, forge_optimize, forge_bench,
//! forge_list_functions. Every tool returns real data from the
//! sandbox / profiler / optimizer, not canned strings.
//!
//! Wire format: one JSON object per line on stdin, one JSON object
//! per line on stdout. Notifications (no `id`) get no response.

use std::io::{BufRead, Write};

use serde_json::{json, Value};

use crate::app::ForgeApp;
use crate::optimizer::fmt_ns;
use crate::sandbox;

pub fn serve_stdio(app: &mut ForgeApp) {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let resp = json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":format!("parse error: {e}")}});
                let _ = writeln!(stdout, "{}", resp);
                let _ = stdout.flush();
                continue;
            }
        };
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        // notification: no id -> no response
        if id.is_null() {
            continue;
        }
        let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or(json!({}));
        let resp = match method {
            "initialize" => json!({
                "jsonrpc": "2.0", "id": id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "forge-zero", "version": "0.1.0"}
                }
            }),
            "tools/list" => json!({
                "jsonrpc": "2.0", "id": id,
                "result": {"tools": tools_list()}
            }),
            "tools/call" => {
                let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                match call_tool(app, name, &args) {
                    Ok(v) => json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":serde_json::to_string_pretty(&v).unwrap_or_default()}]}}),
                    Err(e) => json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":e}}),
                }
            }
            _ => json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":format!("method not found: {method}")}}),
        };
        let _ = writeln!(stdout, "{}", resp);
        let _ = stdout.flush();
    }
}

fn tools_list() -> Vec<Value> {
    vec![
        json!({"name":"forge_run","description":"Run a WASM guest (.wat/.wasm) in the Forge Zero sandbox and return result, boot time and fuel used.","inputSchema":{"type":"object","properties":{"file":{"type":"string"},"fuel":{"type":"integer"},"memory_mb":{"type":"integer"}}}}),
        json!({"name":"forge_profile","description":"Profile the built-in ForgeLang functions and return per-function call counts and total time, hottest first.","inputSchema":{"type":"object","properties":{}}}),
        json!({"name":"forge_optimize","description":"Prove then hot-swap a ForgeLang function to compiled Rust. Returns proof result, speedup and whether it swapped.","inputSchema":{"type":"object","properties":{"function":{"type":"string"}}}}),
        json!({"name":"forge_bench","description":"Benchmark interpreter vs optimized for fib/sum/is_prime and return times and speedup.","inputSchema":{"type":"object","properties":{}}}),
        json!({"name":"forge_list_functions","description":"List the ForgeLang functions available in the current program.","inputSchema":{"type":"object","properties":{}}}),
    ]
}

pub fn call_tool(app: &mut ForgeApp, name: &str, args: &Value) -> Result<Value, String> {
    match name {
        "forge_run" => {
            let file = args
                .get("file")
                .and_then(|f| f.as_str())
                .ok_or("forge_run requires 'file'")?;
            let fuel = args.get("fuel").and_then(|f| f.as_u64()).unwrap_or(1_000_000);
            let mem = args.get("memory_mb").and_then(|f| f.as_u64()).unwrap_or(16) as usize;
            let out = sandbox::run_wasm_file(file, fuel, mem)?;
            Ok(json!({
                "result": out.result, "export": out.export,
                "boot_ms": out.boot_ms, "fuel_used": out.fuel_used, "fuel_limit": out.fuel_limit,
                "logs": out.logs, "kv": out.kv,
            }))
        }
        "forge_profile" => {
            let calls = ForgeApp::default_profile_calls();
            let stats = app.profile(&calls);
            let rows: Vec<Value> = stats
                .iter()
                .map(|(n, s)| {
                    json!({"function": n, "calls": s.calls, "total_ns": s.total_ns, "avg_ns": s.avg_ns(), "max_ns": s.max_ns})
                })
                .collect();
            Ok(json!({"profile": rows}))
        }
        "forge_optimize" => {
            let f = args.get("function").and_then(|x| x.as_str()).ok_or("forge_optimize requires 'function'")?;
            let rep = app.optimize(f)?;
            Ok(json!({
                "function": rep.function, "tested": rep.tested, "large_tested": rep.large_tested,
                "mismatches": rep.mismatches, "swapped": rep.swapped,
                "before_ns_per_call": rep.before_ns_per_call, "after_ns_per_call": rep.after_ns_per_call,
                "before": fmt_ns(rep.before_ns_per_call), "after": fmt_ns(rep.after_ns_per_call),
                "speedup": rep.speedup, "bench_arg": rep.bench_arg,
                "rust_source": rep.rust_source_path.to_string_lossy(),
                "lib": rep.lib_path.to_string_lossy(),
            }))
        }
        "forge_bench" => Ok(crate::bench_json(app)),
        "forge_list_functions" => {
            let fns: Vec<Value> = app
                .list_functions()
                .iter()
                .map(|(n, a)| json!({"name": n, "arity": a, "optimized": app.is_optimized(n)}))
                .collect();
            Ok(json!({"functions": fns}))
        }
        _ => Err(format!("unknown tool: {name}")),
    }
}
