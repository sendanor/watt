(module
  (memory 1)
  ;; Standard byte reversal used by both bootstrap SHA-256 implementations.
  (func $reverse32 (param $v i32) (result i32)
    (i32.or (i32.and (i32.rotl (local.get $v) (i32.const 8)) (i32.const 0x00ff00ff))
      (i32.and (i32.rotr (local.get $v) (i32.const 8)) (i32.const 0xff00ff00))))
  ;; Exact first loop of the source compressor; the result observes the
  ;; final induction value used by its following scalar schedule loop.
  (func $convert (param $input i32) (result i32) (local $index i32)
    (loop $convert
      (i32.store offset=30500 (local.get $index) (call $reverse32 (i32.load (i32.add (local.get $input) (local.get $index)))))
      (local.set $index (i32.add (local.get $index) (i32.const 4)))
      (br_if $convert (i32.lt_u (local.get $index) (i32.const 64))))
    local.get $index))
