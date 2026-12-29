(module
  (memory (export "memory") 1)
  (data (i32.const 0) "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz!?")
  ;; Standard byte reversal used by both bootstrap SHA-256 implementations.
  (func $be32 (param $v i32) (result i32)
    (i32.or (i32.and (i32.rotl (local.get $v) (i32.const 8)) (i32.const 0x00ff00ff))
      (i32.and (i32.rotr (local.get $v) (i32.const 8)) (i32.const 0xff00ff00))))
  ;; Exact first loop of the source compressor; the result observes the
  ;; final induction value used by its following scalar schedule loop.
  (func $words (export "words") (param $p i32) (result i32) (local $i i32)
    (loop $words
      (i32.store offset=65504 (local.get $i) (call $be32 (i32.load (i32.add (local.get $p) (local.get $i)))))
      (local.set $i (i32.add (local.get $i) (i32.const 4)))
      (br_if $words (i32.lt_u (local.get $i) (i32.const 64))))
    local.get $i))
