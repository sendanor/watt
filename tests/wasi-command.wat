(module
  (import "wasi_snapshot_preview1" "args_sizes_get" (func $sizes (param i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "args_get" (func $args (param i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_prestat_get" (func $prestat (param i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_read" (func $read (param i32 i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_write" (func $write (param i32 i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
  (memory (export "memory") 1)

  ;; Write one bounded slice on the requested stream.
  (func $send (param $fd i32) (param $start i32) (param $length i32)
    (i32.store (i32.const 16) (local.get $start))
    (i32.store (i32.const 20) (local.get $length))
    (if (call $write (local.get $fd) (i32.const 16) (i32.const 1) (i32.const 24)) (then unreachable)))

  ;; Expect two operands. Echo the first and stdin to stdout and the
  ;; second to stderr. No directory may be preopened for this command.
  (func (export "_start")
    (if (i32.eqz (call $prestat (i32.const 3) (i32.const 32))) (then unreachable))
    (if (call $sizes (i32.const 0) (i32.const 4)) (then unreachable))
    (if (i32.ne (i32.load (i32.const 0)) (i32.const 3)) (then unreachable))
    (if (call $args (i32.const 64) (i32.const 128)) (then unreachable))
    (call $send (i32.const 1) (i32.load (i32.const 68)) (i32.const 7))
    (call $send (i32.const 2) (i32.load (i32.const 72)) (i32.const 6))
    (i32.store (i32.const 16) (i32.const 4096))
    (i32.store (i32.const 20) (i32.const 128))
    (if (call $read (i32.const 0) (i32.const 16) (i32.const 1) (i32.const 24)) (then unreachable))
    (call $send (i32.const 1) (i32.const 4096) (i32.load (i32.const 24)))
    (call $exit (i32.const 7))))

;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
