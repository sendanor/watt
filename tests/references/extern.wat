;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
(module
  (table $values (export "values") 2 3 externref)
  (table $copies 2 externref)
  (global $last (mut externref) (ref.null extern))
  (elem (table $values) (i32.const 0) externref (ref.null extern))
  (elem $reset externref (ref.null extern))
  (func (export "main") (result i32) (local $unset externref)
    (table.init $copies $reset (i32.const 1) (i32.const 0) (i32.const 1))
    (table.fill $values (i32.const 0) (local.get $unset) (i32.const 2))
    (select (result i32) (i32.const 42) (i32.const 0)
      (ref.is_null (table.get $values (i32.const 0)))))

  ;; A supplied host value remains opaque. Exercise identity and null
  ;; through a local, a global, typed control flow and a table copy.
  (func (export "pick") (param $x externref) (param $use i32) (result externref)
    (local $chosen externref)
    block (result externref)
      local.get $x ref.null extern local.get $use select (result externref)
    end
    local.tee $chosen global.set $last
    i32.const 1 global.get $last table.set $values
    i32.const 0 i32.const 1 i32.const 1 table.copy $copies $values
    i32.const 0 table.get $copies)
  (func (export "grow") (result i32)
    (table.grow $values (global.get $last) (i32.const 1))))
