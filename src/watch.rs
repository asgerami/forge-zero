//! `forge watch`: watch a ForgeLang file, profile it, and
//! auto-optimize hot functions when they cross a threshold.
//!
//! Watching is done by polling the file's mtime every 500 ms.
//! That is deliberate: no new dependency (no `notify` crate), and
//! polling is honest about what it costs. Ctrl-C stops the loop
//! (default SIGINT handling terminates the process).

use std::time::{Duration, SystemTime};

use crate::app::ForgeApp;
use crate::lang::Value;
use crate::optimizer::fmt_ns;

/// Total profile time a function must reach before it is
/// auto-optimized (1 ms of inclusive profile time).
pub const DEFAULT_THRESHOLD_NS: u128 = 1_000_000;

#[derive(Debug, Clone)]
pub struct WatchReport {
    pub function: Option<String>,
    pub hottest_total_ns: u128,
    pub swapped: bool,
    pub speedup: f64,
    pub result: Option<Value>,
    pub optimized: bool,
}

fn bench_arg_for(name: &str) -> Vec<Value> {
    crate::optimizer::bench_arg_for(name)
}

/// One profile -> (maybe) optimize -> re-run cycle for `path`.
/// Returns a report describing what happened.
pub fn watch_once(path: &str, threshold_ns: u128) -> Result<WatchReport, String> {
    let src = std::fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}"))?;
    let app = ForgeApp::from_source(&src);

    // Profile the functions this program actually defines.
    let mut calls: Vec<(String, Vec<Value>)> = ForgeApp::default_profile_calls()
        .into_iter()
        .filter(|(n, _)| app.program.get(n).is_some())
        .collect();
    for name in app.program.names() {
        if !calls.iter().any(|(n, _)| n == &name) {
            let arity = app.program.get(&name).map(|f| f.params.len()).unwrap_or(1);
            let arg = if arity == 2 {
                vec![Value::Int(10), Value::Int(6)]
            } else {
                vec![Value::Int(10)]
            };
            calls.push((name, arg));
        }
    }
    let stats = app.profile(&calls);
    if stats.is_empty() {
        println!("watch: no functions profiled in {path}");
        return Ok(WatchReport {
            function: None,
            hottest_total_ns: 0,
            swapped: false,
            speedup: 0.0,
            result: None,
            optimized: false,
        });
    }
    let (hottest, stat) = &stats[0];
    println!(
        "watch: hottest function is {hottest} ({} total, {} calls)",
        fmt_ns(stat.total_ns),
        stat.calls
    );
    if stat.total_ns < threshold_ns {
        println!(
            "watch: {hottest} is below the auto-optimize threshold ({}), not optimizing",
            fmt_ns(threshold_ns)
        );
        return Ok(WatchReport {
            function: Some(hottest.clone()),
            hottest_total_ns: stat.total_ns,
            swapped: false,
            speedup: 0.0,
            result: None,
            optimized: false,
        });
    }
    let rep = app.optimize(hottest)?;
    println!(
        "watch: optimized {hottest}: proof tested={} mismatches={} swapped={} speedup={:.1}x",
        rep.tested, rep.mismatches, rep.swapped, rep.speedup
    );
    let bench_arg = bench_arg_for(hottest);
    let (value, used_opt) = app.call_value(hottest, &bench_arg)?;
    println!(
        "watch: after hot-swap, {hottest}({}) = {value} (optimized={used_opt})",
        crate::fmt_args(&bench_arg)
    );
    Ok(WatchReport {
        function: Some(hottest.clone()),
        hottest_total_ns: stat.total_ns,
        swapped: rep.swapped,
        speedup: rep.speedup,
        result: Some(value),
        optimized: used_opt,
    })
}

/// Poll `path` for changes and run a cycle on every change.
/// Runs one cycle immediately, then polls mtime every 500 ms.
/// Returns only on I/O error; Ctrl-C terminates the process.
pub fn watch_loop(path: &str, threshold_ns: u128) -> Result<(), String> {
    println!("watching {path} (poll every 500 ms, Ctrl-C to stop)");
    let mut last: Option<SystemTime> = None;
    loop {
        let mtime = std::fs::metadata(path)
            .map_err(|e| format!("cannot stat {path}: {e}"))?
            .modified()
            .ok();
        if last.is_none() || mtime != last {
            last = mtime;
            match watch_once(path, threshold_ns) {
                Ok(_) => {}
                Err(e) => eprintln!("watch cycle failed: {e}"),
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_once_optimizes_fib() {
        let path = std::env::temp_dir().join("forge-zero-watch-test.forge");
        std::fs::write(&path, crate::lang::DEFAULT_PROGRAM).unwrap();
        let rep = watch_once(path.to_str().unwrap(), DEFAULT_THRESHOLD_NS).unwrap();
        assert_eq!(rep.function.as_deref(), Some("fib"));
        assert!(rep.swapped, "fib should auto-optimize");
        assert!(rep.speedup > 5.0, "speedup {}", rep.speedup);
        assert_eq!(rep.result, Some(Value::Int(75025)));
        assert!(rep.optimized);
        let _ = std::fs::remove_file(&path);
    }
}
