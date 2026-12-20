(module
  (; (test (args) (; (unknown ;) (expect INVALID ; nested, deliberately incomplete ;)
  (memory $ram (export "memory") (data "A" "B"))
  (table $dispatch (export "dispatch") funcref (elem $one $one $one))
  (data $tail (memory $ram) (offset i32.const 2) "C")
  (elem $active (table $dispatch) (offset (i32.const 0)) func $two)
  (elem $passive func $two)
  (elem $unused declare func $one)
  (global $answer i32 i32.const 42)
  (func $one (result i32) i32.const 1)
  (func $two (result i32) global.get $answer)
  (func (export "main") (result i32)
    i32.const 1 i32.const 0 i32.const 1 table.init $dispatch $passive
    elem.drop $passive
    i32.const 2 i32.const 1 i32.const 1 table.copy $dispatch $dispatch
    i32.const 2 call_indirect $dispatch (result i32)))

;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
