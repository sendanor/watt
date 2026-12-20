(module
  ;; Deliberately violates the identity contract at x = 0.
  (func (export "identity") (param $x i32) (result i32)
    local.get $x
    i32.const 1
    i32.add))

;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
