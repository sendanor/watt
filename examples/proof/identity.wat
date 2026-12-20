(module
  (func (export "identity") (param $x i32) (result i32)
    (i32.add (local.get $x) (i32.const 0))))

;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
