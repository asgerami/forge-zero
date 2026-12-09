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
fn numeric_kv_persists_across_cli_invocations() {
    let bin = forge_bin();
    assert!(bin.exists(), "forge binary missing at {}", bin.display());
    let kv_path = std::env::temp_dir().join("forge-zero-integration-num-kv.json");
    let _ = std::fs::remove_file(&kv_path);
    let set = Command::new(&bin)
        .env("FORGE_KV_PATH", &kv_path)
        .args(["kv", "set-num", "3", "99"])
        .output()
        .unwrap();
    assert!(
        set.status.success(),
        "kv set-num failed: {:?}",
        String::from_utf8_lossy(&set.stderr)
    );
    // A second process invocation sees the value: persistence works.
    let get = Command::new(&bin)
        .env("FORGE_KV_PATH", &kv_path)
        .args(["kv", "get-num", "3"])
        .output()
        .unwrap();
    assert!(get.status.success());
    assert_eq!(String::from_utf8_lossy(&get.stdout).trim(), "99");
    let missing = Command::new(&bin)
        .env("FORGE_KV_PATH", &kv_path)
        .args(["kv", "get-num", "4"])
        .output()
        .unwrap();
    assert!(
        !missing.status.success(),
        "missing numeric key should exit 1"
    );
    let list = Command::new(&bin)
        .env("FORGE_KV_PATH", &kv_path)
        .args(["kv", "list"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&list.stdout).contains("3 = 99"),
        "list: {}",
        String::from_utf8_lossy(&list.stdout)
    );
    // String and numeric KV share one file: the string set earlier
    // in this file's sibling test used a different path, so here
    // set a string too and check both survive together.
    let set2 = Command::new(&bin)
        .env("FORGE_KV_PATH", &kv_path)
        .args(["kv", "set", "hello", "world"])
        .output()
        .unwrap();
    assert!(set2.status.success());
    let get2 = Command::new(&bin)
        .env("FORGE_KV_PATH", &kv_path)
        .args(["kv", "get-num", "3"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&get2.stdout).trim(), "99");
    let _ = std::fs::remove_file(&kv_path);
}

