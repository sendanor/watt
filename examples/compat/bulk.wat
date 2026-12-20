(module
  (memory $ram 1)
  (table $dispatch 1 funcref)
  (global $answer i32 (i32.const 42))
  (export "memory" (memory $ram))
  (export "table" (table $dispatch))
  (export "answer" (global $answer))
  (func (export "main") (result i32)
    (memory.init $bytes (i32.const 10) (i32.const 0) (i32.const 2))
    data.drop $bytes
    (i32.load8_u (i32.const 11)))
  (data $bytes "!*")
  (func (export "saturate") (result i64)
    f64.const inf i64.trunc_sat_f64_s))

;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
