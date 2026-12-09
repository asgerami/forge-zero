;; Test-case bridge guest (v0.5): call a ForgeLang function by
;; name, with args seeded from KV, and return the result.
;;
;;   forge run examples/case_runner.wat --cases examples/bridge_cases.json
;; Expected: 4 passed, 0 failed (fib 0, 1, 10, 25).
;; Cases seed the guest KV: arg i at key i, arg count at key 100,
;; function name in string KV under "__function__". The guest
;; reads the name with host.kv_get_str, calls host.forge_call,
;; logs the result and returns it (i32 range).

(module
  (import "host" "kv_get" (func $get (param i32) (result i32)))
  (import "host" "kv_get_str" (func $get_str (param i32 i32 i32 i32) (result i32)))
  (import "host" "forge_call" (func $call (param i32 i32 i32 i32) (result i64)))
  (import "host" "log" (func $log (param i32)))
  (memory (export "memory") 1)
  (data (i32.const 0) "__function__")
  (func (export "main") (result i32)
    (local $name_len i32) (local $res i64)
    (local.set $name_len (call $get_str (i32.const 0) (i32.const 12) (i32.const 32) (i32.const 32)))
    (i64.store (i32.const 128) (i64.extend_i32_s (call $get (i32.const 0))))
    (i64.store (i32.const 136) (i64.extend_i32_s (call $get (i32.const 1))))
    (i64.store (i32.const 144) (i64.extend_i32_s (call $get (i32.const 2))))
    (i64.store (i32.const 152) (i64.extend_i32_s (call $get (i32.const 3))))
    (local.set $res (call $call (i32.const 32) (local.get $name_len) (i32.const 128) (call $get (i32.const 100))))
    (call $log (i32.wrap_i64 (local.get $res)))
    (i32.wrap_i64 (local.get $res))))