#[test]
fn bridge_guest_calls_forge_functions_via_cli() {
    let bin = forge_bin();
    assert!(bin.exists(), "forge binary missing at {}", bin.display());
    let out = Command::new(&bin)
        .args(["run", "examples/bridge.wat"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "run bridge.wat failed: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let s = String::from_utf8_lossy(&out.stdout);
    // fib(10)=55, sum(100)=5050, gcd(1071,462)=21
    assert!(s.contains("logs: [55, 5050, 21]"), "output: {s}");
}

#[test]
fn release_binary_stays_under_6mb() {
    // The release binary is the shipped artifact. It only exists
    // if a release build has been done in this checkout; skip (do
    // not fail) when it has not, so `cargo test` stays green on a
    // fresh checkout without a release build.
    let release = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("release")
        .join("forge");
    if !release.exists() {
        eprintln!("release binary not built, skipping size check");
        return;
    }
    let size = std::fs::metadata(&release).unwrap().len();
    assert!(
        size < 6 * 1024 * 1024,
        "release binary is {size} bytes, over the 6 MiB budget"
    );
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
    // The hottest function varies run to run (in debug builds
    // is_prime_from can beat fib on total profile time), so do
    // not assert a specific function name here — that made this
    // test flaky. Assert that *some* function was optimized.
    assert!(s.contains("optimized=true"), "output: {s}");
    assert!(s.contains("swapped=true"), "output: {s}");
    assert!(s.contains("watch --once done"), "output: {s}");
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
fn fs_scoped_read_write_via_cli() {
    let bin = forge_bin();
    assert!(bin.exists(), "forge binary missing at {}", bin.display());
    let dir = std::env::temp_dir().join("forge-zero-integration-fs");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("guest-data")).unwrap();
    let caps = dir.join("caps.json");
    std::fs::write(
        &caps,
        format!(
            "{{\"fs\": {{\"allowed_dir\": {:?}, \"read\": true, \"write\": true}}}}",
            dir.join("guest-data").to_string_lossy()
        ),
    )
    .unwrap();
    let out = Command::new(&bin)
        .args(["run", "examples/fs.wat", "--caps", caps.to_str().unwrap()])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("FORGE_KV_PATH", dir.join("kv.json"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "fs guest failed: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("hello from guest"), "output: {s}");
    assert_eq!(
        std::fs::read_to_string(dir.join("guest-data").join("out.txt")).unwrap(),
        "hello from guest"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fs_escape_outside_allowed_dir_fails() {
    let bin = forge_bin();
    assert!(bin.exists(), "forge binary missing at {}", bin.display());
    // A guest that writes ../escape.txt: the host must return -1,
    // and the file must not appear outside the allowed dir.
    let wat = r#"
    (module
      (import "host" "fs_write" (func $w (param i32 i32 i32 i32) (result i32)))
      (memory (export "memory") 1)
      (data (i32.const 0) "../escape.txt")
      (data (i32.const 32) "x")
      (func (export "main") (result i32)
        (call $w (i32.const 0) (i32.const 13) (i32.const 32) (i32.const 1))))
    "#;
    let dir = std::env::temp_dir().join("forge-zero-integration-fs-escape");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("guest-data")).unwrap();
    let guest = dir.join("escape.wat");
    std::fs::write(&guest, wat).unwrap();
    let caps = dir.join("caps.json");
    std::fs::write(
        &caps,
        format!(
            "{{\"fs\": {{\"allowed_dir\": {:?}, \"read\": true, \"write\": true}}}}",
            dir.join("guest-data").to_string_lossy()
        ),
    )
    .unwrap();
    let out = Command::new(&bin)
        .args([
            "run",
            guest.to_str().unwrap(),
            "--caps",
            caps.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("result: -1"),
        "output: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(!dir.join("escape.txt").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn multi_guest_kv_isolation_via_cli() {
    let bin = forge_bin();
    assert!(bin.exists(), "forge binary missing at {}", bin.display());
    // Two guests that both write kv key 3, with different values.
    let dir = std::env::temp_dir().join("forge-zero-integration-multi");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (name, v) in [("a.wat", 99), ("b.wat", 7)] {
        let wat = format!(
            r#"(module
              (import "host" "kv_put" (func $put (param i32 i32)))
              (import "host" "kv_get" (func $get (param i32) (result i32)))
              (func (export "main") (result i32)
                (call $put (i32.const 3) (i32.const {v}))
                (call $get (i32.const 3))))"#
        );
        std::fs::write(dir.join(name), wat).unwrap();
    }
    let out = Command::new(&bin)
        .args([
            "run-multi",
            dir.join("a.wat").to_str().unwrap(),
            dir.join("b.wat").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "run-multi failed: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(
        s.contains("guest 0") && s.contains("result=99"),
        "output: {s}"
    );
    assert!(
        s.contains("guest 1") && s.contains("result=7"),
        "output: {s}"
    );
    assert!(s.contains("2 guests, 0 failed"), "output: {s}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cases_pass_and_fail_via_cli() {
    let bin = forge_bin();
    assert!(bin.exists(), "forge binary missing at {}", bin.display());
    // Bridge cases: all pass.
    let out = Command::new(&bin)
        .args([
            "run",
            "examples/case_runner.wat",
            "--cases",
            "examples/bridge_cases.json",
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "bridge cases failed: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("4 passed, 0 failed"), "output: {s}");
    // A deliberately wrong expectation: must fail (exit 1).
    let dir = std::env::temp_dir().join("forge-zero-integration-cases");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bad = dir.join("bad.json");
    std::fs::write(&bad, r#"{"cases": [{"args": [10], "expect": 56}]}"#).unwrap();
    let out = Command::new(&bin)
        .args([
            "run",
            "examples/case_fib.wat",
            "--cases",
            bad.to_str().unwrap(),
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(!out.status.success(), "wrong expectation should fail");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("FAIL"),
        "output: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rust_guest_wasm_runs_via_cli() {
    let bin = forge_bin();
    assert!(bin.exists(), "forge binary missing at {}", bin.display());
    let guest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("examples")
        .join("rust-guest")
        .join("guest.wasm");
    if !guest.exists() {
        eprintln!("rust guest wasm not built, skipping (build it with: cd examples/rust-guest && cargo build --release --target wasm32-unknown-unknown)");
        return;
    }
    let out = Command::new(&bin)
        .args(["run", guest.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "rust guest failed: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("result: 99"), "output: {s}");
    assert!(s.contains("logs: [42]"), "output: {s}");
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

#[test]
fn eval_defines_tests_and_reports_errors_via_cli() {
    let bin = forge_bin();
    let out = Command::new(&bin)
        .args([
            "eval",
            "examples/words.forge",
            "--cases",
            "examples/words_cases.json",
            "--optimize",
            "always",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let j: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(j["ok"], serde_json::json!(true), "{j:#}");
    assert_eq!(j["summary"]["passed"], serde_json::json!(4));
    assert_eq!(
        j["optimization"]["status"],
        serde_json::json!("swapped"),
        "{j:#}"
    );

    // A compile error: exit 2, position and hint on stdout.
    let out = Command::new(&bin)
        .args(["eval", "-e", "fn f(n: int) -> int = n * m", "--args", "[1]"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(
        s.contains("line 1, column 27") && s.contains("did you mean `n`?"),
        "{s}"
    );
}

#[test]
fn agent_bench_reference_solutions_pass() {
    // Every task in the agent benchmark must be solvable in ForgeLang:
    // its reference solution passes its examples and hidden cases.
    let bin = forge_bin();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(root.join("bench/agent/tasks.json")).unwrap();
    let doc: serde_json::Value = serde_json::from_str(&text).unwrap();
    let tasks = doc["tasks"].as_array().unwrap();
    assert!(tasks.len() >= 20);
    let dir = std::env::temp_dir().join(format!("forge-bench-check-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for t in tasks {
        let id = t["id"].as_str().unwrap();
        let src: Vec<&str> = t["reference"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l.as_str().unwrap())
            .collect();
        let mut cases = t["examples"].as_array().unwrap().clone();
        cases.extend(t["hidden"].as_array().unwrap().iter().cloned());
        let cases_path = dir.join(format!("{id}.json"));
        std::fs::write(
            &cases_path,
            serde_json::json!({ "cases": cases }).to_string(),
        )
        .unwrap();
        let function = t["signature"]
            .as_str()
            .unwrap()
            .split('(')
            .next()
            .unwrap()
            .trim();
        let out = Command::new(&bin)
            .args([
                "eval",
                "-e",
                &src.join("\n"),
                "--fn",
                function,
                "--optimize",
                "never",
                "--json",
                "--cases",
            ])
            .arg(&cases_path)
            .output()
            .unwrap();
        let j: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "{id}: bad output ({e}): {}",
                String::from_utf8_lossy(&out.stdout)
            )
        });
        assert_eq!(j["ok"], serde_json::json!(true), "{id}: {j:#}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
