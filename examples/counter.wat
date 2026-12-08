(module
  (import "host" "log" (func $log (param i32)))
  (func (export "main") (result i32)
    (call $log (i32.const 1))
    (call $log (i32.const 2))
    (call $log (i32.const 3))
    (i32.const 3)))
