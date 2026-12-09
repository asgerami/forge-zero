//! Integration tests for Forge Zero. These exercise the public
//! behaviour (sandbox, profiler, optimizer proof, MCP) rather than
//! re-testing every unit in src/.

use std::io::Write;
use std::process::{Command, Stdio};

fn forge_bin() -> std::path::PathBuf {
    // Cargo sets CARGO_BIN_EXE_<name> for integration tests to the
    // exact path of the built binary. The old code guessed the path
    // from current_exe, which was wrong in this toolchain layout
    // (tests run from target/debug/build/.../out/), so every
    // integration test silently skipped. Use the env var instead.
    std::path::PathBuf::from(env!("CARGO_BIN_EXE_forge"))
}

#[test]
fn cli_help_and_demo_smoke() {
    let bin = forge_bin();
    assert!(bin.exists(), "forge binary missing at {}", bin.display());
    let out = Command::new(&bin).arg("--help").output().unwrap();
    assert!(out.status.success());
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("forge"));
}

#[test]
fn kv_persists_across_cli_invocations() {
    let bin = forge_bin();
    assert!(bin.exists(), "forge binary missing at {}", bin.display());
    let kv_path = std::env::temp_dir().join("forge-zero-integration-kv.json");
    let _ = std::fs::remove_file(&kv_path);
    let set = Command::new(&bin)
        .env("FORGE_KV_PATH", &kv_path)
        .args(["kv", "set", "hello", "world"])
        .output()
        .unwrap();
    assert!(
        set.status.success(),
        "kv set failed: {:?}",
        String::from_utf8_lossy(&set.stderr)
    );
    // A second process invocation sees the value: persistence works.
    let get = Command::new(&bin)
        .env("FORGE_KV_PATH", &kv_path)
        .args(["kv", "get", "hello"])
        .output()
        .unwrap();
    assert!(get.status.success());
    assert_eq!(String::from_utf8_lossy(&get.stdout).trim(), "world");
    let missing = Command::new(&bin)
        .env("FORGE_KV_PATH", &kv_path)
        .args(["kv", "get", "nope"])
        .output()
        .unwrap();
    assert!(!missing.status.success(), "missing key should exit 1");
    let list = Command::new(&bin)
        .env("FORGE_KV_PATH", &kv_path)
        .args(["kv", "list"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&list.stdout).contains("hello = world"));
    let _ = std::fs::remove_file(&kv_path);
}

#[test]
fn hello_str_guest_returns_string() {
    let bin = forge_bin();
    assert!(bin.exists(), "forge binary missing at {}", bin.display());
    let out = Command::new(&bin)
        .args(["run", "examples/hello_str.wat"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "run hello_str failed: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("hello from forge"), "output: {s}");
    assert!(s.contains("greeting"), "output: {s}");
}

#[test]
fn watch_once_optimizes() {
    let bin = forge_bin();
    assert!(bin.exists(), "forge binary missing at {}", bin.display());
    let out = Command::new(&bin)
        .args(["watch", "examples/fib.forge", "--once"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "watch --once failed: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("fib"), "output: {s}");
    assert!(s.contains("optimized=true"), "output: {s}");
}

#[test]
fn bench_table_has_hand_written_column() {
    let bin = forge_bin();
    assert!(bin.exists(), "forge binary missing at {}", bin.display());
    let out = Command::new(&bin).arg("bench").output().unwrap();
    assert!(out.status.success());
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("hand-written"), "bench output: {s}");
    assert!(s.contains("fib"), "bench output: {s}");
    assert!(s.contains("float_sum"), "bench output: {s}");
    assert!(s.contains("str_len"), "bench output: {s}");
    assert!(s.contains("arr_total"), "bench output: {s}");
    assert!(s.contains("arr_mean"), "bench output: {s}");
}

#[test]
fn mcp_tools_list_via_stdio() {
    let bin = forge_bin();
    assert!(bin.exists(), "forge binary missing at {}", bin.display());
    let mut child = Command::new(&bin)
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let req = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\",\"params\":{}}\n";
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(req.as_bytes())
        .unwrap();
    // close stdin so serve exits after answering
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("forge_run"), "tools/list response: {s}");
    assert!(s.contains("forge_optimize"), "tools/list response: {s}");
}

#[test]
fn optimize_float_sum_via_cli() {
    let bin = forge_bin();
    assert!(bin.exists(), "forge binary missing at {}", bin.display());
    let out = Command::new(&bin)
        .args(["optimize", "--fn", "float_sum"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "optimize float_sum failed: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("swapped: true"), "output: {s}");
    assert!(s.contains("500500.0"), "output: {s}");
}

#[test]
fn optimize_str_len_and_arr_total_via_cli() {
    let bin = forge_bin();
    for f in ["str_len", "arr_total"] {
        let out = Command::new(&bin)
            .args(["optimize", "--fn", f])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "optimize {f} failed: {:?}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("swapped: true"),
            "optimize {f} did not swap"
        );
    }
}
