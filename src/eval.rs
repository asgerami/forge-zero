//! `forge_eval` / `forge eval`: the agent loop in one call.
//!
//! Define ForgeLang source (optional), run a function on arguments or
//! test cases, and, when the function is hot, prove and hot-swap a
//! compiled version. Every outcome, including the agent's mistakes,
//! is a structured result rather than a protocol error: syntax errors
//! come back with line, column and a hint; runtime errors with the
//! call trace and a hint; failing cases with expected vs actual.

use serde::Deserialize;
use serde_json::{json, Value as Json};

use crate::app::{CallOutcome, DefineReport, Engine, ForgeApp};
use crate::lang::{render_diagnostics, Diagnostic, EvalError, Limits, Value};
use crate::optimizer::{fmt_ns, OptStatus, OptimizeReport, ProofConfig, DEFAULT_SEED};

/// Interpreted time (top-level calls, this session) after which
/// `optimize: "auto"` compiles a function.
pub const HOT_NS: u128 = 20_000_000;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvalRequest {
    /// ForgeLang source to add to the session (replaces functions of
    /// the same name).
    pub source: Option<String>,
    /// Function to run. Optional when the source makes it obvious.
    pub function: Option<String>,
    /// Arguments for a single call.
    pub args: Option<Vec<Json>>,
    /// Test cases.
    pub cases: Option<Vec<CaseSpec>>,
    /// "auto" (default): compile once the function is hot and its
    /// cases pass. "always": compile now. "never": interpreter only.
    pub optimize: Option<String>,
    pub max_steps: Option<u64>,
    pub timeout_ms: Option<u64>,
    /// Seed for the proof's generated inputs.
    pub seed: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseSpec {
    pub args: Vec<Json>,
    pub expect: Option<Json>,
    /// `true`, or a substring the error message must contain.
    pub expect_error: Option<Json>,
    pub name: Option<String>,
}

pub fn json_to_value(j: &Json) -> Result<Value, String> {
    match j {
        Json::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(Value::Int(i))
            } else {
                n.as_f64()
                    .map(Value::Float)
                    .ok_or_else(|| format!("number {n} is out of range"))
            }
        }
        Json::String(s) => Ok(Value::Str(s.clone())),
        Json::Bool(b) => Ok(Value::Int(*b as i64)),
        Json::Array(a) => a
            .iter()
            .map(json_to_value)
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Arr),
        Json::Null => Err("null is not a ForgeLang value".into()),
        Json::Object(_) => Err("objects are not ForgeLang values (use arrays)".into()),
    }
}

pub fn value_to_json(v: &Value) -> Json {
    match v {
        Value::Int(n) => json!(*n),
        Value::Float(x) => {
            if x.is_finite() {
                json!(*x)
            } else {
                json!(format!("{x}"))
            }
        }
        Value::Str(s) => json!(s),
        Value::Arr(a) => Json::Array(a.iter().map(value_to_json).collect()),
    }
}

/// Does an actual value match the expected JSON? Numbers compare by
/// value (an int matches the same float); floats allow a relative
/// error of 1e-9, so 0.1 + 0.2 matches 0.3.
/// A shortened copy of a JSON value for echoing back: long strings and
/// arrays are cut, so a 1 MB argument does not fill the caller's context.
pub fn preview(j: &Json) -> Json {
    const MAX_STR: usize = 200;
    const MAX_ITEMS: usize = 32;
    match j {
        Json::String(s) if s.len() > MAX_STR => {
            let cut = (0..=MAX_STR - 40)
                .rev()
                .find(|i| s.is_char_boundary(*i))
                .unwrap_or(0);
            json!(format!("{}… ({} bytes)", &s[..cut], s.len()))
        }
        Json::Array(a) => {
            let mut out: Vec<Json> = a.iter().take(MAX_ITEMS).map(preview).collect();
            if a.len() > MAX_ITEMS {
                out.push(json!(format!("… ({} items)", a.len())));
            }
            Json::Array(out)
        }
        other => other.clone(),
    }
}

