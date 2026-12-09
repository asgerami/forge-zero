//! MCP server over stdio (JSON-RPC 2.0, MCP-ish).
//!
//! Handles `initialize`, `tools/list`, `tools/call`.
//! Tools: forge_run, forge_run_multi, forge_run_cases,
//! forge_profile, forge_optimize, forge_bench,
//! forge_list_functions, forge_kv_get, forge_kv_set, forge_kv_list,
//! forge_kv_get_num, forge_kv_set_num (12 tools total).
//! Every tool returns real data from the sandbox / profiler /
//! optimizer / KV store, not canned strings.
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
                    "serverInfo": {"name": "forge-zero", "version": env!("CARGO_PKG_VERSION")}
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
                    Ok(v) => {
                        json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":serde_json::to_string_pretty(&v).unwrap_or_default()}]}})
                    }
                    Err(e) => json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":e}}),
                }
            }
            _ => {
                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":format!("method not found: {method}")}})
            }
        };
        let _ = writeln!(stdout, "{}", resp);
        let _ = stdout.flush();
    }
}

fn tools_list() -> Vec<Value> {
    vec![
        json!({"name":"forge_run","description":"Run a WASM guest (.wat/.wasm) in the Forge Zero sandbox and return result, boot time and fuel used. Optional 'caps' is a capability manifest object (fs/network/env); without it everything is denied.","inputSchema":{"type":"object","properties":{"file":{"type":"string"},"fuel":{"type":"integer"},"memory_mb":{"type":"integer"},"caps":{"type":"object"}}}}),
        json!({"name":"forge_run_multi","description":"Run several WASM guests in one process, each in its own sandbox with its own KV namespace. Returns one outcome per guest.","inputSchema":{"type":"object","properties":{"files":{"type":"array","items":{"type":"string"}},"fuel":{"type":"integer"},"memory_mb":{"type":"integer"}}}}),
        json!({"name":"forge_run_cases","description":"Run a WASM guest once per test case (cases: [{args, expect}]) and report pass/fail per case. Case args are seeded into the guest KV.","inputSchema":{"type":"object","properties":{"file":{"type":"string"},"function":{"type":"string"},"cases":{"type":"array","items":{"type":"object"}}}}}),
        json!({"name":"forge_profile","description":"Profile the built-in ForgeLang functions and return per-function call counts and total time, hottest first.","inputSchema":{"type":"object","properties":{}}}),
        json!({"name":"forge_optimize","description":"Prove then hot-swap a ForgeLang function to compiled Rust. Returns proof result, speedup and whether it swapped.","inputSchema":{"type":"object","properties":{"function":{"type":"string"}}}}),
        json!({"name":"forge_bench","description":"Benchmark interpreter vs optimized vs hand-written Rust for fib/sum/is_prime plus float_sum, float_mean, str_len, concat_len, arr_total, arr_mean, arr_sum_n. Returns times and speedup.","inputSchema":{"type":"object","properties":{}}}),
        json!({"name":"forge_list_functions","description":"List the ForgeLang functions available in the current program.","inputSchema":{"type":"object","properties":{}}}),
        json!({"name":"forge_kv_get","description":"Get a value from the persistent string KV store (.forge/kv.json, or $FORGE_KV_PATH).","inputSchema":{"type":"object","properties":{"key":{"type":"string"}}}}),
        json!({"name":"forge_kv_set","description":"Set a value in the persistent string KV store (.forge/kv.json, or $FORGE_KV_PATH).","inputSchema":{"type":"object","properties":{"key":{"type":"string"},"value":{"type":"string"}}}}),
        json!({"name":"forge_kv_list","description":"List all pairs in the persistent KV store (strings and numbers).","inputSchema":{"type":"object","properties":{}}}),
        json!({"name":"forge_kv_get_num","description":"Get a numeric value from the persistent KV store by i32 key.","inputSchema":{"type":"object","properties":{"key":{"type":"integer"}}}}),
        json!({"name":"forge_kv_set_num","description":"Set a numeric value in the persistent KV store by i32 key.","inputSchema":{"type":"object","properties":{"key":{"type":"integer"},"value":{"type":"integer"}}}}),
    ]
}

