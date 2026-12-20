(module
  (memory (export "bytes") (export "memory") 1)
  (data (i32.const 0) "\u{41}\u{e4}\u{20ac}\u{1f355}\'\ff")
  (func (export "\u{1f355}") (result i32) i32.const 42)
  (func (export "main") (result i32)
    i32.const 2 i32.load8_u))

;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
