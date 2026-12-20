(module
  (type $pair (func (param i32) (result i32 i64)))
  (table 1 funcref)
  (elem (i32.const 0) $pair-up)
  (func $pair-up (export "pair") (type $pair)
    local.get 0 i64.const 2 return)
  (func (export "branch") (param i32) (result i32) (result i64)
    block $exit (result i32 i64)
      i32.const 40 i64.const 2 local.get 0 br_if $exit
      drop drop
      i32.const 11 i64.const 12
    end $exit)
  (func (export "choose") (param i32) (result i32 i64)
    i32.const 7 local.get 0
    if $choice (type $pair)
      i64.const 8
    else $choice
      i64.const 9
    end $choice)
  (func (export "repeat") (param i32) (result i32)
    local.get 0
    loop $again (param i32) (result i32)
      i32.const 1 i32.sub local.tee 0 local.get 0 br_if $again
    end)
  (func (export "folded") (result i64 f64)
    i32.const 4
    (block (param i32) (result i64 f64)
      i64.extend_i32_u f64.const 0.5))
  (func (export "identity") (param i32) (result i32)
    local.get 0 i32.const 0 if (param i32) (result i32) nop end)
  (func (export "dead") (result i32)
    i32.const 42 br 0
    select drop i32.add)
  (func (export "trap") (result i32)
    unreachable i64.const 9 drop)
  (func (export "main") (param) (result i32) (local)
    i32.const 40 i32.const 0 call_indirect (param i32) (result i32 i64)
    i32.wrap_i64 i32.add))

;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
