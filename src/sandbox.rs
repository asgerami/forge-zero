//! WASM microkernel / sandbox, built on wasmi (pure Rust, no wasmtime).
//!
//! Capability sandbox by default:
//!   - NO filesystem, NO network, NO env, NO host calls except an
//!     explicit allow-list (see below).
//!   - Fuel metering: every guest runs with a finite fuel budget.
//!     An infinite loop runs out of fuel and traps instead of hanging.
//!   - Memory limit via wasmi StoreLimits (default 16 MiB).
//!   - Guests are validated by wasmi before they run: invalid WASM
//!     is rejected, it never executes.
//!
//! The `wat` crate parses .wat text to WASM bytes, so guests can be
//! written as readable .wat files in examples/.
//!
//! Host allow-list (v0.2):
//!   - `host.log` / `host.kv_put` / `host.kv_get`: numeric i32 KV (v0.1).
//!   - `host.log_str(ptr, len)`: log a UTF-8 string from guest memory.
//!   - `host.kv_put_str(kptr, klen, vptr, vlen)`: string KV put.
//!   - `host.kv_get_str(kptr, klen, out_ptr, out_cap) -> i32`: string
//!     KV get. Returns bytes written, -1 if the key is missing, -2
//!     if the output buffer is too small.
//!
//! String protocol (v0.2): strings live in the guest's linear memory
//! (exported as `"memory"`). A guest passes a string as (ptr, len)
//! to a host function. To *return* a string, a guest exports
//! `main_str` as `() -> i64` packing `(len << 32) | ptr`; the host
//! reads `memory[ptr..ptr+len]`, bounds-checked, and decodes it as
//! UTF-8 (lossy). Max string length is 1 MiB. See
//! `examples/hello_str.wat`.
//!
//! Persistent KV (v0.2 strings, v0.4 numbers): by default sandbox
//! KV is in-memory and namespaced per guest. With
//! `SandboxOptions { persistent_kv: true }` (CLI:
//! `forge run --persistent-kv`, or env `FORGE_PERSISTENT_KV=1`)
//! both the string and the numeric KV are loaded from the
//! persistent store (`crate::kv::KvStore`, `.forge/kv.json` in the
//! CWD, or `$FORGE_KV_PATH`) at start and flushed back when the
//! guest finishes cleanly.
//!
//! ForgeLang bridge (v0.4): a guest may import
//! `host.forge_call(name_ptr, name_len, args_ptr, args_count) -> i64`
//! to call a ForgeLang function by name. The name is a string in
//! guest memory; the args are i64 values in guest memory
//! (`args_count` of them, little-endian, at `args_ptr`). The call
//! is dispatched through the host's ForgeApp (interpreter, or the
//! compiled version if that function was hot-swapped). The return
//! is the i64 result, or the bit pattern of an f64 result
//! (`f64::to_bits` as i64) — the guest knows which from the
//! function it called. Unknown function, wrong arg count, or a
//! string/array result returns `i64::MIN` and logs the error in
//! `logs_str`. String/array arguments are not supported through
//! the bridge in v0.4 (int args only). A guest that does not import
//! `forge_call` is unaffected; runs without a bridge registered
//! also return `i64::MIN` for the call.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::net::ToSocketAddrs;
use std::sync::Arc;
use std::time::Instant;

use wasmi::{Caller, Config, Engine, Extern, Linker, Module, Store, StoreLimitsBuilder};

use crate::caps::{is_inside, resolve_fs_path, Caps};
use crate::kv::KvStore;
use crate::lang::Value;

/// A ForgeLang call dispatcher, supplied by the host (usually a
/// `ForgeApp::bridge_fn`). Takes a function name and int arguments,
/// returns the result value. The sandbox calls it from inside a
/// guest's `host.forge_call` import.
pub type BridgeFn = Arc<dyn Fn(&str, &[Value]) -> Result<Value, String> + Send + Sync>;

/// Maximum length of a single string passed through guest memory.
pub const MAX_STR_LEN: usize = 1_048_576;

/// Sentinel returned by `host.forge_call` when the call failed
/// (unknown function, wrong args, no bridge, non-numeric result).
/// A real result can never be confused with it by the host, because
/// the host also logs the failure in `logs_str`.
pub const BRIDGE_ERROR: i64 = i64::MIN;

#[derive(Default)]
pub struct HostState {
    pub kv: HashMap<i32, i32>,
    pub logs: Vec<i32>,
    pub str_kv: HashMap<String, String>,
    pub logs_str: Vec<String>,
    pub limits: wasmi::StoreLimits,
    pub bridge: Option<BridgeFn>,
    /// Capability manifest for this run (default: everything denied).
    pub caps: Caps,
    /// Canonical allowed fs directory, resolved at run start.
    pub allowed_dir: Option<std::path::PathBuf>,
}

#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub result: i32,
    /// String result, if the guest exported `main_str` (see module docs).
    pub str_result: Option<String>,
    pub boot_ms: f64,
    pub fuel_used: u64,
    pub fuel_limit: u64,
    pub logs: Vec<i32>,
    pub logs_str: Vec<String>,
    pub kv: HashMap<i32, i32>,
    pub str_kv: HashMap<String, String>,
    pub export: String,
}

#[derive(Debug, Clone)]
pub struct SandboxOptions {
    pub fuel: u64,
    pub memory_mb: usize,
    pub persistent_kv: bool,
    /// Capability manifest (v0.5). None = deny fs, network, env.
    pub caps: Option<Caps>,
    /// KV pairs seeded into the guest before it runs (used by
    /// `--cases`: case args are seeded at keys 0..n, argc at 100).
    pub seed_kv: HashMap<i32, i32>,
    pub seed_str_kv: HashMap<String, String>,
}

