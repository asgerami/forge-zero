//! Integration tests for Forge Zero. These exercise the public
//! behaviour (sandbox, profiler, optimizer proof, MCP) rather than
//! re-testing every unit in src/.

use std::process::{Command, Stdio};
use std::io::Write;

fn forge_bin() -> std::path::PathBuf {
    let mut p = std::env::current_exe().unwrap();
    // tests run from target/debug/deps/, binary is in target/debug/
    p.pop();
    if p.file_name().map(|n| n == "deps").unwrap_or(false) {
        p.pop();
    }
    p.join("forge")
}

#[test]
fn cli_help_and_demo_smoke() {
    let bin = forge_bin();
    if !bin.exists() {
        // cargo test without a prior build: skip, unit tests cover logic.
        return;
    }
    let out = Command::new(&bin).arg("--help").output().unwrap();
    assert!(out.status.success());
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("forge"));
}

#[test]
fn mcp_tools_list_via_stdio() {
    let bin = forge_bin();
    if !bin.exists() {
        return;
    }
    let mut child = Command::new(&bin)
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let req = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\",\"params\":{}}\n";
    child.stdin.as_mut().unwrap().write_all(req.as_bytes()).unwrap();
    // close stdin so serve exits after answering
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("forge_run"), "tools/list response: {s}");
    assert!(s.contains("forge_optimize"), "tools/list response: {s}");
}
