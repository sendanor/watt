;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
(module
  (type $answer (func (result i32)))
  ;; Table zero cannot be called. Both indirect transfers must keep index 1.
  (table $opaque 1 externref)
  (table $dispatch 2 funcref)
  (global $slot i32 (i32.add (i32.const 0) (i32.const 1)))
  (elem (table $dispatch) (offset i32.const 4 i32.const 3 i32.sub)
    funcref (ref.func $value))

  (func $value (result i32)
    (i32x4.extract_lane 1 (v128.const i32x4 0 42 0 0)))
  (func $jump (result i32)
    global.get $slot return_call_indirect 1 (type $answer))
  (func (export "main") (result i32)
    return_call $jump)
  (func (export "empty") (result i32)
    (return_call_indirect $dispatch (type $answer) (i32.const 0))))