impl SandboxOptions {
    pub fn new() -> Self {
        Self {
            fuel: 1_000_000,
            memory_mb: 16,
            persistent_kv: false,
            caps: None,
            seed_kv: HashMap::new(),
            seed_str_kv: HashMap::new(),
        }
    }
}

impl Default for SandboxOptions {
    fn default() -> Self {
        Self::new()
    }
}

pub fn load_wasm_bytes(path: &str) -> Result<Vec<u8>, String> {
    let text = std::fs::read(path).map_err(|e| format!("cannot read {path}: {e}"))?;
    if path.ends_with(".wat") {
        let s = String::from_utf8(text).map_err(|e| format!("{path} is not UTF-8: {e}"))?;
        wat::parse_str(&s).map_err(|e| format!("WAT parse error in {path}: {e}"))
    } else if path.ends_with(".wasm") {
        Ok(text)
    } else {
        // Try WAT first, fall back to raw bytes.
        match String::from_utf8(text.clone()) {
            Ok(s) => match wat::parse_str(&s) {
                Ok(b) => Ok(b),
                Err(_) => Ok(text),
            },
            Err(_) => Ok(text),
        }
    }
}

/// Read a UTF-8 string from guest linear memory, bounds-checked.
/// Returns an error (which traps the guest call) on bad pointers.
fn read_mem_str(caller: &Caller<'_, HostState>, ptr: i32, len: i32) -> Result<String, String> {
    if ptr < 0 || len < 0 || len as usize > MAX_STR_LEN {
        return Err(format!("string out of bounds: ptr={ptr} len={len}"));
    }
    let mem = caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .ok_or_else(|| "guest has no exported memory".to_string())?;
    let mut buf = vec![0u8; len as usize];
    mem.read(caller, ptr as usize, &mut buf)
        .map_err(|e| format!("memory read out of bounds: {e}"))?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Read `count` little-endian i64 values from guest linear memory,
/// bounds-checked. Used by the ForgeLang bridge for its arg array.
fn read_mem_i64s(caller: &Caller<'_, HostState>, ptr: i32, count: i32) -> Result<Vec<i64>, String> {
    if ptr < 0 || count < 0 || count as usize > 1024 {
        return Err(format!("i64 array out of bounds: ptr={ptr} count={count}"));
    }
    let mem = caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .ok_or_else(|| "guest has no exported memory".to_string())?;
    let mut buf = vec![0u8; count as usize * 8];
    mem.read(caller, ptr as usize, &mut buf)
        .map_err(|e| format!("memory read out of bounds: {e}"))?;
    let (chunks, _) = buf.as_chunks::<8>();
    Ok(chunks.iter().map(|c| i64::from_le_bytes(*c)).collect())
}

/// Read raw bytes from guest linear memory, bounds-checked.
fn read_mem_bytes(caller: &Caller<'_, HostState>, ptr: i32, len: i32) -> Result<Vec<u8>, String> {
    if ptr < 0 || len < 0 || len as usize > MAX_STR_LEN {
        return Err(format!("bytes out of bounds: ptr={ptr} len={len}"));
    }
    let mem = caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .ok_or_else(|| "guest has no exported memory".to_string())?;
    let mut buf = vec![0u8; len as usize];
    mem.read(caller, ptr as usize, &mut buf)
        .map_err(|e| format!("memory read out of bounds: {e}"))?;
    Ok(buf)
}

/// Write bytes into guest linear memory, bounds-checked.
fn write_mem(caller: &mut Caller<'_, HostState>, ptr: i32, data: &[u8]) -> Result<(), String> {
    if ptr < 0 {
        return Err(format!("string write out of bounds: ptr={ptr}"));
    }
    let mem = caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .ok_or_else(|| "guest has no exported memory".to_string())?;
    mem.write(caller, ptr as usize, data)
        .map_err(|e| format!("memory write out of bounds: {e}"))?;
    Ok(())
}

fn link_host_funcs(linker: &mut Linker<HostState>) -> Result<(), String> {
    linker
        .func_wrap(
            "host",
            "log",
            |mut caller: Caller<'_, HostState>, v: i32| {
                caller.data_mut().logs.push(v);
            },
        )
        .map_err(|e| format!("link host.log: {e}"))?;
    linker
        .func_wrap(
            "host",
            "log_str",
            |mut caller: Caller<'_, HostState>, ptr: i32, len: i32| match read_mem_str(
                &caller, ptr, len,
            ) {
                Ok(s) => caller.data_mut().logs_str.push(s),
                Err(e) => caller
                    .data_mut()
                    .logs_str
                    .push(format!("<bad string: {e}>")),
            },
        )
        .map_err(|e| format!("link host.log_str: {e}"))?;
    linker
        .func_wrap(
            "host",
            "kv_put",
            |mut caller: Caller<'_, HostState>, k: i32, v: i32| {
                caller.data_mut().kv.insert(k, v);
            },
        )
        .map_err(|e| format!("link host.kv_put: {e}"))?;
    linker
        .func_wrap(
            "host",
            "kv_get",
            |caller: Caller<'_, HostState>, k: i32| -> i32 {
                caller.data().kv.get(&k).copied().unwrap_or(0)
            },
        )
        .map_err(|e| format!("link host.kv_get: {e}"))?;
    linker
        .func_wrap(
            "host",
            "kv_put_str",
            |mut caller: Caller<'_, HostState>, kptr: i32, klen: i32, vptr: i32, vlen: i32| {
                let k = match read_mem_str(&caller, kptr, klen) {
                    Ok(k) => k,
                    Err(_) => return,
                };
                let v = match read_mem_str(&caller, vptr, vlen) {
                    Ok(v) => v,
                    Err(_) => return,
                };
                caller.data_mut().str_kv.insert(k, v);
            },
        )
        .map_err(|e| format!("link host.kv_put_str: {e}"))?;
    linker
        .func_wrap(
            "host",
            "forge_call",
            |mut caller: Caller<'_, HostState>,
             name_ptr: i32,
             name_len: i32,
             args_ptr: i32,
             args_count: i32|
             -> i64 {
                let fail = |caller: &mut Caller<'_, HostState>, msg: String| {
                    caller
                        .data_mut()
                        .logs_str
                        .push(format!("forge_call error: {msg}"));
                    BRIDGE_ERROR
                };
                let name = match read_mem_str(&caller, name_ptr, name_len) {
                    Ok(n) => n,
                    Err(e) => return fail(&mut caller, e),
                };
                let arg_ints = match read_mem_i64s(&caller, args_ptr, args_count) {
                    Ok(a) => a,
                    Err(e) => return fail(&mut caller, e),
                };
                let args: Vec<Value> = arg_ints.into_iter().map(Value::Int).collect();
                let bridge = match caller.data().bridge.clone() {
                    Some(b) => b,
                    None => {
                        return fail(
                            &mut caller,
                            "no ForgeLang bridge registered for this run".to_string(),
                        );
                    }
                };
                match bridge(&name, &args) {
                    Ok(Value::Int(n)) => n,
                    Ok(Value::Float(x)) => x.to_bits() as i64,
                    Ok(other) => fail(
                        &mut caller,
                        format!("{name} returned {other:?}, not a number"),
                    ),
                    Err(e) => fail(&mut caller, format!("{name}: {e}")),
                }
            },
        )
        .map_err(|e| format!("link host.forge_call: {e}"))?;
    linker
        .func_wrap(
            "host",
            "kv_get_str",
            |mut caller: Caller<'_, HostState>,
             kptr: i32,
             klen: i32,
             out_ptr: i32,
             out_cap: i32|
             -> i32 {
                let key = match read_mem_str(&caller, kptr, klen) {
                    Ok(k) => k,
                    Err(_) => return -1,
                };
                let value = match caller.data().str_kv.get(&key) {
                    Some(v) => v.clone(),
                    None => return -1,
                };
                if value.len() as i32 > out_cap {
                    return -2;
                }
                match write_mem(&mut caller, out_ptr, value.as_bytes()) {
                    Ok(()) => value.len() as i32,
                    Err(_) => -1,
                }
            },
        )
        .map_err(|e| format!("link host.kv_get_str: {e}"))?;
    // -- v0.5 capability host functions ---------------------------------
    // fs_read(path_ptr, path_len, out_ptr, out_cap) -> i32: bytes
    // written, -1 denied/missing, -2 output buffer too small.
    linker
        .func_wrap(
            "host",
            "fs_read",
            |mut caller: Caller<'_, HostState>,
             pptr: i32,
             plen: i32,
             out_ptr: i32,
             out_cap: i32|
             -> i32 {
                let path = match read_mem_str(&caller, pptr, plen) {
                    Ok(p) => p,
                    Err(_) => return -1,
                };
                let base = match caller.data().allowed_dir.clone() {
                    Some(b) if caller.data().caps.fs_read_allowed() => b,
                    _ => return -1,
                };
                let full = match resolve_fs_path(&base, &path) {
                    Ok(p) => p,
                    Err(_) => return -1,
                };
                let data = match std::fs::read(&full) {
                    Ok(d) => d,
                    Err(_) => return -1,
                };
                if data.len() as i32 > out_cap {
                    return -2;
                }
                match write_mem(&mut caller, out_ptr, &data) {
                    Ok(()) => data.len() as i32,
                    Err(_) => -1,
                }
            },
        )
        .map_err(|e| format!("link host.fs_read: {e}"))?;
    // fs_write(path_ptr, path_len, data_ptr, data_len) -> i32: bytes
    // written, -1 denied/error.
    linker
        .func_wrap(
            "host",
            "fs_write",
            |caller: Caller<'_, HostState>, pptr: i32, plen: i32, dptr: i32, dlen: i32| -> i32 {
                let path = match read_mem_str(&caller, pptr, plen) {
                    Ok(p) => p,
                    Err(_) => return -1,
                };
                let data = match read_mem_bytes(&caller, dptr, dlen) {
                    Ok(d) => d,
                    Err(_) => return -1,
                };
                let base = match caller.data().allowed_dir.clone() {
                    Some(b) if caller.data().caps.fs_write_allowed() => b,
                    _ => return -1,
                };
                let full = match resolve_fs_path(&base, &path) {
                    Ok(p) => p,
                    Err(_) => return -1,
                };
                if let Some(parent) = full.parent() {
                    if std::fs::create_dir_all(parent).is_err() || !is_inside(&base, parent) {
                        return -1;
                    }
                }
                match std::fs::write(&full, &data) {
                    Ok(()) => data.len() as i32,
                    Err(_) => -1,
                }
            },
        )
        .map_err(|e| format!("link host.fs_write: {e}"))?;
    // env_get(name_ptr, name_len, out_ptr, out_cap) -> i32: bytes
    // written, -1 not allowed/missing, -2 buffer too small.
    linker
        .func_wrap(
            "host",
            "env_get",
            |mut caller: Caller<'_, HostState>,
             nptr: i32,
             nlen: i32,
             out_ptr: i32,
             out_cap: i32|
             -> i32 {
                let name = match read_mem_str(&caller, nptr, nlen) {
                    Ok(n) => n,
                    Err(_) => return -1,
                };
                if !caller.data().caps.env_allowed(&name) {
                    return -1;
                }
                let value = match std::env::var(&name) {
                    Ok(v) => v,
                    Err(_) => return -1,
                };
                if value.len() as i32 > out_cap {
                    return -2;
                }
                match write_mem(&mut caller, out_ptr, value.as_bytes()) {
                    Ok(()) => value.len() as i32,
                    Err(_) => -1,
                }
            },
        )
        .map_err(|e| format!("link host.env_get: {e}"))?;
    // http_fetch(url_ptr, url_len, out_ptr, out_cap) -> i32: bytes
    // of the response body written, -1 host not in allow-list,
    // -2 unsupported scheme (only plain http:// in v0.5, no TLS),
    // -3 connect/read error, -4 body larger than out_cap.
    linker
        .func_wrap(
            "host",
            "http_fetch",
            |mut caller: Caller<'_, HostState>,
             uptr: i32,
             ulen: i32,
             out_ptr: i32,
             out_cap: i32|
             -> i32 {
                let url = match read_mem_str(&caller, uptr, ulen) {
                    Ok(u) => u,
                    Err(_) => return -3,
                };
                let rest = match url.strip_prefix("http://") {
                    Some(r) => r,
                    None => return -2,
                };
                let (hostport, path) = match rest.find('/') {
                    Some(i) => (&rest[..i], &rest[i..]),
                    None => (rest, "/"),
                };
                let (host, port) = match hostport.rfind(':') {
                    Some(i) => (
                        hostport[..i].to_string(),
                        hostport[i + 1..].parse::<u16>().unwrap_or(80),
                    ),
                    None => (hostport.to_string(), 80u16),
                };
                if !caller.data().caps.host_allowed(&host) {
                    return -1;
                }
                let addr = match format!("{host}:{port}").to_socket_addrs() {
                    Ok(mut it) => match it.next() {
                        Some(a) => a,
                        None => return -3,
                    },
                    Err(_) => return -3,
                };
                let mut stream = match std::net::TcpStream::connect_timeout(
                    &addr,
                    std::time::Duration::from_secs(5),
                ) {
                    Ok(s) => s,
                    Err(_) => return -3,
                };
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                let req =
                    format!("GET {path} HTTP/1.0\r\nHost: {host}\r\nConnection: close\r\n\r\n");
                if stream.write_all(req.as_bytes()).is_err() {
                    return -3;
                }
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    match stream.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            raw.extend_from_slice(&buf[..n]);
                            if raw.len() > MAX_STR_LEN {
                                return -3;
                            }
                        }
                        Err(_) => return -3,
                    }
                }
                let body = match raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    Some(i) => &raw[i + 4..],
                    None => &raw[..],
                };
                if body.len() as i32 > out_cap {
                    return -4;
                }
                match write_mem(&mut caller, out_ptr, body) {
                    Ok(()) => body.len() as i32,
                    Err(_) => -3,
                }
            },
        )
        .map_err(|e| format!("link host.http_fetch: {e}"))?;
    Ok(())
}

