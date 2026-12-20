(module (func (export "square") (param i32) (result i32)
    (i32.add (i32.mul (local.get 0) (local.get 0)) (i32.const 0))))

;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