/// Results are returned whole unless they are very large.
fn result_json(j: &mut Json, v: &Value) {
    let full = value_to_json(v);
    if full.to_string().len() > 16 * 1024 {
        j["result"] = preview(&full);
        j["result_truncated"] = json!(true);
    } else {
        j["result"] = full;
    }
}

pub fn matches_expected(expected: &Json, actual: &Value) -> bool {
    match (expected, actual) {
        (Json::Number(n), Value::Int(a)) => match n.as_i64() {
            Some(e) => e == *a,
            None => n.as_f64().map(|e| close(e, *a as f64)).unwrap_or(false),
        },
        (Json::Number(n), Value::Float(a)) => n.as_f64().map(|e| close(e, *a)).unwrap_or(false),
        (Json::Bool(b), Value::Int(a)) => *a == *b as i64,
        (Json::String(s), Value::Str(a)) => s == a,
        (Json::Array(e), Value::Arr(a)) => {
            e.len() == a.len() && e.iter().zip(a).all(|(x, y)| matches_expected(x, y))
        }
        _ => false,
    }
}

fn close(a: f64, b: f64) -> bool {
    a == b || (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0)
}

pub fn diagnostic_json(d: &Diagnostic) -> Json {
    json!({
        "message": d.message, "line": d.line, "column": d.col,
        "source_line": d.line_text, "hint": d.hint,
    })
}

pub fn error_json(e: &EvalError) -> Json {
    json!({
        "kind": e.kind.name(), "message": e.message, "trace": e.trace, "hint": e.hint(),
    })
}

fn define_json(rep: &DefineReport) -> Json {
    json!({
        "defined": rep.defined, "replaced": rep.replaced, "unchanged": rep.unchanged,
        "invalidated": rep.invalidated,
    })
}

pub fn optimize_json(rep: &OptimizeReport) -> Json {
    let mut j = json!({
        "status": rep.status.name(),
        "reason": rep.reason,
        "proof": {
            "seed": rep.seed,
            "passed_inputs": rep.tested,
            "both_failed": rep.both_error,
            "inconclusive": rep.skipped,
            "mismatches": rep.mismatches,
            "examples": rep.mismatch_examples.iter().map(|m| m.describe()).collect::<Vec<_>>(),
            "oracle_checked": rep.oracle_checked,
        },
    });
    if rep.compile_ms > 0 {
        j["compile_ms"] = json!(rep.compile_ms);
        j["proof_ms"] = json!(rep.proof_ms);
    }
    if rep.swapped {
        j["benchmark"] = json!({
            "input": preview(&Json::Array(rep.bench_arg.iter().map(value_to_json).collect())),
            "interpreted": fmt_ns(rep.before_ns_per_call),
            "compiled": fmt_ns(rep.after_ns_per_call),
            "speedup": (rep.speedup * 10.0).round() / 10.0,
        });
        j["rust_source"] = json!(rep.rust_source_path.to_string_lossy());
    }
    j
}

fn fail(stage: &str, message: String, extra: Json) -> Json {
    let mut j = json!({"ok": false, "stage": stage, "message": message});
    if let (Json::Object(m), Json::Object(e)) = (&mut j, extra) {
        m.extend(e);
    }
    j
}

/// Pick the function to run when the request does not name one: the
/// only function in the source, or the only one in the source that no
/// other function in the source calls.
fn pick_function(app: &ForgeApp, names: &[String]) -> Option<String> {
    if names.len() == 1 {
        return Some(names[0].clone());
    }
    let roots: Vec<&String> = names
        .iter()
        .filter(|n| {
            !names.iter().any(|m| {
                m != *n
                    && app
                        .program
                        .get(m)
                        .map(|d| d.callees().contains(n))
                        .unwrap_or(false)
            })
        })
        .collect();
    if roots.len() == 1 {
        Some(roots[0].clone())
    } else {
        None
    }
}

struct Case {
    name: Option<String>,
    args_json: Vec<Json>,
    args: Vec<Value>,
    expect: Option<Json>,
    expect_error: Option<Json>,
}