pub fn run_wasm_bytes_with_options(
    wasm: &[u8],
    opts: SandboxOptions,
) -> Result<RunOutcome, String> {
    run_wasm_bytes_with_bridge(wasm, opts, None)
}

/// Same as `run_wasm_bytes_with_options`, but with a ForgeLang
/// bridge registered: guests importing `host.forge_call` can call
/// ForgeLang functions through `bridge`.
pub fn run_wasm_bytes_with_bridge(
    wasm: &[u8],
    opts: SandboxOptions,
    bridge: Option<BridgeFn>,
) -> Result<RunOutcome, String> {
    let boot_start = Instant::now();
    let mut config = Config::default();
    config.consume_fuel(true);
    let engine = Engine::new(&config);
    let module =
        Module::new(&engine, wasm).map_err(|e| format!("WASM validation/compile error: {e}"))?;

    // Persistent KV: seed both string and numeric KV from disk,
    // flush both back on clean finish.
    let mut persistent: Option<KvStore> = None;
    let mut seed: HashMap<String, String> = HashMap::new();
    let mut seed_num: HashMap<i32, i32> = HashMap::new();
    if opts.persistent_kv {
        let store = KvStore::open()?;
        for (k, v) in store.list() {
            seed.insert(k, v);
        }
        for (k, v) in store.list_num() {
            seed_num.insert(k, v);
        }
        persistent = Some(store);
    }

    // Capability manifest: resolve the allowed dir up front so
    // a missing dir fails loudly instead of denying every access.
    let caps = opts.caps.clone().unwrap_or_default();
    let allowed_dir = caps.allowed_dir_canonical()?;
    // Case seeds win over the persistent store.
    for (k, v) in &opts.seed_kv {
        seed_num.insert(*k, *v);
    }
    for (k, v) in &opts.seed_str_kv {
        seed.insert(k.clone(), v.clone());
    }

    let limits = StoreLimitsBuilder::new()
        .memory_size(opts.memory_mb * 1024 * 1024)
        .build();
    let state = HostState {
        kv: seed_num,
        logs: Vec::new(),
        str_kv: seed,
        logs_str: Vec::new(),
        limits,
        bridge,
        caps,
        allowed_dir,
    };
    let mut store = Store::new(&engine, state);
    store.limiter(|s: &mut HostState| &mut s.limits as &mut dyn wasmi::ResourceLimiter);
    store
        .set_fuel(opts.fuel)
        .map_err(|e| format!("set_fuel: {e}"))?;

    let mut linker = <Linker<HostState>>::new(&engine);
    link_host_funcs(&mut linker)?;

    let instance = linker
        .instantiate_and_start(&mut store, &module)
        .map_err(|e| format!("instantiate: {e}"))?;

    // Prefer exported `main`, then `main_str` (string result), then `run`.
    let boot_ms = boot_start.elapsed().as_secs_f64() * 1000.0;
    let mut str_result: Option<String> = None;
    let (result, export) = if let Ok(f) = instance.get_typed_func::<(), i32>(&store, "main") {
        let r = f.call(&mut store, ()).map_err(fuel_err)?;
        (r, "main".to_string())
    } else if let Ok(f) = instance.get_typed_func::<(), i64>(&store, "main_str") {
        let packed = f.call(&mut store, ()).map_err(fuel_err)?;
        let ptr = (packed & 0xffff_ffff) as u32 as usize;
        let len = ((packed >> 32) & 0xffff_ffff) as u32 as usize;
        if len > MAX_STR_LEN {
            return Err(format!(
                "main_str returned len {len}, over max {MAX_STR_LEN}"
            ));
        }
        let mem = instance
            .get_export(&store, "memory")
            .and_then(|e: Extern| e.into_memory())
            .ok_or_else(|| "main_str guest has no exported memory".to_string())?;
        let mut buf = vec![0u8; len];
        mem.read(&store, ptr, &mut buf)
            .map_err(|e| format!("main_str memory read out of bounds: {e}"))?;
        str_result = Some(String::from_utf8_lossy(&buf).into_owned());
        (0, "main_str".to_string())
    } else if let Ok(f) = instance.get_typed_func::<(), i32>(&store, "run") {
        let r = f.call(&mut store, ()).map_err(fuel_err)?;
        (r, "run".to_string())
    } else {
        return Err("guest exports neither `main` nor `main_str` nor `run`".into());
    };

    let remaining = store.get_fuel().unwrap_or(0);
    let fuel_used = opts.fuel.saturating_sub(remaining);
    let HostState {
        kv,
        logs,
        str_kv,
        logs_str,
        ..
    } = store.into_data();

    if let Some(mut kv_store) = persistent {
        let map: BTreeMap<String, String> =
            str_kv.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        if let Err(e) = kv_store.replace_all(&map) {
            eprintln!("warning: failed to flush persistent KV: {e}");
        }
        let num_map: BTreeMap<i32, i32> = kv.iter().map(|(k, v)| (*k, *v)).collect();
        if let Err(e) = kv_store.replace_num_all(&num_map) {
            eprintln!("warning: failed to flush persistent numeric KV: {e}");
        }
    }

    Ok(RunOutcome {
        result,
        str_result,
        boot_ms,
        fuel_used,
        fuel_limit: opts.fuel,
        logs,
        logs_str,
        kv,
        str_kv,
        export,
    })
}

