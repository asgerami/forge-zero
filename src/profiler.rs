//! Profiler: per-function call counts and inclusive wall time.
//!
//! Inclusive time is recorded: a fib(20) call includes the time of all
//! the recursive fib calls it makes. That is the honest number for
//! "how expensive is this function in practice", and it is what makes
//! fib look hot. `bench` in main.rs measures exclusive per-call wall
//! time separately, so the two views are not confused.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

#[derive(Debug, Clone, Default)]
pub struct FnStats {
    pub calls: u64,
    pub total_ns: u128,
    pub max_ns: u128,
}

impl FnStats {
    pub fn avg_ns(&self) -> u128 {
        if self.calls == 0 {
            0
        } else {
            self.total_ns / self.calls as u128
        }
    }
}

#[derive(Debug, Default)]
pub struct Profiler {
    inner: Mutex<HashMap<String, FnStats>>,
}

impl Profiler {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn record(&self, name: &str, d: Duration) {
        let ns = d.as_nanos();
        let mut m = self.inner.lock().unwrap();
        let e = m.entry(name.to_string()).or_default();
        e.calls += 1;
        e.total_ns += ns;
        if ns > e.max_ns {
            e.max_ns = ns;
        }
    }
    pub fn snapshot(&self) -> Vec<(String, FnStats)> {
        let m = self.inner.lock().unwrap();
        let mut v: Vec<(String, FnStats)> = m.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        // sorted by total time, hottest first
        v.sort_by(|a, b| b.1.total_ns.cmp(&a.1.total_ns));
        v
    }
    pub fn calls(&self, name: &str) -> u64 {
        self.inner.lock().unwrap().get(name).map(|s| s.calls).unwrap_or(0)
    }
    pub fn clear(&self) {
        self.inner.lock().unwrap().clear();
    }
}
