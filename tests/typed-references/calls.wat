;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
(module
  (type $Step (func (param i32) (result i32)))
  (func $next (type $Step) (param $n i32) (result i32)
    (i32.add (local.get $n) (i32.const 1)))
  (table 1 funcref)
  (elem (i32.const 0) func $next)

  (func (export "direct") (result i32) i32.const 41 call $next)
  (func (export "indirect") (result i32)
    i32.const 41 i32.const 0 call_indirect (type $Step))

  (func $apply (param $step (ref $Step)) (result i32)
    i32.const 41 local.get $step call_ref $Step)
  (func $tail (param $step (ref null $Step)) (result i32)
    i32.const 41 local.get $step return_call_ref $Step)
  (func (export "main") (result i32) ref.func $next call $apply)
  (func (export "tail") (result i32) ref.func $next call $tail)
  (func (export "null_call") (result i32)
    i32.const 41 ref.null $Step call_ref $Step)
  (func (export "null_tail") (result i32) ref.null $Step call $tail))