pub fn run_wasm_bytes(wasm: &[u8], fuel: u64, memory_mb: usize) -> Result<RunOutcome, String> {
    run_wasm_bytes_with_options(
        wasm,
        SandboxOptions {
            fuel,
            memory_mb,
            persistent_kv: false,
            ..Default::default()
        },
    )
}

fn fuel_err(e: wasmi::Error) -> String {
    let s = e.to_string();
    if s.to_lowercase().contains("fuel") || s.to_lowercase().contains("out of fuel") {
        format!("out of fuel (guest trapped: {s})")
    } else {
        format!("guest trapped: {s}")
    }
}

pub fn run_wasm_file(path: &str, fuel: u64, memory_mb: usize) -> Result<RunOutcome, String> {
    run_wasm_file_with_options(
        path,
        SandboxOptions {
            fuel,
            memory_mb,
            persistent_kv: false,
            ..Default::default()
        },
    )
}

pub fn run_wasm_file_with_options(path: &str, opts: SandboxOptions) -> Result<RunOutcome, String> {
    let bytes = load_wasm_bytes(path)?;
    run_wasm_bytes_with_options(&bytes, opts)
}

/// Run a guest file with a ForgeLang bridge registered.
pub fn run_wasm_file_with_bridge(
    path: &str,
    opts: SandboxOptions,
    bridge: Option<BridgeFn>,
) -> Result<RunOutcome, String> {
    let bytes = load_wasm_bytes(path)?;
    run_wasm_bytes_with_bridge(&bytes, opts, bridge)
}