fn case_json(c: &Case, o: &CallOutcome) -> (Json, bool) {
    let mut j = json!({ "args": preview(&Json::Array(c.args_json.clone())) });
    if let Some(n) = &c.name {
        j["name"] = json!(n);
    }
    let passed = match (&o.result, &c.expect, &c.expect_error) {
        (Ok(v), _, None) => {
            result_json(&mut j, v);
            c.expect.as_ref().map(|e| matches_expected(e, v))
        }
        (Ok(v), _, Some(_)) => {
            result_json(&mut j, v);
            Some(false)
        }
        (Err(e), _, Some(want)) => {
            j["error"] = error_json(e);
            Some(match want {
                Json::String(s) => e.message.contains(s.as_str()),
                Json::Bool(b) => *b,
                _ => true,
            })
        }
        (Err(e), _, None) => {
            j["error"] = error_json(e);
            Some(false)
        }
    };
    if let Some(e) = &c.expect {
        j["expect"] = e.clone();
    }
    if let Some(e) = &c.expect_error {
        j["expect_error"] = e.clone();
    }
    if let Some(p) = passed {
        j["passed"] = json!(p);
    }
    if let Some(s) = o.steps {
        j["steps"] = json!(s);
    }
    j["time"] = json!(fmt_ns(o.ns));
    j["engine"] = json!(o.engine.name());
    (j, passed.unwrap_or(o.result.is_ok()))
}

