;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
(module
  (rec
    (type $Node (struct (field (ref null $Node))))
    (type $Copy (sub final (func (param i32) (result i32)))))
  (type $Wide (func (result i64)))
  (func $copy (type 1) local.get 0)
  (func $named (type $Copy) local.get 0)
  (func $wide (type 2) i64.const 42))