/// Run several guests in one process, each in a fresh sandbox
/// (own KV namespace, fuel, memory, bridge). Used by
/// `forge run-multi`. A failing guest does not stop the others;
/// its error is returned in place of an outcome.
pub fn run_multiple_bytes(
    guests: &[Vec<u8>],
    opts: &SandboxOptions,
    bridges: &[Option<BridgeFn>],
) -> Vec<Result<RunOutcome, String>> {
    guests
        .iter()
        .enumerate()
        .map(|(i, wasm)| {
            let bridge = bridges.get(i).cloned().flatten();
            run_wasm_bytes_with_bridge(wasm, opts.clone(), bridge)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELLO: &str = r#"
        (module
          (import "host" "log" (func $log (param i32)))
          (func (export "main") (result i32)
            (call $log (i32.const 42))
            (i32.const 7)))
    "#;

    #[test]
    fn hello_runs_and_logs() {
        let wasm = wat::parse_str(HELLO).unwrap();
        let out = run_wasm_bytes(&wasm, 1_000_000, 16).unwrap();
        assert_eq!(out.result, 7);
        assert_eq!(out.logs, vec![42]);
        assert!(out.boot_ms < 1000.0, "boot {} ms", out.boot_ms);
    }

    #[test]
    fn loop_bomb_is_killed_by_fuel() {
        let wat = r#"(module (func (export "main") (result i32) (loop $l (br $l)) (i32.const 0)))"#;
        let wasm = wat::parse_str(wat).unwrap();
        let err = run_wasm_bytes(&wasm, 10_000, 16).unwrap_err();
        assert!(
            err.to_lowercase().contains("fuel"),
            "expected out-of-fuel error, got: {err}"
        );
    }

    #[test]
    fn kv_roundtrip_is_namespaced() {
        let wat = r#"
        (module
          (import "host" "kv_put" (func $put (param i32 i32)))
          (import "host" "kv_get" (func $get (param i32) (result i32)))
          (func (export "main") (result i32)
            (call $put (i32.const 3) (i32.const 99))
            (call $get (i32.const 3))))
        "#;
        let wasm = wat::parse_str(wat).unwrap();
        let out = run_wasm_bytes(&wasm, 1_000_000, 16).unwrap();
        assert_eq!(out.result, 99);
        assert_eq!(out.kv.get(&3), Some(&99));
    }

    #[test]
    fn no_host_fs_or_network_imports() {
        // A guest that tries to import anything outside the allow-list
        // must fail to instantiate.
        let wat = r#"(module (import "env" "read_file" (func (param i32) (result i32))) (func (export "main") (result i32) (i32.const 0)))"#;
        let wasm = wat::parse_str(wat).unwrap();
        let err = run_wasm_bytes(&wasm, 1_000_000, 16).unwrap_err();
        assert!(
            err.contains("instantiate") || err.contains("import"),
            "{err}"
        );
    }

    #[test]
    fn string_result_and_string_kv() {
        // (11 << 32) | 0 = 47244640256
        let wat = r#"
        (module
          (import "host" "log_str" (func $log_str (param i32 i32)))
          (import "host" "kv_put_str" (func $put (param i32 i32 i32 i32)))
          (import "host" "kv_get_str" (func $get (param i32 i32 i32 i32) (result i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "hello forge")
          (data (i32.const 32) "greeting")
          (data (i32.const 64) "from wasm")
          (func (export "main_str") (result i64)
            (call $log_str (i32.const 0) (i32.const 11))
            (call $put (i32.const 32) (i32.const 8) (i32.const 64) (i32.const 9))
            (drop (call $get (i32.const 32) (i32.const 8) (i32.const 96) (i32.const 16)))
            (i64.const 47244640256)))
        "#;
        let wasm = wat::parse_str(wat).unwrap();
        let out = run_wasm_bytes(&wasm, 1_000_000, 16).unwrap();
        assert_eq!(out.export, "main_str");
        assert_eq!(out.str_result.as_deref(), Some("hello forge"));
        assert_eq!(out.logs_str, vec!["hello forge".to_string()]);
        assert_eq!(
            out.str_kv.get("greeting").map(|s| s.as_str()),
            Some("from wasm")
        );
    }

    #[test]
    fn kv_get_str_missing_returns_minus_one() {
        let wat = r#"
        (module
          (import "host" "kv_get_str" (func $get (param i32 i32 i32 i32) (result i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "nope")
          (func (export "main") (result i32)
            (call $get (i32.const 0) (i32.const 4) (i32.const 32) (i32.const 16))))
        "#;
        let wasm = wat::parse_str(wat).unwrap();
        let out = run_wasm_bytes(&wasm, 1_000_000, 16).unwrap();
        assert_eq!(out.result, -1);
    }

    #[test]
    fn bridge_calls_forge_function_and_returns_int() {
        // A stub bridge: fib(10) -> 55, sum(100) -> 5050.
        let bridge: BridgeFn = Arc::new(|name: &str, args: &[Value]| match (name, args) {
            ("fib", [Value::Int(10)]) => Ok(Value::Int(55)),
            ("sum", [Value::Int(100)]) => Ok(Value::Int(5050)),
            _ => Err(format!("unknown function: {name}")),
        });
        let wat = r#"
        (module
          (import "host" "forge_call" (func $call (param i32 i32 i32 i32) (result i64)))
          (import "host" "log" (func $log (param i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "fib")
          (func (export "main") (result i32)
            (i64.store (i32.const 64) (i64.const 10))
            (call $log (i32.wrap_i64 (call $call (i32.const 0) (i32.const 3) (i32.const 64) (i32.const 1))))
            (i32.const 0)))
        "#;
        let wasm = wat::parse_str(wat).unwrap();
        let out =
            run_wasm_bytes_with_bridge(&wasm, SandboxOptions::default(), Some(bridge)).unwrap();
        assert_eq!(out.logs, vec![55]);
    }

    #[test]
    fn bridge_unknown_function_returns_sentinel_and_logs() {
        let bridge: BridgeFn =
            Arc::new(|name: &str, _args: &[Value]| Err(format!("unknown function: {name}")));
        let wat = r#"
        (module
          (import "host" "forge_call" (func $call (param i32 i32 i32 i32) (result i64)))
          (import "host" "log" (func $log (param i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "nope")
          (func (export "main") (result i32)
            (call $log (i32.const 1))
            (drop (call $call (i32.const 0) (i32.const 4) (i32.const 64) (i32.const 0)))
            (i32.const 0)))
        "#;
        let wasm = wat::parse_str(wat).unwrap();
        let out =
            run_wasm_bytes_with_bridge(&wasm, SandboxOptions::default(), Some(bridge)).unwrap();
        assert_eq!(out.logs, vec![1]);
        assert!(
            out.logs_str.iter().any(|s| s.contains("nope")),
            "logs_str: {:?}",
            out.logs_str
        );
    }

    #[test]
    fn bridge_without_registration_returns_sentinel() {
        // No bridge at all: the call fails cleanly instead of trapping.
        let wat = r#"
        (module
          (import "host" "forge_call" (func $call (param i32 i32 i32 i32) (result i64)))
          (memory (export "memory") 1)
          (data (i32.const 0) "fib")
          (func (export "main") (result i32)
            (i64.store (i32.const 64) (i64.const 10))
            (if (result i32) (i64.eq (call $call (i32.const 0) (i32.const 3) (i32.const 64) (i32.const 1)) (i64.const -9223372036854775808))
              (then (i32.const 1))
              (else (i32.const 0)))))
        "#;
        let wasm = wat::parse_str(wat).unwrap();
        let out = run_wasm_bytes(&wasm, 1_000_000, 16).unwrap();
        assert_eq!(out.result, 1);
    }

    #[test]
    fn bridge_float_result_comes_back_as_bits() {
        let bridge: BridgeFn = Arc::new(|_name: &str, _args: &[Value]| Ok(Value::Float(2.5)));
        let wat = r#"
        (module
          (import "host" "forge_call" (func $call (param i32 i32 i32 i32) (result i64)))
          (import "host" "log" (func $log (param i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "f")
          (func (export "main") (result i32)
            ;; 2.5 as f64 bits is 0x4004000000000000; check the top 32 bits.
            (call $log (i32.wrap_i64 (i64.shr_u (call $call (i32.const 0) (i32.const 1) (i32.const 64) (i32.const 0)) (i64.const 32))))
            (i32.const 0)))
        "#;
        let wasm = wat::parse_str(wat).unwrap();
        let out =
            run_wasm_bytes_with_bridge(&wasm, SandboxOptions::default(), Some(bridge)).unwrap();
        // 0x40040000 = 1074003968
        assert_eq!(out.logs, vec![1074003968]);
    }

    #[test]
    fn persistent_numeric_kv_survives_across_runs() {
        let path = std::env::temp_dir().join("forge-zero-sandbox-num-kv-test.json");
        let _ = std::fs::remove_file(&path);
        std::env::set_var("FORGE_KV_PATH", &path);
        let wat = r#"
        (module
          (import "host" "kv_put" (func $put (param i32 i32)))
          (import "host" "kv_get" (func $get (param i32) (result i32)))
          (func (export "main") (result i32)
            (call $put (i32.const 3) (i32.const 99))
            (call $get (i32.const 3))))
        "#;
        let wasm = wat::parse_str(wat).unwrap();
        let opts = SandboxOptions {
            fuel: 1_000_000,
            memory_mb: 16,
            persistent_kv: true,
            ..Default::default()
        };
        let out = run_wasm_bytes_with_bridge(&wasm, opts.clone(), None).unwrap();
        assert_eq!(out.result, 99);
        // A second run, like a second process, seeds from disk:
        // this guest only reads, it never writes.
        let get_only = r#"
        (module
          (import "host" "kv_get" (func $get (param i32) (result i32)))
          (func (export "main") (result i32)
            (call $get (i32.const 3))))
        "#;
        let wasm2 = wat::parse_str(get_only).unwrap();
        let out2 = run_wasm_bytes_with_bridge(&wasm2, opts, None).unwrap();
        assert_eq!(out2.result, 99);
        assert_eq!(out2.kv.get(&3), Some(&99));
        std::env::remove_var("FORGE_KV_PATH");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn kv_get_str_small_buffer_returns_minus_two() {
        let wat = r#"
        (module
          (import "host" "kv_put_str" (func $put (param i32 i32 i32 i32)))
          (import "host" "kv_get_str" (func $get (param i32 i32 i32 i32) (result i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "k")
          (data (i32.const 8) "longvalue")
          (func (export "main") (result i32)
            (call $put (i32.const 0) (i32.const 1) (i32.const 8) (i32.const 9))
            (call $get (i32.const 0) (i32.const 1) (i32.const 32) (i32.const 2))))
        "#;
        let wasm = wat::parse_str(wat).unwrap();
        let out = run_wasm_bytes(&wasm, 1_000_000, 16).unwrap();
        assert_eq!(out.result, -2);
    }

    fn caps_with_dir(dir: &std::path::Path) -> Caps {
        Caps::load_json(&format!(
            r#"{{"fs": {{"allowed_dir": {:?}, "read": true, "write": true}},
                "network": {{"allowed_hosts": ["127.0.0.1", "example.com"]}},
                "env": {{"allowed": ["FORGE_MODE"]}}}}"#,
            dir.to_string_lossy()
        ))
        .unwrap()
    }

    fn opts_with_caps(caps: Caps) -> SandboxOptions {
        SandboxOptions {
            caps: Some(caps),
            ..Default::default()
        }
    }

    #[test]
    fn fs_write_then_read_inside_allowed_dir() {
        let dir = std::env::temp_dir().join("forge-zero-fs-ok");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let wat = r#"
        (module
          (import "host" "fs_write" (func $w (param i32 i32 i32 i32) (result i32)))
          (import "host" "fs_read" (func $r (param i32 i32 i32 i32) (result i32)))
          (import "host" "log" (func $log (param i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "out.txt")
          (data (i32.const 16) "hello")
          (func (export "main") (result i32)
            (call $log (call $w (i32.const 0) (i32.const 7) (i32.const 16) (i32.const 5)))
            (call $r (i32.const 0) (i32.const 7) (i32.const 64) (i32.const 32))))
        "#;
        let wasm = wat::parse_str(wat).unwrap();
        let out =
            run_wasm_bytes_with_bridge(&wasm, opts_with_caps(caps_with_dir(&dir)), None).unwrap();
        assert_eq!(out.logs, vec![5]);
        assert_eq!(out.result, 5);
        assert_eq!(
            std::fs::read_to_string(dir.join("out.txt")).unwrap(),
            "hello"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fs_escape_outside_allowed_dir_fails() {
        let dir = std::env::temp_dir().join("forge-zero-fs-escape");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let wat = r#"
        (module
          (import "host" "fs_write" (func $w (param i32 i32 i32 i32) (result i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "../escape.txt")
          (data (i32.const 32) "x")
          (func (export "main") (result i32)
            (call $w (i32.const 0) (i32.const 13) (i32.const 32) (i32.const 1))))
        "#;
        let wasm = wat::parse_str(wat).unwrap();
        let out =
            run_wasm_bytes_with_bridge(&wasm, opts_with_caps(caps_with_dir(&dir)), None).unwrap();
        assert_eq!(out.result, -1);
        assert!(!std::env::temp_dir().join("escape.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Regression: a guest must not write outside the allowed dir
    /// through a symlink placed in it, whether the link points at
    /// a directory (with new subdirectories under it) or at a
    /// file that does not exist yet.
    #[cfg(unix)]
    #[test]
    fn fs_write_through_symlink_cannot_escape() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join("forge-zero-fs-symlink-escape");
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("allowed");
        let outside = root.join("outside");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        symlink(&outside, dir.join("link")).unwrap();
        symlink(outside.join("target.txt"), dir.join("dangling")).unwrap();
        let wat = r#"
        (module
          (import "host" "fs_write" (func $w (param i32 i32 i32 i32) (result i32)))
          (import "host" "log" (func $log (param i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "link/x.txt")
          (data (i32.const 32) "link/new/x.txt")
          (data (i32.const 64) "dangling")
          (data (i32.const 96) "ok/x.txt")
          (data (i32.const 128) "escaped")
          (func (export "main") (result i32)
            (call $log (call $w (i32.const 0) (i32.const 10) (i32.const 128) (i32.const 7)))
            (call $log (call $w (i32.const 32) (i32.const 14) (i32.const 128) (i32.const 7)))
            (call $log (call $w (i32.const 64) (i32.const 8) (i32.const 128) (i32.const 7)))
            (call $w (i32.const 96) (i32.const 8) (i32.const 128) (i32.const 7))))
        "#;
        let wasm = wat::parse_str(wat).unwrap();
        let out =
            run_wasm_bytes_with_bridge(&wasm, opts_with_caps(caps_with_dir(&dir)), None).unwrap();
        assert_eq!(out.logs, vec![-1, -1, -1]);
        // A plain new subdirectory inside the allowed dir still works.
        assert_eq!(out.result, 7);
        assert!(dir.join("ok/x.txt").exists());
        // Nothing at all was created outside.
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn fs_denied_without_caps() {
        let wat = r#"
        (module
          (import "host" "fs_read" (func $r (param i32 i32 i32 i32) (result i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "out.txt")
          (func (export "main") (result i32)
            (call $r (i32.const 0) (i32.const 7) (i32.const 64) (i32.const 32))))
        "#;
        let wasm = wat::parse_str(wat).unwrap();
        let out = run_wasm_bytes(&wasm, 1_000_000, 16).unwrap();
        assert_eq!(out.result, -1);
    }

    #[test]
    fn env_get_allowed_and_denied() {
        std::env::set_var("FORGE_MODE", "test123");
        let dir = std::env::temp_dir().join("forge-zero-env-test");
        let _ = std::fs::create_dir_all(&dir);
        let wat = r#"
        (module
          (import "host" "env_get" (func $e (param i32 i32 i32 i32) (result i32)))
          (import "host" "log" (func $log (param i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "FORGE_MODE")
          (data (i32.const 32) "HOME")
          (func (export "main") (result i32)
            (call $log (call $e (i32.const 0) (i32.const 10) (i32.const 64) (i32.const 32)))
            (call $e (i32.const 32) (i32.const 4) (i32.const 64) (i32.const 32))))
        "#;
        let wasm = wat::parse_str(wat).unwrap();
        let out =
            run_wasm_bytes_with_bridge(&wasm, opts_with_caps(caps_with_dir(&dir)), None).unwrap();
        assert_eq!(out.logs, vec![7]);
        assert_eq!(out.result, -1);
        std::env::remove_var("FORGE_MODE");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn http_fetch_denied_host_returns_minus_one() {
        let dir = std::env::temp_dir().join("forge-zero-http-deny");
        let _ = std::fs::create_dir_all(&dir);
        let wat = r#"
        (module
          (import "host" "http_fetch" (func $f (param i32 i32 i32 i32) (result i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "http://evil.com/")
          (func (export "main") (result i32)
            (call $f (i32.const 0) (i32.const 17) (i32.const 64) (i32.const 64))))
        "#;
        let wasm = wat::parse_str(wat).unwrap();
        let out =
            run_wasm_bytes_with_bridge(&wasm, opts_with_caps(caps_with_dir(&dir)), None).unwrap();
        assert_eq!(out.result, -1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn http_fetch_allowed_local_server() {
        use std::io::Read as _;
        use std::io::Write as _;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 5\r\n\r\nhello");
        });
        let url = format!("http://127.0.0.1:{port}/");
        let wat = format!(
            r#"
        (module
          (import "host" "http_fetch" (func $f (param i32 i32 i32 i32) (result i32)))
          (import "host" "log_str" (func $ls (param i32 i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "{url}")
          (func (export "main") (result i32)
            (local $n i32)
            (local.set $n (call $f (i32.const 0) (i32.const {len}) (i32.const 128) (i32.const 64)))
            (call $ls (i32.const 128) (local.get $n))
            (local.get $n)))
        "#,
            len = url.len()
        );
        let dir = std::env::temp_dir().join("forge-zero-http-ok");
        let _ = std::fs::create_dir_all(&dir);
        let wasm = wat::parse_str(&wat).unwrap();
        let out =
            run_wasm_bytes_with_bridge(&wasm, opts_with_caps(caps_with_dir(&dir)), None).unwrap();
        assert_eq!(out.result, 5);
        assert_eq!(out.logs_str, vec!["hello".to_string()]);
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_guest_kv_isolation() {
        let guest = |v: i32| {
            format!(
                r#"
            (module
              (import "host" "kv_put" (func $put (param i32 i32)))
              (import "host" "kv_get" (func $get (param i32) (result i32)))
              (func (export "main") (result i32)
                (call $put (i32.const 3) (i32.const {v}))
                (call $get (i32.const 3))))
            "#
            )
        };
        let wasms: Vec<Vec<u8>> = [99, 7]
            .iter()
            .map(|v| wat::parse_str(guest(*v)).unwrap())
            .collect();
        let outs = run_multiple_bytes(&wasms, &SandboxOptions::default(), &[]);
        assert_eq!(outs.len(), 2);
        let o1 = outs[0].as_ref().unwrap();
        let o2 = outs[1].as_ref().unwrap();
        assert_eq!(o1.result, 99);
        assert_eq!(o2.result, 7);
        assert_eq!(o1.kv.get(&3), Some(&99));
        assert_eq!(o2.kv.get(&3), Some(&7));
    }
}
