;; Bridge example (v0.4): a WASM guest calling ForgeLang
;; functions through the host import `host.forge_call`.
;;
;;   (func $call (param i32 i32 i32 i32) (result i64))
;;     name_ptr, name_len, args_ptr, args_count
;;
;; The name is a UTF-8 string in guest memory. The args are
;; little-endian i64 values, `args_count` of them, at `args_ptr`.
;; The result is the i64 result, or the bit pattern of an f64
;; result (`f64::to_bits` as i64); unknown function / wrong args /
;; non-numeric result returns `i64::MIN` (-9223372036854775808)
;; and logs the error on the host.
;;
;; Run it:  forge run examples/bridge.wat
;; Expected: result=0 logs=[55, 5050, 21] logs_str=[]
;;   fib(10)=55, sum(100)=5050, gcd(1071,462)=21.
;; The host optimizes fib first in `forge demo` section 6, so
;; this guest's fib(10) goes through the compiled version there.

(module
  (import "host" "forge_call" (func $call (param i32 i32 i32 i32) (result i64)))
  (import "host" "log" (func $log (param i32)))
  (memory (export "memory") 1)

  ;; Names, at fixed offsets.
  (data (i32.const 0) "fib")
  (data (i32.const 8) "sum")
  (data (i32.const 16) "gcd")

  ;; Arg slots: one i64 at 64, two i64s at 64 and 72.
  (func (export "main") (result i32)
    ;; fib(10)
    (i64.store (i32.const 64) (i64.const 10))
    (call $log
      (i32.wrap_i64
        (call $call (i32.const 0) (i32.const 3) (i32.const 64) (i32.const 1))))
    ;; sum(100)
    (i64.store (i32.const 64) (i64.const 100))
    (call $log
      (i32.wrap_i64
        (call $call (i32.const 8) (i32.const 3) (i32.const 64) (i32.const 1))))
    ;; gcd(1071, 462)
    (i64.store (i32.const 64) (i64.const 1071))
    (i64.store (i32.const 72) (i64.const 462))
    (call $log
      (i32.wrap_i64
        (call $call (i32.const 16) (i32.const 3) (i32.const 64) (i32.const 2))))
    (i32.const 0)))
