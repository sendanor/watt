// Fixed test leaf. Blocking on our own control pipe simulates a guest which
// cannot service timers or cancellation callbacks. EOF also stops it if its
// owner disappears. No source, credential, service or executable is selected.
import { readSync, writeSync } from "node:fs";

const ticket = Buffer.alloc(1);
if (readSync(0, ticket) !== 1) process.exit(125);
if (!process.env.WATT_COMMAND_TIMEOUT_MS || process.env.NODE_OPTIONS || process.env.HOME)
  process.exit(2);

switch (ticket[0]) {
  case 1:
    writeSync(1, "waiting");
    // There is no second ticket. A normal return cannot count as success.
    process.exitCode = readSync(0, ticket) === 0 ? 125 : 2;
    break;
  case 2:
    writeSync(1, "42");
    writeSync(2, "OK");
    break;
  case 3:
    writeSync(1, "41");
    break;
  default:
    process.exitCode = 2;
}
