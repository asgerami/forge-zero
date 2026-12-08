(module
  (func (export "main") (result i32)
    (loop $l (br $l))
    (i32.const 0)))
