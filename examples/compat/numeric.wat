(module
  (memory 1)
  (table (export "table") 1 funcref)
  (global $n (export "n") (mut i32) (i32.const 0))
  (func (export "main") (result i32)
    (global.set $n (i32.extend8_s (i32.const 255)))
    (i64.store32 (i32.const 0) (i64.extend16_s (i64.const 42)))
    (select
      (i32.wrap_i64 (i64.rotr (i64.rotl (i64.load32_u (i32.const 0)) (i64.const 12)) (i64.const 12)))
      (i32.const 0) (global.get $n))))

;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
