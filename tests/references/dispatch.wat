;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
(module
  (type $answer (func (result i32)))
  (table $first (export "first") 3 4 funcref)
  (table $next (export "next") 3 4 funcref)
  (global $fallback funcref (ref.func $two))
  (elem (i32.const 0) funcref (ref.func $forty) (ref.null func))
  (elem (table $next) (i32.const 0) func $wrong)
  (elem $queue funcref (ref.null func) (ref.func $two))
  (elem declare func $forty_two)
  (func $forty (result i32) i32.const 40)
  (func $two (result i32) i32.const 2)
  (func $wrong (param i32))
  (func $forty_two (result i32) i32.const 42)

  ;; Read an active segment and a passive one through separate tables.
  (func (export "main") (result i32)
    i32.const 1 i32.const 0 i32.const 2 table.init $next $queue
    elem.drop $queue
    (table.copy $next $first (i32.const 1) (i32.const 0) (i32.const 1))
    i32.const 1 call_indirect $next (type $answer)
    i32.const 2 call_indirect 1 (type $answer) i32.add)

  ;; Distinguish the default table from the explicit second one.
  (func (export "choose") (param $prefer i32) (result i32) (local $chosen funcref)
    (local.set $chosen (select (result funcref)
        (ref.func $forty_two) (global.get $fallback) (local.get $prefer)))
    i32.const 2 local.get $chosen table.set 0
    (table.set $next (i32.const 1) (table.get $first (i32.const 2)))
    (call_indirect $next (type $answer) (i32.const 1)))
  (func (export "empty") (param $index i32) (result i32)
    local.get $index table.get 0 ref.is_null)
  (func (export "fill") (param $count i32)
    (table.fill $next (i32.const 1) (ref.func $forty) (local.get $count)))
  (func (export "grow") (result i32)
    ref.func $two i32.const 1 table.grow $next)
  (func (export "size") (result i32) (table.size 1))
  (func (export "null_call") (result i32)
    i32.const 1 call_indirect (type $answer))
  (func (export "wrong_type") (result i32)
    i32.const 0 call_indirect 1 (type $answer))
  (func (export "outside") (result i32)
    i32.const 3 call_indirect (type $answer)))
