;; Scoped filesystem example (v0.5): write a file inside the
;; allowed dir, read it back, log it.
;;
;;   forge run examples/fs.wat --caps examples/caps.json
;; (from the repo root; the caps file allows ./examples/guest-data)
;; Expected: logs [16], logs_str ["hello from guest"], result 16.
;; The caps file allows ./guest-data only; a guest asking for
;; "../escape.txt" or "/etc/passwd" gets -1 from the host.
;; Without --caps, fs_read / fs_write both return -1.

(module
  (import "host" "fs_write" (func $w (param i32 i32 i32 i32) (result i32)))
  (import "host" "fs_read" (func $r (param i32 i32 i32 i32) (result i32)))
  (import "host" "log" (func $log (param i32)))
  (import "host" "log_str" (func $log_str (param i32 i32)))
  (memory (export "memory") 1)
  (data (i32.const 0) "out.txt")
  (data (i32.const 16) "hello from guest")
  (func (export "main") (result i32)
    (local $n i32)
    (call $log (call $w (i32.const 0) (i32.const 7) (i32.const 16) (i32.const 16)))
    (local.set $n (call $r (i32.const 0) (i32.const 7) (i32.const 64) (i32.const 32)))
    (if (i32.ge_s (local.get $n) (i32.const 0))
      (then (call $log_str (i32.const 64) (local.get $n)))
      (else (call $log (local.get $n))))
    (local.get $n)))