pub fn eval(app: &mut ForgeApp, req: &EvalRequest) -> Json {
    let mode = req.optimize.clone().unwrap_or_else(|| "auto".into());
    if !["auto", "always", "never"].contains(&mode.as_str()) {
        return fail(
            "request",
            format!("optimize must be \"auto\", \"always\" or \"never\", not {mode:?}"),
            json!({}),
        );
    }
    let defaults = Limits::default();
    let limits = Limits {
        max_steps: req.max_steps.unwrap_or(defaults.max_steps),
        timeout_ms: req.timeout_ms.unwrap_or(defaults.timeout_ms),
        ..app.limits
    };

    // 1. Define.
    let mut defined: Option<DefineReport> = None;
    if let Some(src) = &req.source {
        match app.define(src) {
            Ok(rep) => defined = Some(rep),
            Err(diags) => {
                return fail(
                    "compile",
                    format!(
                        "{} error{} in the source; nothing was defined",
                        diags.len(),
                        if diags.len() == 1 { "" } else { "s" }
                    ),
                    json!({
                        "errors": diags.iter().map(diagnostic_json).collect::<Vec<_>>(),
                        "rendered": render_diagnostics(&diags),
                    }),
                )
            }
        }
    }

    // 2. Which function.
    let names = defined
        .as_ref()
        .map(|d| d.names.clone())
        .unwrap_or_default();
    let has_inputs = req.args.is_some() || req.cases.is_some();
    let function = match (&req.function, has_inputs) {
        (Some(f), _) => Some(f.clone()),
        (None, true) => pick_function(app, &names),
        (None, false) => None,
    };
    let Some(function) = function else {
        if has_inputs {
            return fail(
                "request",
                "say which function to run with `function`".into(),
                json!({"functions": names}),
            );
        }
        // Define only.
        let mut j = json!({"ok": true, "message": "defined; pass args or cases to run a function"});
        if let Some(d) = &defined {
            j["source"] = define_json(d);
            j["signatures"] = json!(d
                .names
                .iter()
                .filter_map(|n| app.program.get(n).map(|f| f.signature()))
                .collect::<Vec<_>>());
        }
        return j;
    };
    let Some(def) = app.program.get(&function).cloned() else {
        let known = app.program.names();
        return fail(
            "request",
            format!("unknown function `{function}`"),
            json!({"functions": known}),
        );
    };

    // 3. Inputs.
    let mut cases: Vec<Case> = Vec::new();
    let specs: Vec<CaseSpec> = match (&req.args, &req.cases) {
        (Some(a), None) => vec![CaseSpec {
            args: a.clone(),
            expect: None,
            expect_error: None,
            name: None,
        }],
        (None, Some(c)) => c.clone(),
        (Some(_), Some(_)) => {
            return fail(
                "request",
                "give either `args` or `cases`, not both".into(),
                json!({}),
            )
        }
        (None, None) if def.params.is_empty() => vec![CaseSpec {
            args: vec![],
            expect: None,
            expect_error: None,
            name: None,
        }],
        (None, None) => {
            return fail(
                "request",
                format!(
                    "`{}` takes arguments; pass `args` or `cases`",
                    def.signature()
                ),
                json!({"signature": def.signature()}),
            )
        }
    };
    for (i, s) in specs.iter().enumerate() {
        let args: Result<Vec<Value>, String> = s.args.iter().map(json_to_value).collect();
        match args {
            Ok(args) => cases.push(Case {
                name: s.name.clone(),
                args_json: s.args.clone(),
                args,
                expect: s.expect.clone(),
                expect_error: s.expect_error.clone(),
            }),
            Err(e) => return fail("input", format!("case {i}: {e}"), json!({})),
        }
    }

    // 4. Run.
    let inputs: Vec<Vec<Value>> = cases.iter().map(|c| c.args.clone()).collect();
    let outcomes = app.run_calls(&function, inputs.clone(), limits);
    let mut results = Vec::new();
    let (mut passed, mut failed, mut errors) = (0, 0, 0);
    let mut all_ok = true;
    for (c, o) in cases.iter().zip(&outcomes) {
        let (j, ok) = case_json(c, o);
        if o.result.is_err() && c.expect_error.is_none() {
            errors += 1;
        }
        if j.get("passed").and_then(|p| p.as_bool()) == Some(true) {
            passed += 1;
        } else if j.get("passed").is_some() {
            failed += 1;
        }
        all_ok &= ok;
        results.push(j);
    }

    // 5. Optimize.
    let optimization = optimize_step(
        app, &function, &mode, all_ok, &cases, &outcomes, limits, req.seed,
    );
    let mut after: Option<Vec<CallOutcome>> = None;
    if optimization.1 {
        // Run the cases again on the compiled version so the response
        // shows its answers and timings.
        after = Some(app.run_calls(&function, inputs, limits));
    }
    let mut opt_json = optimization.0;
    if let Some(after) = &after {
        let before_ns: u128 = outcomes.iter().map(|o| o.ns).sum();
        let after_ns: u128 = after.iter().map(|o| o.ns).sum();
        let same = outcomes
            .iter()
            .zip(after)
            .all(|(a, b)| match (&a.result, &b.result) {
                (Ok(x), Ok(y)) => x.exact_eq(y),
                (Err(_), Err(_)) => true,
                _ => false,
            });
        opt_json["cases_rerun"] = json!({
            "same_results": same,
            "interpreted_total": fmt_ns(before_ns),
            "compiled_total": fmt_ns(after_ns),
        });
        for (j, o) in results.iter_mut().zip(after) {
            j["compiled_time"] = json!(fmt_ns(o.ns));
        }
    }

    let mut out = json!({
        "ok": all_ok,
        "function": function,
        "signature": def.signature(),
        "summary": if req.cases.is_some() {
            json!({"cases": cases.len(), "passed": passed, "failed": failed, "errors": errors})
        } else {
            json!({"calls": cases.len(), "errors": errors})
        },
        "results": results,
        "optimization": opt_json,
    });
    if let Some(d) = &defined {
        out["source"] = define_json(d);
    }
    if !all_ok {
        out["next"] = json!(if errors > 0 {
            "some calls failed: read each error's message, trace and hint, fix the source, and call forge_eval again with it"
        } else {
            "some cases failed: compare result with expect, fix the source, and call forge_eval again with it"
        });
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn optimize_step(
    app: &ForgeApp,
    function: &str,
    mode: &str,
    all_ok: bool,
    cases: &[Case],
    outcomes: &[CallOutcome],
    limits: Limits,
    seed: Option<u64>,
) -> (Json, bool) {
    if mode == "never" {
        return (json!({"status": "off"}), false);
    }
    if app.is_optimized(function) {
        let compiled = outcomes.iter().any(|o| o.engine == Engine::Compiled);
        return (
            json!({"status": "already_optimized", "used_compiled": compiled}),
            false,
        );
    }
    let usage = app.usage(function);
    if mode == "auto" {
        if !all_ok {
            return (
                json!({"status": "skipped", "reason": "cases are failing; optimizing waits until they pass"}),
                false,
            );
        }
        if let Some(prev) = app.previous_failure(function) {
            let mut j = optimize_json(&prev);
            j["status"] = json!("not_retried");
            j["previous_status"] = json!(prev.status.name());
            j["note"] = json!("this code already failed to optimize; auto mode retries after the function changes (optimize: \"always\" retries now)");
            return (j, false);
        }
        if usage.interp_ns < HOT_NS {
            return (
                json!({
                    "status": "skipped",
                    "reason": format!(
                        "not hot yet: {} interpreted in this session, threshold {} (use optimize: \"always\" to compile now)",
                        fmt_ns(usage.interp_ns), fmt_ns(HOT_NS)
                    ),
                }),
                false,
            );
        }
    }
    let extra: Vec<Vec<Value>> = cases
        .iter()
        .zip(outcomes)
        .filter(|(_, o)| o.result.is_ok())
        .map(|(c, _)| c.args.clone())
        .collect();
    let cfg = ProofConfig {
        seed: seed.unwrap_or(DEFAULT_SEED),
        extra,
        limits,
        ..ProofConfig::default()
    };
    let rep = app.optimize_with(function, &cfg);
    let swapped = rep.status == OptStatus::Swapped;
    (optimize_json(&rep), swapped)
}

/// True when a differential proof actually tested inputs (a proof
/// object with zero inputs and zero mismatches means none ran).
pub(crate) fn proof_ran(p: &Json) -> bool {
    ["passed_inputs", "both_failed", "mismatches"]
        .iter()
        .any(|k| p[*k].as_u64().unwrap_or(0) > 0)
}

/// Human-readable rendering of an eval result, for the CLI.
pub fn render_text(j: &Json) -> String {
    let mut out = String::new();
    if j["ok"] == json!(false) && j.get("stage").is_some() {
        out.push_str(&format!(
            "{} error: {}\n",
            j["stage"].as_str().unwrap_or(""),
            j["message"].as_str().unwrap_or("")
        ));
        if let Some(r) = j.get("rendered").and_then(|r| r.as_str()) {
            out.push_str(r);
        }
        return out;
    }
    if let Some(src) = j.get("source") {
        for (k, label) in [
            ("defined", "defined"),
            ("replaced", "replaced"),
            ("invalidated", "dropped compiled"),
        ] {
            let names: Vec<String> = src[k]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            if !names.is_empty() {
                out.push_str(&format!("{label}: {}\n", names.join(", ")));
            }
        }
    }
    if let Some(sig) = j.get("signature").and_then(|s| s.as_str()) {
        out.push_str(&format!("fn {sig}\n"));
    }
    if let Some(results) = j.get("results").and_then(|r| r.as_array()) {
        for r in results {
            let args: Vec<String> = r["args"]
                .as_array()
                .map(|a| a.iter().map(|x| x.to_string()).collect())
                .unwrap_or_default();
            let mark = match r.get("passed").and_then(|p| p.as_bool()) {
                Some(true) => "PASS",
                Some(false) => "FAIL",
                None => "    ",
            };
            let what = if let Some(e) = r.get("error") {
                let mut s = format!(
                    "error [{}]: {}",
                    e["kind"].as_str().unwrap_or(""),
                    e["message"].as_str().unwrap_or("")
                );
                if let Some(t) = e["trace"].as_array().filter(|t| !t.is_empty()) {
                    let t: Vec<&str> = t.iter().filter_map(|x| x.as_str()).collect();
                    s.push_str(&format!("\n         in {}", t.join(" <- ")));
                }
                if let Some(h) = e["hint"].as_str() {
                    s.push_str(&format!("\n         hint: {h}"));
                }
                s
            } else {
                format!("= {}", r["result"])
            };
            let expect = r
                .get("expect")
                .map(|e| format!(" (expected {e})"))
                .unwrap_or_default();
            out.push_str(&format!(
                "{mark} ({}) {what}{expect}  [{} steps, {}, {}]\n",
                args.join(", "),
                r.get("steps")
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "?".into()),
                r["time"].as_str().unwrap_or(""),
                r["engine"].as_str().unwrap_or("")
            ));
        }
    }
    if let Some(s) = j.get("summary").filter(|s| s.get("cases").is_some()) {
        out.push_str(&format!(
            "{} cases: {} passed, {} failed, {} errors\n",
            s["cases"], s["passed"], s["failed"], s["errors"]
        ));
    }
    if let Some(o) = j.get("optimization") {
        let status = o["status"].as_str().unwrap_or("");
        out.push_str(&format!("optimization: {status}"));
        if let Some(r) = o["reason"].as_str() {
            out.push_str(&format!(" ({r})"));
        }
        out.push('\n');
        if let Some(p) = o.get("proof").filter(|p| proof_ran(p)) {
            out.push_str(&format!(
                "  proof: {} inputs agreed, {} failed in both engines, {} mismatches (seed {})\n",
                p["passed_inputs"], p["both_failed"], p["mismatches"], p["seed"]
            ));
        }
        if let Some(b) = o.get("benchmark") {
            out.push_str(&format!(
                "  benchmark {}: interpreted {} -> compiled {} ({}x)\n",
                b["input"],
                b["interpreted"].as_str().unwrap_or(""),
                b["compiled"].as_str().unwrap_or(""),
                b["speedup"]
            ));
        }
    }
    if let Some(n) = j.get("next").and_then(|n| n.as_str()) {
        out.push_str(&format!("next: {n}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(j: Json) -> EvalRequest {
        serde_json::from_value(j).unwrap()
    }

    #[test]
    fn json_values_round_trip_and_match() {
        let v = json_to_value(&json!([1, 2.5, "x", [true]])).unwrap();
        assert_eq!(
            v,
            Value::Arr(vec![
                Value::Int(1),
                Value::Float(2.5),
                Value::Str("x".into()),
                Value::Arr(vec![Value::Int(1)])
            ])
        );
        assert!(matches_expected(&json!(0.3), &Value::Float(0.1 + 0.2)));
        assert!(matches_expected(&json!(2), &Value::Float(2.0)));
        assert!(!matches_expected(&json!(2), &Value::Str("2".into())));
        assert!(json_to_value(&json!({"a": 1})).is_err());
    }

    #[test]
    fn big_values_are_previewed_not_echoed() {
        let p = preview(&json!(["x".repeat(5000), (0..100).collect::<Vec<i32>>()]));
        let s = p[0].as_str().unwrap();
        assert!(s.len() < 200 && s.ends_with("(5000 bytes)"), "{s}");
        assert_eq!(p[1].as_array().unwrap().len(), 33);
        assert_eq!(p[1][32], json!("… (100 items)"));
        let mut app = ForgeApp::new();
        let r = eval(
            &mut app,
            &req(json!({
                "source": "fn dup(s: str) -> str = s + s",
                "args": ["ab".repeat(10_000)]
            })),
        );
        assert_eq!(r["results"][0]["result_truncated"], json!(true));
        assert!(r.to_string().len() < 2000, "{}", r.to_string().len());
    }

    #[test]
    fn a_failed_optimization_is_not_retried_until_the_code_changes() {
        let mut app = ForgeApp::new();
        // Codegen refuses a variable that changes type.
        let src = "fn f(n: int) -> int = { let x = n; x = 0.5; n }";
        let r = eval(
            &mut app,
            &req(json!({"source": src, "args": [1], "optimize": "always"})),
        );
        assert_eq!(r["optimization"]["status"], json!("unsupported"), "{r:#}");
        let r = eval(&mut app, &req(json!({"function": "f", "args": [2]})));
        assert_eq!(r["optimization"]["status"], json!("not_retried"), "{r:#}");
        assert_eq!(r["optimization"]["previous_status"], json!("unsupported"));
        let r = eval(
            &mut app,
            &req(json!({"source": "fn f(n: int) -> int = n", "args": [2]})),
        );
        assert_eq!(r["optimization"]["status"], json!("skipped"), "{r:#}");
    }

    #[test]
    fn every_builtin_compiles_and_is_proven() {
        // One function that touches every builtin, so a broken helper
        // in the generated Rust prelude fails here.
        let mut app = ForgeApp::new();
        let r = eval(
            &mut app,
            &req(json!({
                "source": "fn all(s: str, xs: [int], k: int) -> str = {\n  let fs = [1.5, 2.5]; fs = push(fs, float(k));\n  let n = len(s) + len(xs) + sum_arr(xs) + abs(k) + min(k, 3) + max(k, 3) + int(\"7\") + int(2.9) + find(s, \"a\");\n  let f = mean_arr(fs) + sum_arr(fs) + float(\"0.5\");\n  let c = if len(s) > 0 { code(s, 0) } else { 0 };\n  xs = push(xs, n);\n  str(n) + \":\" + str(f) + \":\" + substr(s, 1, 2) + chr(65 + abs(k) % 26) + str(c) + str(mean_arr(xs))\n}",
                "cases": [{"args": ["banana", [1, 2], 4], "expect": "32:11.166666666666666:anE9811.666666666666666"}],
                "optimize": "always"
            })),
        );
        assert_eq!(r["ok"], json!(true), "{r:#}");
        assert_eq!(r["optimization"]["status"], json!("swapped"), "{r:#}");
        assert_eq!(
            r["optimization"]["cases_rerun"]["same_results"],
            json!(true)
        );
    }

    #[test]
    fn in_place_sort_is_proven_and_compiled() {
        let mut app = ForgeApp::new();
        let r = eval(
            &mut app,
            &req(json!({
                "source": "fn isort(xs: [int]) -> [int] = {\n  let i = 1;\n  while i < len(xs) {\n    let x = xs[i]; let j = i - 1;\n    while j >= 0 && xs[j] > x { xs[j + 1] = xs[j]; j = j - 1; }\n    xs[j + 1] = x;\n    i = i + 1;\n  }\n  xs\n}",
                "cases": [
                    {"args": [[3, 1, 2]], "expect": [1, 2, 3]},
                    {"args": [[]], "expect": []},
                    {"args": [[5, -1, 5, 0]], "expect": [-1, 0, 5, 5]}
                ],
                "optimize": "always"
            })),
        );
        assert_eq!(r["ok"], json!(true), "{r:#}");
        assert_eq!(r["optimization"]["status"], json!("swapped"), "{r:#}");
        assert_eq!(
            r["optimization"]["cases_rerun"]["same_results"],
            json!(true)
        );
    }

    #[test]
    fn the_agent_loop_fix_then_pass_then_optimize() {
        let mut app = ForgeApp::new();
        // Attempt 1: a syntax error, reported with position + hint.
        let r = eval(
            &mut app,
            &req(json!({
                "source": "fn mean(xs: [int]) -> float {\n  sum_arr(xs) / len(xs)\n}",
                "cases": [{"args": [[1, 2, 3]], "expect": 2.0}]
            })),
        );
        assert_eq!(r["ok"], json!(false));
        assert_eq!(r["stage"], json!("compile"));
        assert_eq!(r["errors"][0]["line"], json!(1));
        assert!(r["errors"][0]["hint"].as_str().unwrap().contains("="));

        // Attempt 2: runs, but integer division and an empty input.
        let r = eval(
            &mut app,
            &req(json!({
                "source": "fn mean(xs: [int]) -> float = sum_arr(xs) / len(xs)",
                "cases": [
                    {"args": [[1, 2, 3]], "expect": 2.0},
                    {"args": [[1, 2]], "expect": 1.5},
                    {"args": [[]], "expect": 0.0}
                ]
            })),
        );
        assert_eq!(r["ok"], json!(false));
        assert_eq!(r["summary"]["failed"], json!(2));
        assert_eq!(r["results"][1]["result"], json!(1.0));
        assert_eq!(
            r["results"][2]["error"]["message"],
            json!("division by zero")
        );
        assert!(r["results"][2]["error"]["hint"]
            .as_str()
            .unwrap()
            .contains("guard"));
        assert!(r["next"].as_str().is_some());

        // Attempt 3: fixed. Forced optimization proves and swaps.
        let r = eval(
            &mut app,
            &req(json!({
                "source": "fn mean(xs: [int]) -> float = if len(xs) == 0 { 0.0 } else { float(sum_arr(xs)) / len(xs) }",
                "cases": [
                    {"args": [[1, 2, 3]], "expect": 2.0},
                    {"args": [[1, 2]], "expect": 1.5},
                    {"args": [[]], "expect": 0.0}
                ],
                "optimize": "always"
            })),
        );
        assert_eq!(r["ok"], json!(true), "{r:#}");
        assert_eq!(r["source"]["replaced"], json!(["mean"]));
        assert_eq!(r["optimization"]["status"], json!("swapped"), "{r:#}");
        assert_eq!(
            r["optimization"]["cases_rerun"]["same_results"],
            json!(true)
        );

        // Next call uses the compiled version.
        let r = eval(
            &mut app,
            &req(json!({"function": "mean", "args": [[4, 5]]})),
        );
        assert_eq!(r["results"][0]["result"], json!(4.5));
        assert_eq!(r["results"][0]["engine"], json!("compiled"));
        assert_eq!(r["optimization"]["status"], json!("already_optimized"));

        // Redefining drops the compiled version.
        let r = eval(
            &mut app,
            &req(json!({
                "source": "fn mean(xs: [int]) -> float = 0.0",
                "args": [[1]], "optimize": "never"
            })),
        );
        assert_eq!(r["source"]["invalidated"], json!(["mean"]));
        assert_eq!(r["results"][0]["engine"], json!("interpreter"));
    }

    #[test]
    fn auto_mode_waits_until_hot() {
        let mut app = ForgeApp::new();
        let r = eval(
            &mut app,
            &req(json!({
                "source": "fn inc(n: int) -> int = n + 1",
                "args": [1]
            })),
        );
        assert_eq!(r["optimization"]["status"], json!("skipped"));
        assert!(r["optimization"]["reason"]
            .as_str()
            .unwrap()
            .contains("not hot yet"));
    }

    #[test]
    fn infinite_loop_is_a_result_not_a_hang() {
        let mut app = ForgeApp::new();
        let r = eval(
            &mut app,
            &req(json!({
                "source": "fn spin(n: int) -> int = { while n > 0 { n = n + 1; } n }",
                "args": [1],
                "max_steps": 50000
            })),
        );
        assert_eq!(r["results"][0]["error"]["kind"], json!("step_limit"));
        assert_eq!(r["summary"]["errors"], json!(1));
    }

    #[test]
    fn picks_the_entry_function_and_supports_expect_error() {
        let mut app = ForgeApp::new();
        let r = eval(
            &mut app,
            &req(json!({
                "source": "fn helper(x: int) -> int = 10 / x\nfn main_fn(x: int) -> int = helper(x) + 1",
                "cases": [
                    {"args": [5], "expect": 3},
                    {"args": [0], "expect_error": "division by zero", "name": "zero"}
                ]
            })),
        );
        assert_eq!(r["function"], json!("main_fn"));
        assert_eq!(r["ok"], json!(true), "{r:#}");
        assert_eq!(
            r["results"][1]["error"]["trace"],
            json!(["helper(0)", "main_fn(0)"])
        );
    }

    #[test]
    fn define_only_and_request_errors() {
        let mut app = ForgeApp::new();
        let r = eval(
            &mut app,
            &req(json!({"source": "fn a(x: int) -> int = x\nfn b(y: str) -> int = len(y)"})),
        );
        assert_eq!(r["ok"], json!(true));
        assert_eq!(
            r["signatures"],
            json!(["a(x: int) -> int", "b(y: str) -> int"])
        );
        let r = eval(&mut app, &req(json!({"function": "a"})));
        assert_eq!(r["stage"], json!("request"));
        let r = eval(&mut app, &req(json!({"function": "nope", "args": []})));
        assert!(r["message"].as_str().unwrap().contains("unknown function"));
        let r = eval(&mut app, &req(json!({"function": "a", "args": ["x"]})));
        assert_eq!(r["results"][0]["error"]["kind"], json!("type_error"));
    }
}
