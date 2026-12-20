(module
  (type $unary (func (param i32) (result i32)))
  (table 2 2 funcref)
  (memory (export "memory") 1 2)
  (global $seed i64 (i64.const 40))
  (func $init
    (i64.store16 (i32.const 0) (global.get $seed))
    (memory.fill (i32.const 2) (i32.const 2) (i32.const 2)))
  (start $init)
  (elem (i32.const 0) $inc)
  (func $inc (type $unary) (param $v i32) (result i32)
    (i32.add (local.get $v) (i32.load8_u (i32.const 3))))
  (func (export "main") (result i32)
    (call_indirect (type $unary)
      (i32.wrap_i64 (i64.load16_u (i32.const 0))) (i32.const 0)))
  (func (export "trap") (result i32)
    i32.const 3 i32.const 1 call_indirect (type $unary))
  (func (export "grow") (result i32)
    i32.const 1 memory.grow drop memory.size))

;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
