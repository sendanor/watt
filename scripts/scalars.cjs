// Generate one unchanged WAT corpus for WABT, C0 and the guest.
// The operation list and input types are independent of compiler.watt.
const assert = require("node:assert/strict")
const functions = []
function add(name, result, body) {
  functions.push('  (func (export "' + name + '") (result ' + result + ') ' + body + ')')
}

function group(type, names, arity = 1, result = type) {
  const values = [type + ".const 17", type + ".const 3"]
  for (const op of names.split(" ")) {
    const name = type + "." + op
    add(name, result, values.slice(0, arity).join(" ") + " " + name)
  }
}

for (const int of ["i32", "i64"]) {
  group(int, "eqz", 1, "i32")
  group(int, "eq ne lt_s lt_u gt_s gt_u le_s le_u ge_s ge_u", 2, "i32")
  group(int, "clz ctz popcnt extend8_s extend16_s")
  group(int, "add sub mul div_s div_u rem_s rem_u and or xor shl shr_s shr_u rotl rotr", 2)
  for (const float of ["f32", "f64"]) {
    for (const sign of ["s", "u"]) {
      for (const kind of ["trunc", "trunc_sat"]) {
        const name = int + "." + kind + "_" + float + "_" + sign
        add(name, int, float + ".const 17.75 " + name)
      }
      const name = float + ".convert_" + int + "_" + sign
      add(name, float, int + ".const -17 " + name)
    }
  }
}
group("i64", "extend32_s")
for (const float of ["f32", "f64"]) {
  group(float, "eq ne lt gt le ge", 2, "i32")
  group(float, "abs neg ceil floor trunc nearest sqrt")
  group(float, "add sub mul div min max copysign", 2)
}
for (const name of [
  "i32.wrap_i64", "i64.extend_i32_s", "i64.extend_i32_u", "f32.demote_f64", "f64.promote_f32",
  "i32.reinterpret_f32", "i64.reinterpret_f64", "f32.reinterpret_i32", "f64.reinterpret_i64",
]) {
  const [result, op] = name.split(".")
  add(name, result, op.split("_")[1] + ".const 17 " + name)
}
assert.equal(functions.length, 136)

// Every load and store width, including signed and unsigned narrow loads.
for (const type of ["i32", "i64", "f32", "f64"]) {
  const widths = type === "i64" ? [8, 16, 32] : type === "i32" ? [8, 16] : []
  for (const width of ["", ...widths]) {
    const store = type + ".store" + width
    for (const sign of width ? ["_s", "_u"] : [""]) {
      const load = type + ".load" + width + sign
      add(load, type, "i32.const 0 " + type + ".const -3 " + store + " i32.const 0 " + load)
    }
  }
}
// The signed block type index here requires more than one LEB byte.
add("block", "i32", "i32.const 42 block (param i32) (result i32) end")
console.log(["(module", "  (memory 1)", ...functions, ")"].join("\n"))
