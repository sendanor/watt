(module
  (memory 1)
  (global $tenth f64 (f64.const 1e-1))
  (global $scale f32 (f32.const 1_0.0_0e+0_1))
  (func (export "scale") (param f32) (result f64)
    (f32.store (i32.const 0) (f32.mul (local.get 0) (global.get $scale)))
    (f64.add (global.get $tenth) (f64.promote_f32 (f32.load (i32.const 0)))))
  (func (export "tiny") (result f32) f32.const 0x1p-149)
  (func (export "smaller") (result f64) f64.const 0x1p-1074)
  (func (export "negative") (result f32) f32.const -0)
  (func (export "zero") (result f32) f32.const 0x0)
  (func (export "underflow") (result f32) f32.const 0x1p-160)
  (func (export "payload") (result i32) f32.const nan:0x400001 i32.reinterpret_f32)
  (func (export "invalid") (result f64) f64.const nan)
  (func (export "infinite") (result f64) f64.const -inf)
  (func (export "trap") (result i32) f32.const +inf i32.trunc_f32_s)
  (func (export "tie") (result f32) f32.const 0x1.000003p0)
  (func (export "precision") (result f64) f64.const 3.141592653589793238462643383279)
  (func (export "large") (result f64) f64.const 1.7976931348623157e308)
  (func (export "convert") (result i32)
    (i32.trunc_f64_u (f64.sqrt (f64.convert_i64_s (i64.const 1764))))))

;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