pub fn call_tool(app: &mut ForgeApp, name: &str, args: &Value) -> Result<Value, String> {
    match name {
        "forge_run" => {
            let file = args
                .get("file")
                .and_then(|f| f.as_str())
                .ok_or("forge_run requires 'file'")?;
            let fuel = args
                .get("fuel")
                .and_then(|f| f.as_u64())
                .unwrap_or(1_000_000);
            let mem = args.get("memory_mb").and_then(|f| f.as_u64()).unwrap_or(16) as usize;
            let caps = match args.get("caps") {
                Some(c) if !c.is_null() => Some(
                    serde_json::from_value::<crate::caps::Caps>(c.clone())
                        .map_err(|e| format!("bad caps: {e}"))?,
                ),
                _ => None,
            };
            // Wire the ForgeLang bridge in, same as `forge run`: a
            // guest importing `host.forge_call` can call ForgeLang
            // functions through this app's registry.
            let bridge = app.bridge_fn();
            let out = sandbox::run_wasm_file_with_bridge(
                file,
                sandbox::SandboxOptions {
                    fuel,
                    memory_mb: mem,
                    persistent_kv: false,
                    caps,
                    ..Default::default()
                },
                Some(bridge),
            )?;
            Ok(json!({
                "result": out.result, "str_result": out.str_result, "export": out.export,
                "boot_ms": out.boot_ms, "fuel_used": out.fuel_used, "fuel_limit": out.fuel_limit,
                "logs": out.logs, "logs_str": out.logs_str, "kv": out.kv, "str_kv": out.str_kv,
            }))
        }
        "forge_run_multi" => {
            let files: Vec<String> = args
                .get("files")
                .and_then(|f| f.as_array())
                .ok_or("forge_run_multi requires 'files' array")?
                .iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect();
            if files.is_empty() {
                return Err("forge_run_multi requires at least one file".to_string());
            }
            let fuel = args
                .get("fuel")
                .and_then(|f| f.as_u64())
                .unwrap_or(1_000_000);
            let mem = args.get("memory_mb").and_then(|f| f.as_u64()).unwrap_or(16) as usize;
            let mut outcomes = Vec::new();
            for file in &files {
                let app2 = crate::app::ForgeApp::new();
                let bridge = app2.bridge_fn();
                let out = sandbox::run_wasm_file_with_bridge(
                    file,
                    sandbox::SandboxOptions {
                        fuel,
                        memory_mb: mem,
                        persistent_kv: false,
                        ..Default::default()
                    },
                    Some(bridge),
                );
                match out {
                    Ok(o) => outcomes.push(json!({"file": file, "result": o.result, "export": o.export, "boot_ms": o.boot_ms, "fuel_used": o.fuel_used, "logs": o.logs, "logs_str": o.logs_str, "kv": o.kv, "str_kv": o.str_kv})),
                    Err(e) => outcomes.push(json!({"file": file, "error": e})),
                }
            }
            Ok(json!({"guests": outcomes}))
        }
        "forge_run_cases" => {
            let file = args
                .get("file")
                .and_then(|f| f.as_str())
                .ok_or("forge_run_cases requires 'file'")?;
            let function = args
                .get("function")
                .and_then(|f| f.as_str())
                .map(|s| s.to_string());
            let cases_json = args.get("cases").cloned().unwrap_or(json!([]));
            let cases_arr = cases_json.as_array().cloned().unwrap_or_default();
            let mut cases = Vec::new();
            for c in &cases_arr {
                let args_v: Vec<i64> = c
                    .get("args")
                    .and_then(|a| a.as_array())
                    .map(|a| a.iter().filter_map(|v| v.as_i64()).collect())
                    .unwrap_or_default();
                let expect = c.get("expect").and_then(|e| e.as_i64()).unwrap_or(0);
                cases.push(crate::cases::Case {
                    args: args_v,
                    expect,
                });
            }
            let cf = crate::cases::CasesFile { function, cases };
            let report = crate::cases::run_cases(file, &cf, &sandbox::SandboxOptions::default());
            let rows: Vec<Value> = report
                .results
                .iter()
                .map(|r| {
                    json!({"args": r.args, "expect": r.expect, "actual": r.actual, "passed": r.passed, "fuel_used": r.fuel_used, "logs": r.logs, "error": r.error})
                })
                .collect();
            Ok(
                json!({"function": report.function, "results": rows, "passed": report.passed, "failed": report.failed, "all_passed": report.all_passed()}),
            )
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
            let f = args
                .get("function")
                .and_then(|x| x.as_str())
                .ok_or("forge_optimize requires 'function'")?;
            let rep = app.optimize(f)?;
            Ok(json!({
                "function": rep.function, "tested": rep.tested, "large_tested": rep.large_tested,
                "mismatches": rep.mismatches, "swapped": rep.swapped,
                "before_ns_per_call": rep.before_ns_per_call, "after_ns_per_call": rep.after_ns_per_call,
                "before": fmt_ns(rep.before_ns_per_call), "after": fmt_ns(rep.after_ns_per_call),
                "speedup": rep.speedup, "bench_arg": rep.bench_arg.iter().map(crate::value_to_json).collect::<Vec<_>>(),
                "rust_source": rep.rust_source_path.to_string_lossy(),
                "lib": rep.lib_path.to_string_lossy(),
            }))
        }
        "forge_bench" => Ok(crate::bench_json(app)),
        "forge_list_functions" => {
            let fns: Vec<Value> = app
                .list_functions()
                .iter()
                .map(|(n, a)| {
                    json!({"name": n, "arity": a, "optimized": app.is_optimized(n),
                           "lib": app.registry.lib_path(n).map(|p| p.to_string_lossy().into_owned())})
                })
                .collect();
            Ok(json!({"functions": fns}))
        }
        "forge_kv_get" => {
            let key = args
                .get("key")
                .and_then(|x| x.as_str())
                .ok_or("forge_kv_get requires 'key'")?;
            let store = crate::kv::KvStore::open()?;
            match store.get(key) {
                Some(v) => Ok(json!({"key": key, "value": v, "found": true})),
                None => Ok(json!({"key": key, "value": null, "found": false})),
            }
        }
        "forge_kv_set" => {
            let key = args
                .get("key")
                .and_then(|x| x.as_str())
                .ok_or("forge_kv_set requires 'key'")?;
            let value = args
                .get("value")
                .and_then(|x| x.as_str())
                .ok_or("forge_kv_set requires 'value'")?;
            let mut store = crate::kv::KvStore::open()?;
            store.set(key, value)?;
            Ok(json!({"key": key, "value": value, "stored_in": store.path().to_string_lossy()}))
        }
        "forge_kv_list" => {
            let store = crate::kv::KvStore::open()?;
            let pairs: Vec<Value> = store
                .list()
                .iter()
                .map(|(k, v)| json!({"key": k, "value": v}))
                .collect();
            let num_pairs: Vec<Value> = store
                .list_num()
                .iter()
                .map(|(k, v)| json!({"key": k, "value": v}))
                .collect();
            Ok(
                json!({"pairs": pairs, "num_pairs": num_pairs, "stored_in": store.path().to_string_lossy()}),
            )
        }
        "forge_kv_get_num" => {
            let key = args
                .get("key")
                .and_then(|x| x.as_i64())
                .ok_or("forge_kv_get_num requires integer 'key'")? as i32;
            let store = crate::kv::KvStore::open()?;
            match store.get_num(key) {
                Some(v) => Ok(json!({"key": key, "value": v, "found": true})),
                None => Ok(json!({"key": key, "value": null, "found": false})),
            }
        }
        "forge_kv_set_num" => {
            let key = args
                .get("key")
                .and_then(|x| x.as_i64())
                .ok_or("forge_kv_set_num requires integer 'key'")? as i32;
            let value = args
                .get("value")
                .and_then(|x| x.as_i64())
                .ok_or("forge_kv_set_num requires integer 'value'")? as i32;
            let mut store = crate::kv::KvStore::open()?;
            store.set_num(key, value)?;
            Ok(json!({"key": key, "value": value, "stored_in": store.path().to_string_lossy()}))
        }
        _ => Err(format!("unknown tool: {name}")),
    }
}
