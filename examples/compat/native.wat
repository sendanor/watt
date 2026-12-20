(module $state
  (type $next (func (param i32) (result i32)))
  (import "state" "base" (global $base i32))
  (memory $ram (export "memory") (import "state" "ram") 1 2)
  (import "state" "dispatch" (table $dispatch 1 3 funcref))
  (global $value (export "value") (import "state" "value") (mut i32))
  (func $next (export "inc") (import "state" "inc") (type $next))
  (global (export "initial") i32 (global.get $base))
  (export "dispatch" (table $dispatch))
  (elem (i32.const 0) $next)
  (data (global.get $base) ")")
  (func (export "main") (result i32)
    global.get $base i32.load8_u
    i32.const 0 call_indirect (type $next)
    global.set $value global.get $value))

;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
