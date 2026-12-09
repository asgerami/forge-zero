//! Test cases for a WASM guest (v0.5).
//!
//! File format (`examples/fib_cases.json`):
//! ```json
//! {"function": "fib", "cases": [{"args": [10], "expect": 55}]}
//! ```
//! How a case runs: the guest is run once per case, with the
//! case args seeded into its numeric KV — arg `i` at key `i`,
//! the arg count at key 100, and the function name (if given)
//! in string KV under `"__function__"`. The guest is expected
//! to read its input from KV and return the result from `main`
//! (see `examples/case_runner.wat` for a bridge guest and
//! `examples/case_fib.wat` for a plain WASM guest). The
//! result is compared to `expect` as an i32; a case passes
//! when they are equal. A guest error is a failed case, not
//! a crash of the whole run.

use std::collections::HashMap;

use serde::Deserialize;

use crate::app::ForgeApp;
use crate::sandbox::{self, SandboxOptions};

#[derive(Debug, Clone, Deserialize)]
pub struct CasesFile {
    pub function: Option<String>,
    pub cases: Vec<Case>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Case {
    pub args: Vec<i64>,
    pub expect: i64,
}

#[derive(Debug, Clone)]
pub struct CaseResult {
    pub args: Vec<i64>,
    pub expect: i64,
    pub actual: Option<i64>,
    pub passed: bool,
    pub fuel_used: u64,
    pub logs: Vec<i32>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CasesReport {
    pub function: Option<String>,
    pub results: Vec<CaseResult>,
    pub passed: usize,
    pub failed: usize,
}

impl CasesReport {
    pub fn all_passed(&self) -> bool {
        self.failed == 0 && !self.results.is_empty()
    }
}

pub fn load_cases(path: &str) -> Result<CasesFile, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("cannot read cases file {path}: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("cannot parse cases file {path}: {e}"))
}

/// Run `guest_path` once per case, with a fresh default app behind
/// the ForgeLang bridge.
pub fn run_cases(guest_path: &str, cases: &CasesFile, opts: &SandboxOptions) -> CasesReport {
    let app = ForgeApp::new();
    match sandbox::load_wasm_bytes(guest_path) {
        Ok(wasm) => run_cases_bytes(&wasm, cases, opts, app.bridge_fn()),
        Err(e) => all_failed(cases, e),
    }
}

fn all_failed(cases: &CasesFile, e: String) -> CasesReport {
    let results: Vec<CaseResult> = cases
        .cases
        .iter()
        .map(|c| CaseResult {
            args: c.args.clone(),
            expect: c.expect,
            actual: None,
            passed: false,
            fuel_used: 0,
            logs: Vec::new(),
            error: Some(e.clone()),
        })
        .collect();
    let failed = results.len();
    CasesReport {
        function: cases.function.clone(),
        results,
        passed: 0,
        failed,
    }
}

/// Run a compiled guest once per case. Each run is a fresh sandbox
/// (own KV, fuel), so cases cannot leak state into each other; the
/// bridge is shared, so they all see the same ForgeLang program.
pub fn run_cases_bytes(
    wasm: &[u8],
    cases: &CasesFile,
    opts: &SandboxOptions,
    bridge: sandbox::BridgeFn,
) -> CasesReport {
    let mut results = Vec::new();
    for case in &cases.cases {
        let mut seed_kv: HashMap<i32, i32> = HashMap::new();
        for (i, a) in case.args.iter().enumerate() {
            seed_kv.insert(i as i32, *a as i32);
        }
        seed_kv.insert(100, case.args.len() as i32);
        let mut seed_str_kv: HashMap<String, String> = HashMap::new();
        if let Some(f) = &cases.function {
            seed_str_kv.insert("__function__".to_string(), f.clone());
        }
        let mut run_opts = opts.clone();
        run_opts.seed_kv = seed_kv;
        run_opts.seed_str_kv = seed_str_kv;
        let outcome = sandbox::run_wasm_bytes_with_bridge(wasm, run_opts, Some(bridge.clone()));
        match outcome {
            Ok(out) => {
                let actual = out.result as i64;
                results.push(CaseResult {
                    args: case.args.clone(),
                    expect: case.expect,
                    actual: Some(actual),
                    passed: actual == case.expect,
                    fuel_used: out.fuel_used,
                    logs: out.logs,
                    error: None,
                });
            }
            Err(e) => results.push(CaseResult {
                args: case.args.clone(),
                expect: case.expect,
                actual: None,
                passed: false,
                fuel_used: 0,
                logs: Vec::new(),
                error: Some(e),
            }),
        }
    }
    let passed = results.iter().filter(|r| r.passed).count();
    let failed = results.len() - passed;
    CasesReport {
        function: cases.function.clone(),
        results,
        passed,
        failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cases_file() {
        let c = serde_json::from_str::<CasesFile>(
            r#"{"function": "fib", "cases": [{"args": [10], "expect": 55}, {"args": [0], "expect": 0}]}"#,
        )
        .unwrap();
        assert_eq!(c.function.as_deref(), Some("fib"));
        assert_eq!(c.cases.len(), 2);
        assert_eq!(c.cases[0].expect, 55);
    }
}
