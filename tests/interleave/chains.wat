;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
(module
  ;; Three independent recurrences with the same trip count.
  (func (export "main") (result i32)
    (local $a i32) (local $b i32) (local $c i32) (local $n i32)
    (loop $step
      (local.set $a (i32.add (local.get $a) (i32.const 5)))
      (local.set $a (i32.mul (local.get $a) (i32.const 3)))
      (local.set $a (i32.sub (local.get $a) (i32.const 8)))
      (local.set $b (i32.add (local.get $b) (i32.const 7)))
      (local.set $b (i32.mul (local.get $b) (i32.const 5)))
      (local.set $b (i32.sub (local.get $b) (i32.const 12)))
      (local.set $c (i32.add (local.get $c) (i32.const 11)))
      (local.set $c (i32.mul (local.get $c) (i32.const 7)))
      (local.set $c (i32.sub (local.get $c) (i32.const 65)))
      (br_if $step (i32.lt_u (local.tee $n (i32.add (local.get $n) (i32.const 1))) (i32.const 1024))))
    ;; The independent wrapping recurrence gives 0xba013c00 before this bias.
    (i32.add (i32.const 0x45fec42a)
      (i32.add (i32.add (local.get $a) (local.get $b)) (local.get $c)))))
