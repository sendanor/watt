(module
  (import "wasi_snapshot_preview1" "path_open" (func $open (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_prestat_get" (func $prestat (param i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_close" (func $close (param i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_read" (func $read (param i32 i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_write" (func $write (param i32 i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
  (memory (export "memory") 1)
  (data (i32.const 64) "input.watt")
  (data (i32.const 80) "result.watt")
  (data (i32.const 96) "../outside")
  (data (i32.const 112) "private.watt")

  ;; The host returns each descriptor in the first word of memory.
  (func $file (param $name i32) (param $size i32) (param $flags i32) (param $rights i64) (result i32)
    (call $open (i32.const 3) (i32.const 0) (local.get $name) (local.get $size)
      (local.get $flags) (local.get $rights) (i64.const 0) (i32.const 0) (i32.const 0)))

  ;; Read a short source into a single iovec and close the input.
  (func $load (param $name i32) (param $size i32)
    (if (call $file (local.get $name) (local.get $size) (i32.const 0) (i64.const 2)) (then unreachable))
    (i32.store (i32.const 8) (i32.const 256))
    (i32.store (i32.const 12) (i32.const 128))
    (if (call $read (i32.load (i32.const 0)) (i32.const 8) (i32.const 1) (i32.const 12)) (then unreachable))
    (if (call $close (i32.load (i32.const 0))) (then unreachable)))

  ;; Exercise the preopen, traversal rejection, creation and read-after-write.
  (func (export "_start")
    (if (call $prestat (i32.const 3) (i32.const 32)) (then unreachable))
    (if (i32.eqz (call $file (i32.const 96) (i32.const 10) (i32.const 9) (i64.const 64))) (then unreachable))
    (if (i32.eqz (call $file (i32.const 112) (i32.const 12) (i32.const 0) (i64.const 2))) (then unreachable))
    (call $load (i32.const 64) (i32.const 10))
    (if (call $file (i32.const 80) (i32.const 11) (i32.const 9) (i64.const 64)) (then unreachable))
    (if (call $write (i32.load (i32.const 0)) (i32.const 8) (i32.const 1) (i32.const 16)) (then unreachable))
    (if (call $close (i32.load (i32.const 0))) (then unreachable))
    (if (i32.ne (call $file (i32.const 80) (i32.const 11) (i32.const 5) (i64.const 64)) (i32.const 20)) (then unreachable))
    (call $load (i32.const 80) (i32.const 11))
    (if (call $write (i32.const 1) (i32.const 8) (i32.const 1) (i32.const 16)) (then unreachable))
    (call $exit (i32.const 0))))

;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
