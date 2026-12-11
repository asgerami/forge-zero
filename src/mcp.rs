//! MCP server over stdio (JSON-RPC 2.0).
//!
//! Handles `initialize`, `tools/list`, `tools/call`. The headline
//! tool is `forge_eval`: define ForgeLang functions, run them on
//! test cases, get structured errors to fix them, and have hot
//! functions proven and compiled. The session (program, compiled
//! functions, usage) lives as long as the server process.
//!
//! Tool failures are returned as tool results with `isError: true`
//! (as MCP specifies), so the calling model sees the message; only
//! malformed protocol messages get JSON-RPC errors.
//!
//! Wire format: one JSON object per line on stdin, one JSON object
//! per line on stdout. Notifications (no `id`) get no response.

use std::io::{BufRead, Write};

use serde_json::{json, Value};

use crate::app::ForgeApp;
use crate::eval::{self, value_to_json, EvalRequest};
use crate::optimizer::{fmt_ns, ProofConfig, DEFAULT_SEED};
use crate::sandbox;

const INSTRUCTIONS: &str = "Forge Zero runs code safely and makes hot code fast. \
Use forge_eval to write a ForgeLang function and test it in one call: pass `source` and `cases` \
([{args, expect}]). Errors come back with line, column and a hint, or with a call trace and a hint; \
fix the source and call forge_eval again. Functions stay defined for the session. Once a function is \
hot and its cases pass, Forge compiles it to native code, proves the compiled version gives the same \
answers on 1000+ inputs, and swaps it in. Use forge_run for WebAssembly guests (inline WAT in `source`).";

const FORGELANG_CHEATSHEET: &str = "ForgeLang: `fn name(a: int, xs: [float], s: str) -> float = expression`. \
Types: int (64-bit), float, str, [T]. A block `{ let s = 0; for i in 0..n { s += i; } s }` evaluates to its last \
expression. if c { a } else { b } is an expression. Statements: let x = e; x = e; x += e (also -= *= /= %=); xs[i] = v; \
while c { } ; loop { }; for i in 0..n { } (0..=n includes n); for x in xs { }; for c in s { } (bytes as ints); \
break; continue; return e;. Operators: + - * / % == != < <= > >= && || !; \
str + str concatenates. Arrays: xs[i], len, push(xs, x) (returns a new array; xs = push(xs, x) appends), \
sum_arr, mean_arr. Strings (byte-indexed): len(s), code(s, i) (byte value), chr(n), substr(s, start, count), find(s, sub) (-1 if absent). \
A char literal 'a' is an int (its byte value), comparable with code(s, i). \
Numbers: abs, min, max, int(x), float(x), str(x). true/false are 1/0. Comments: // or #. \
No methods (len(s), not s.len()), no ++, no maps or structs.";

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
        if let Some(resp) = handle_line(app, &line) {
            let _ = writeln!(stdout, "{resp}");
            let _ = stdout.flush();
        }
    }
}

/// Handle one JSON-RPC message; `None` for notifications.
pub fn handle_line(app: &mut ForgeApp, line: &str) -> Option<Value> {
    let req: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => {
            return Some(
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":format!("parse error: {e}")}}),
            )
        }
    };
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    if id.is_null() {
        return None;
    }
    let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or(json!({}));
    Some(match method {
        "initialize" => json!({
            "jsonrpc": "2.0", "id": id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "forge-zero", "version": env!("CARGO_PKG_VERSION")},
                "instructions": INSTRUCTIONS,
            }
        }),
        "ping" => json!({"jsonrpc": "2.0", "id": id, "result": {}}),
        "tools/list" => json!({
            "jsonrpc": "2.0", "id": id,
            "result": {"tools": tools_list()}
        }),
        "tools/call" => {
            let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            let (payload, is_error) = match call_tool(app, name, &args) {
                Ok(v) => {
                    // forge_eval reports the agent's own mistakes as
                    // data with "ok": false, not as tool errors.
                    (v, false)
                }
                Err(e) => (json!({"error": e}), true),
            };
            let text = serde_json::to_string_pretty(&payload).unwrap_or_default();
            json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":text}],"isError":is_error}})
        }
        _ => {
            json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":format!("method not found: {method}")}})
        }
    })
}

