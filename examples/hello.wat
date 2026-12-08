(module
  (import "host" "log" (func $log (param i32)))
  (import "host" "kv_put" (func $put (param i32 i32)))
  (import "host" "kv_get" (func $get (param i32) (result i32)))
  (func (export "main") (result i32)
    (call $log (i32.const 42))
    (call $put (i32.const 3) (i32.const 99))
    (call $get (i32.const 3))))
