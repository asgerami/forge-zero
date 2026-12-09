;; Test-case guest (v0.5): iterative fib, input from KV key 0.
;;
;;   forge run examples/case_fib.wat --cases examples/fib_cases.json
;; Expected: 4 passed, 0 failed (fib 0, 1, 10, 25).
;; Cases seed the guest KV: arg i at key i, arg count at key 100.
;; The guest returns fib(n) from `main`.

(module
  (import "host" "kv_get" (func $get (param i32) (result i32)))
  (func (export "main") (result i32)
    (local $n i32) (local $a i32) (local $b i32) (local $i i32) (local $t i32)
    (local.set $n (call $get (i32.const 0)))
    (if (result i32) (i32.lt_s (local.get $n) (i32.const 2))
      (then (local.get $n))
      (else
        (local.set $a (i32.const 0))
        (local.set $b (i32.const 1))
        (local.set $i (i32.const 2))
        (block $done
          (loop $loop
            (br_if $done (i32.gt_s (local.get $i) (local.get $n)))
            (local.set $t (i32.add (local.get $a) (local.get $b)))
            (local.set $a (local.get $b))
            (local.set $b (local.get $t))
            (local.set $i (i32.add (local.get $i) (i32.const 1)))
            (br $loop)))
        (local.get $b)))))
