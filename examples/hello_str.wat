;; String guest: returns a string via `main_str`.
;;
;; Protocol (see README, "Sandbox guests / string I/O"):
;;   - The guest's linear memory is exported as "memory".
;;   - Strings are written into memory with (data ...) segments.
;;   - `main_str` returns an i64 packing (len << 32) | ptr.
;;     Here: "hello from forge" is 16 bytes at offset 0, so
;;     (16 << 32) | 0 = 68719476736.
;;   - `host.log_str(ptr, len)` logs a string.
;;   - `host.kv_put_str(kptr, klen, vptr, vlen)` stores a string pair.
;;   - `host.kv_get_str(kptr, klen, out_ptr, out_cap)` returns bytes
;;     written, -1 if missing, -2 if the buffer is too small.
(module
  (import "host" "log_str" (func $log_str (param i32 i32)))
  (import "host" "kv_put_str" (func $put (param i32 i32 i32 i32)))
  (import "host" "kv_get_str" (func $get (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 0) "hello from forge")
  (data (i32.const 32) "greeting")
  (data (i32.const 48) "from wasm")
  (func (export "main_str") (result i64)
    (call $log_str (i32.const 0) (i32.const 16))
    (call $put (i32.const 32) (i32.const 8) (i32.const 48) (i32.const 9))
    (drop (call $get (i32.const 32) (i32.const 8) (i32.const 64) (i32.const 16)))
    (i64.const 68719476736)))
