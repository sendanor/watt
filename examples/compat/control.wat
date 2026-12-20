(module
  (memory 1)
  (func (export "choose") (param $early i32) (param $positive i32) (result i32)
    (block $done (result i32)
      (br_if $done (i32.const 5) (local.get $early))
      drop
      (if (result i32) (local.get $positive)
        (then (br $done (i32.const 42)))
        (else (loop (result i32) i32.const -1)))))
  (func (export "route") (param i32) (result i32)
    (block $outer (result i32)
      (block $inner (result i32)
        (br_table $inner 1 (i32.const 21) (local.get 0)))
      i32.const 2 i32.mul))
  (func (export "main") (result i32)
    (i32.store offset=7 align=1 (i32.const 0) (i32.const 42))
    (i32.load offset=7 align=1 (i32.const 0))))

;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