fn tools_list() -> Vec<Value> {
    let limits = json!({
        "max_steps": {"type": "integer", "description": "Step budget per call (a step is a function call or a loop iteration). Default 100000000."},
        "timeout_ms": {"type": "integer", "description": "Wall-clock limit per call in ms. Default 10000."}
    });
    let mut eval_props = json!({
        "source": {"type": "string", "description": "ForgeLang source defining one or more functions. Adds to the session; replaces same-named functions."},
        "function": {"type": "string", "description": "Function to run. Optional if the source has one entry function."},
        "args": {"type": "array", "description": "Arguments for a single call, e.g. [[1, 2, 3], \"text\"]."},
        "cases": {"type": "array", "description": "Test cases: [{\"args\": [...], \"expect\": value}] or {\"args\": [...], \"expect_error\": \"substring\"}. Floats match within 1e-9.",
                  "items": {"type": "object", "properties": {
                      "args": {"type": "array"}, "expect": {}, "expect_error": {}, "name": {"type": "string"}},
                      "required": ["args"]}},
        "optimize": {"type": "string", "enum": ["auto", "always", "never"], "description": "auto (default): compile once the function is hot (20 ms interpreted this session) and its cases pass. always: compile now. never: interpreter only."},
        "seed": {"type": "integer", "description": "Seed for the proof's generated inputs (reproducible)."}
    });
    if let (Value::Object(m), Value::Object(l)) = (&mut eval_props, limits.clone()) {
        m.extend(l);
    }
    let run_props = json!({
        "file": {"type": "string", "description": "Path to a .wat or .wasm guest."},
        "source": {"type": "string", "description": "Inline WAT module text (instead of file)."},
        "fuel": {"type": "integer"}, "memory_mb": {"type": "integer"},
        "caps": {"type": "object", "description": "Capability manifest: {fs: {allowed_dir, read, write}, network: {allowed_hosts}, env: {allowed}}. Without it everything is denied."}
    });
    vec![
        json!({"name":"forge_eval","description": format!(
            "Define, test and speed up a function in one call. Returns per-case results, or errors with line/column/hint (compile) or trace/hint (runtime). Hot functions are proven on 1000+ inputs and swapped to compiled native code; nothing can hang or crash the host (step, depth, time and size limits). {FORGELANG_CHEATSHEET}"),
            "inputSchema":{"type":"object","properties": eval_props}}),
        json!({"name":"forge_run","description":"Run a WebAssembly guest (WAT text in `source`, or a .wat/.wasm `file`) in the sandbox: fuel and memory limits, no fs/network/env unless `caps` allows it. Returns result, logs, fuel used. Guests can call session ForgeLang functions through host.forge_call.","inputSchema":{"type":"object","properties": run_props}}),
        json!({"name":"forge_run_multi","description":"Run several WASM guests in one process, each in its own sandbox with its own KV namespace. Returns one outcome per guest.","inputSchema":{"type":"object","properties":{"files":{"type":"array","items":{"type":"string"}},"sources":{"type":"array","items":{"type":"string"}},"fuel":{"type":"integer"},"memory_mb":{"type":"integer"}}}}),
        json!({"name":"forge_run_cases","description":"Run a WASM guest (`file` or inline WAT `source`) once per test case (cases: [{args, expect}], ints) and report pass/fail per case. Case args are seeded into the guest KV (arg i at key i, count at key 100).","inputSchema":{"type":"object","properties":{"file":{"type":"string"},"source":{"type":"string"},"function":{"type":"string"},"cases":{"type":"array","items":{"type":"object"}}}}}),
        json!({"name":"forge_profile","description":"Per-function usage in this session (calls, interpreted vs compiled time), hottest first. Before any forge_eval call it profiles the built-in sample functions instead.","inputSchema":{"type":"object","properties":{}}}),
        json!({"name":"forge_optimize","description":"Prove then hot-swap a session function to compiled Rust now. Returns status (swapped, rejected, unsupported, ...), proof counts, speedup and the reason when it did not swap.","inputSchema":{"type":"object","properties":{"function":{"type":"string"},"seed":{"type":"integer"}},"required":["function"]}}),
        json!({"name":"forge_bench","description":"Benchmark the built-in sample functions: interpreter vs optimized vs hand-written Rust.","inputSchema":{"type":"object","properties":{}}}),
        json!({"name":"forge_list_functions","description":"List the session's ForgeLang functions with signatures, whether each is compiled, and optionally their source.","inputSchema":{"type":"object","properties":{"include_source":{"type":"boolean"},"include_builtin":{"type":"boolean","description":"Include the built-in sample functions (default true)."}}}}),
        json!({"name":"forge_kv_get","description":"Get a value from the persistent string KV store (.forge/kv.json, or $FORGE_KV_PATH).","inputSchema":{"type":"object","properties":{"key":{"type":"string"}},"required":["key"]}}),
        json!({"name":"forge_kv_set","description":"Set a value in the persistent string KV store (.forge/kv.json, or $FORGE_KV_PATH).","inputSchema":{"type":"object","properties":{"key":{"type":"string"},"value":{"type":"string"}},"required":["key","value"]}}),
        json!({"name":"forge_kv_list","description":"List all pairs in the persistent KV store (strings and numbers).","inputSchema":{"type":"object","properties":{}}}),
        json!({"name":"forge_kv_get_num","description":"Get a numeric value from the persistent KV store by i32 key.","inputSchema":{"type":"object","properties":{"key":{"type":"integer"}},"required":["key"]}}),
        json!({"name":"forge_kv_set_num","description":"Set a numeric value in the persistent KV store by i32 key.","inputSchema":{"type":"object","properties":{"key":{"type":"integer"},"value":{"type":"integer"}},"required":["key","value"]}}),
    ]
}

