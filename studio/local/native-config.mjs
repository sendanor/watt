// Read once, at local process startup. This file is operator policy, never
// an HTTP parameter, a workspace asset or input supplied by the compiler.
import { isAbsolute } from "node:path";
import { readPrivateFile } from "./ui/paths.mjs";

const paths = ["executable", "scratch"];
const limits = ["inputBytes", "outputBytes", "timeoutMs", "fuel", "active", "retained"];
const keys = [...paths, "sha256", ...limits];

export function readNativeConfig(file) {
  const bytes = readPrivateFile(file);
  try {
    const text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
    const config = JSON.parse(text);
    // This schema is flat. Count separators outside quoted strings so a
    // repeated key cannot silently change a limit in JSON.parse.
    const separators = text.replace(/"(?:[^"\\]|\\.)*"/g, "").split(":").length - 1;
    if (separators !== keys.length || Object.keys(config).length !== keys.length ||
        !keys.every(key => Object.hasOwn(config, key)) ||
        !paths.every(key => typeof config[key] === "string" && isAbsolute(config[key])) ||
        typeof config.sha256 !== "string" || !/^[a-f0-9]{64}$/.test(config.sha256) ||
        !limits.every(key => Number.isSafeInteger(config[key]) && config[key] > 0) ||
        config.fuel > 1_000_000 || config.timeoutMs > 0x7fffffff)
      throw Error();
    // Only the explicit CLI option can create this host capability.
    return Object.freeze({ ...config, enabled: true });
  } catch {
    // JSON parser diagnostics can include private file contents.
    throw Error("Invalid local native configuration");
  }
}
