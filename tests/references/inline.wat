;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
(module
  (table $first funcref (elem $one))
  (elem $later func $two)
  (table $other funcref (elem $forty $two))
  (func $one (result i32) i32.const 1)
  (func $two (result i32) i32.const 2)
  (func $forty (result i32) i32.const 40)
  (func (export "main") (result i32)
    i32.const 0 i32.const 0 i32.const 1 table.init $first $later
    (i32.add
      (call_indirect $first (result i32) (i32.const 0))
      (call_indirect $other (result i32) (i32.const 0)))))
