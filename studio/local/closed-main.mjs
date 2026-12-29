// Admit only the scalar core instructions shared by the two local engines.
// The caller owns an immutable snapshot and enforces the input byte budget.
export function closedMain(bytes) {
  if (!(bytes instanceof Uint8Array) || !(bytes.buffer instanceof ArrayBuffer) ||
      bytes.buffer.resizable || !WebAssembly.validate(bytes)) return false;

  // Validation checks binary bounds, integer encodings and control flow.
  // This pass only identifies the exact section and instruction subset.
  let at = 8;
  function integer() {
    let value = 0;
    for (let shift = 0; ; shift += 7) {
      const byte = bytes[at++];
      value += (byte & 127) * 2 ** shift;
      if (!(byte & 128)) return value;
    }
  }

  function scalarVector() {
    const count = integer();
    for (let i = 0; i < count; i++) if (bytes[at++] !== 0x7f) return -1;
    return count;
  }

  function mainName() {
    return integer() === 4 && bytes[at++] === 0x6d && bytes[at++] === 0x61 &&
      bytes[at++] === 0x69 && bytes[at++] === 0x6e;
  }

  function nameSection() {
    return integer() === 4 && bytes[at++] === 0x6e && bytes[at++] === 0x61 &&
      bytes[at++] === 0x6d && bytes[at++] === 0x65;
  }

  function scalarBody(end) {
    const groups = integer();
    for (let i = 0; i < groups; i++) {
      integer();
      if (bytes[at++] !== 0x7f) return false;
    }
    while (at < end) {
      const op = bytes[at++];
      switch (op) {
        case 0x00: // unreachable
        case 0x01: // nop
        case 0x05: // else
        case 0x0b: // end
        case 0x0f: // return
        case 0x1a: // drop
        case 0x1b: // select
          break;
        case 0x02: // block
        case 0x03: // loop
        case 0x04: // if
          // Only empty and i32 blocks. Typed blocks are outside this subset.
          if (bytes[at] !== 0x40 && bytes[at] !== 0x7f) return false;
          at++;
          break;
        case 0x0c: // br
        case 0x0d: // br_if
        case 0x10: // call
        case 0x20: // local.get
        case 0x21: // local.set
        case 0x22: // local.tee
        case 0x41: // i32.const (only the signed LEB extent is needed)
          integer();
          break;
        default:
          if (!(op >= 0x45 && op <= 0x4f) && !(op >= 0x67 && op <= 0x78)) return false;
      }
    }
    return at === end;
  }

  const mainTypes = [];
  const functions = [];
  let main = -1;
  while (at < bytes.length) {
    const id = bytes[at++];
    const size = integer();
    const end = at + size;
    switch (id) {
      case 0:
        // Debug names do not affect execution. Other custom sections can
        // carry engine-specific metadata and stay on the default route.
        if (!nameSection()) return false;
        at = end;
        break;
      case 1: {
        const count = integer();
        for (let i = 0; i < count; i++) {
          if (bytes[at++] !== 0x60) return false;
          const params = scalarVector();
          if (params < 0) return false;
          const results = scalarVector();
          if (results < 0 || results > 1) return false;
          mainTypes.push(params === 0 && results === 1);
        }
        break;
      }
      case 3: {
        const count = integer();
        for (let i = 0; i < count; i++) functions.push(integer());
        break;
      }
      case 7:
        if (integer() !== 1 || !mainName() || bytes[at++] !== 0) return false;
        main = integer();
        break;
      case 10: {
        const count = integer();
        for (let i = 0; i < count; i++) {
          const length = integer();
          if (!scalarBody(at + length)) return false;
        }
        break;
      }
      default:
        return false;
    }
    if (at !== end) return false;
  }
  return mainTypes[functions[main]] === true;
}