/// WASM bytes from `source` (WAT text) or `file`.
fn guest_bytes(args: &Value, tool: &str) -> Result<(Vec<u8>, String), String> {
    if let Some(src) = args.get("source").and_then(|s| s.as_str()) {
        let wasm = wat::parse_str(src).map_err(|e| format!("WAT parse error: {e}"))?;
        return Ok((wasm, "<source>".into()));
    }
    let file = args
        .get("file")
        .and_then(|f| f.as_str())
        .ok_or_else(|| format!("{tool} requires 'source' (WAT text) or 'file'"))?;
    Ok((sandbox::load_wasm_bytes(file)?, file.to_string()))
}

fn run_json(out: &sandbox::RunOutcome) -> Value {
    json!({
        "result": out.result, "str_result": out.str_result, "export": out.export,
        "boot_ms": out.boot_ms, "fuel_used": out.fuel_used, "fuel_limit": out.fuel_limit,
        "logs": out.logs, "logs_str": out.logs_str, "kv": out.kv, "str_kv": out.str_kv,
    })
}

pub fn call_tool(app: &mut ForgeApp, name: &str, args: &Value) -> Result<Value, String> {
    match name {
        "forge_eval" => {
            let req: EvalRequest = serde_json::from_value(args.clone())
                .map_err(|e| format!("bad forge_eval arguments: {e}"))?;
            Ok(eval::eval(app, &req))
        }
        "forge_run" => {
            let (wasm, _) = guest_bytes(args, "forge_run")?;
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
            let out = sandbox::run_wasm_bytes_with_bridge(
                &wasm,
                sandbox::SandboxOptions {
                    fuel,
                    memory_mb: mem,
                    persistent_kv: false,
                    caps,
                    ..Default::default()
                },
                Some(app.bridge_fn()),
            )?;
            Ok(run_json(&out))
        }
        "forge_run_multi" => {
            let mut guests: Vec<(String, Result<Vec<u8>, String>)> = Vec::new();
            if let Some(files) = args.get("files").and_then(|f| f.as_array()) {
                for f in files.iter().filter_map(|v| v.as_str()) {
                    guests.push((f.to_string(), sandbox::load_wasm_bytes(f)));
                }
            }
            if let Some(srcs) = args.get("sources").and_then(|f| f.as_array()) {
                for (i, s) in srcs.iter().filter_map(|v| v.as_str()).enumerate() {
                    guests.push((
                        format!("<source {i}>"),
                        wat::parse_str(s).map_err(|e| format!("WAT parse error: {e}")),
                    ));
                }
            }
            if guests.is_empty() {
                return Err("forge_run_multi requires 'files' or 'sources'".to_string());
            }
            let fuel = args
                .get("fuel")
                .and_then(|f| f.as_u64())
                .unwrap_or(1_000_000);
            let mem = args.get("memory_mb").and_then(|f| f.as_u64()).unwrap_or(16) as usize;
            let mut outcomes = Vec::new();
            for (label, wasm) in guests {
                let out = wasm.and_then(|w| {
                    sandbox::run_wasm_bytes_with_bridge(
                        &w,
                        sandbox::SandboxOptions {
                            fuel,
                            memory_mb: mem,
                            persistent_kv: false,
                            ..Default::default()
                        },
                        Some(app.bridge_fn()),
                    )
                });
                match out {
                    Ok(o) => {
                        let mut j = run_json(&o);
                        j["guest"] = json!(label);
                        outcomes.push(j);
                    }
                    Err(e) => outcomes.push(json!({"guest": label, "error": e})),
                }
            }
            Ok(json!({"guests": outcomes}))
        }
        "forge_run_cases" => {
            let (wasm, _) = guest_bytes(args, "forge_run_cases")?;
            let function = args
                .get("function")
                .and_then(|f| f.as_str())
                .map(|s| s.to_string());
            let cases_arr = args
                .get("cases")
                .and_then(|c| c.as_array())
                .cloned()
                .unwrap_or_default();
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
            let report = crate::cases::run_cases_bytes(
                &wasm,
                &cf,
                &sandbox::SandboxOptions::default(),
                app.bridge_fn(),
            );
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
            let session = app.session_profile();
            if !session.is_empty() {
                let rows: Vec<Value> = session
                    .iter()
                    .map(|(n, u)| {
                        json!({
                            "function": n, "calls": u.calls,
                            "interpreted_calls": u.interp_calls, "interpreted_time": fmt_ns(u.interp_ns),
                            "interpreted_ns": u.interp_ns,
                            "compiled_calls": u.compiled_calls, "compiled_time": fmt_ns(u.compiled_ns),
                            "compiled_ns": u.compiled_ns,
                            "optimized": app.is_optimized(n),
                        })
                    })
                    .collect();
                return Ok(json!({"source": "session", "profile": rows}));
            }
            let calls = ForgeApp::default_profile_calls();
            let stats = app.profile(&calls);
            let rows: Vec<Value> = stats
                .iter()
                .map(|(n, s)| {
                    json!({"function": n, "calls": s.calls, "total_ns": s.total_ns, "avg_ns": s.avg_ns(), "max_ns": s.max_ns})
                })
                .collect();
            Ok(json!({"source": "built-in sample", "profile": rows}))
        }
        "forge_optimize" => {
            let f = args
                .get("function")
                .and_then(|x| x.as_str())
                .ok_or("forge_optimize requires 'function'")?;
            if app.program.get(f).is_none() {
                return Err(format!(
                    "unknown function `{f}`; define it with forge_eval first (known: {})",
                    app.program.names().join(", ")
                ));
            }
            let cfg = ProofConfig {
                seed: args
                    .get("seed")
                    .and_then(|s| s.as_u64())
                    .unwrap_or(DEFAULT_SEED),
                limits: app.limits,
                ..ProofConfig::default()
            };
            let rep = app.optimize_with(f, &cfg);
            let mut j = eval::optimize_json(&rep);
            j["function"] = json!(rep.function);
            j["swapped"] = json!(rep.swapped);
            // Legacy flat fields.
            j["tested"] = json!(rep.tested);
            j["mismatches"] = json!(rep.mismatches);
            j["speedup"] = json!(rep.speedup);
            j["before"] = json!(fmt_ns(rep.before_ns_per_call));
            j["after"] = json!(fmt_ns(rep.after_ns_per_call));
            j["bench_arg"] = json!(rep.bench_arg.iter().map(value_to_json).collect::<Vec<_>>());
            Ok(j)
        }
        "forge_bench" => Ok(crate::bench_json(&mut ForgeApp::new())),
        "forge_list_functions" => {
            let with_src = args
                .get("include_source")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            let with_builtin = args
                .get("include_builtin")
                .and_then(|x| x.as_bool())
                .unwrap_or(true);
            let fns: Vec<Value> = app
                .program
                .names()
                .iter()
                .filter_map(|n| {
                    let def = app.program.get(n)?;
                    let builtin = app.is_builtin(n);
                    if builtin && !with_builtin {
                        return None;
                    }
                    let mut j = json!({
                        "name": n, "signature": def.signature(), "arity": def.arity(),
                        "optimized": app.is_optimized(n), "builtin_sample": builtin,
                    });
                    if with_src {
                        j["source"] = json!(def.src);
                    }
                    Some(j)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn call(app: &mut ForgeApp, id: u64, name: &str, args: Value) -> (Value, bool) {
        let line = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":args}}).to_string();
        let resp = handle_line(app, &line).unwrap();
        let text = resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string();
        let is_error = resp["result"]["isError"].as_bool().unwrap();
        (serde_json::from_str(&text).unwrap(), is_error)
    }

    #[test]
    fn eval_over_mcp_and_session_tools_see_the_function() {
        let mut app = ForgeApp::new();
        let (r, err) = call(
            &mut app,
            1,
            "forge_eval",
            json!({
                "source": "fn word_count(s: str) -> int = { let n = 0; let i = 0; let prev = 32; n }",
                "cases": [{"args": ["a b"], "expect": 0}]
            }),
        );
        assert!(!err);
        assert_eq!(r["ok"], json!(true), "{r:#}");
        let (l, _) = call(
            &mut app,
            2,
            "forge_list_functions",
            json!({"include_builtin": false, "include_source": true}),
        );
        assert_eq!(
            l["functions"][0]["signature"],
            json!("word_count(s: str) -> int")
        );
        assert!(l["functions"][0]["source"]
            .as_str()
            .unwrap()
            .starts_with("fn word_count"));
        let (p, _) = call(&mut app, 3, "forge_profile", json!({}));
        assert_eq!(p["source"], json!("session"));
        assert_eq!(p["profile"][0]["function"], json!("word_count"));
    }

    #[test]
    fn tool_errors_are_results_with_is_error() {
        let mut app = ForgeApp::new();
        let (r, err) = call(&mut app, 1, "forge_optimize", json!({"function": "nope"}));
        assert!(err);
        assert!(r["error"].as_str().unwrap().contains("unknown function"));
        let (r, err) = call(&mut app, 2, "forge_eval", json!({"sauce": "x"}));
        assert!(err);
        assert!(r["error"].as_str().unwrap().contains("unknown field"));
    }

    #[test]
    fn run_inline_wat_source() {
        let mut app = ForgeApp::new();
        app.define("fn triple(n: int) -> int = n * 3").unwrap();
        let wat = r#"(module
          (import "host" "forge_call" (func $call (param i32 i32 i32 i32) (result i64)))
          (memory (export "memory") 1)
          (data (i32.const 0) "triple")
          (func (export "main") (result i32)
            (i64.store (i32.const 64) (i64.const 14))
            (i32.wrap_i64 (call $call (i32.const 0) (i32.const 6) (i32.const 64) (i32.const 1)))))"#;
        let (r, err) = call(&mut app, 1, "forge_run", json!({"source": wat}));
        assert!(!err, "{r}");
        assert_eq!(r["result"], json!(42));
        let (r, err) = call(&mut app, 2, "forge_run", json!({"source": "(module"}));
        assert!(err);
        assert!(r["error"].as_str().unwrap().contains("WAT parse error"));
    }

    #[test]
    fn initialize_carries_instructions() {
        let mut app = ForgeApp::new();
        let resp = handle_line(
            &mut app,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        )
        .unwrap();
        assert!(resp["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("forge_eval"));
        assert!(handle_line(
            &mut app,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#
        )
        .is_none());
    }
}
