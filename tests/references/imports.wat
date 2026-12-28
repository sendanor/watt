;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
(module
  (import "state" "object" (global $object externref))
  (import "state" "values" (table $values 1 2 externref))
  (table $dispatch (import "state" "dispatch") 1 1 funcref)
  (elem (table $values) (i32.const 0) externref (global.get 0))
  (elem (table $dispatch) (i32.const 0) funcref (ref.func $check))
  (func $check (param externref) (result i32)
    local.get 0 ref.is_null)
  (func (export "main") (result i32)
    (i32.sub (i32.const 42)
      (call_indirect $dispatch (param externref) (result i32)
        (table.get $values (i32.const 0)) (i32.const 0)))))
