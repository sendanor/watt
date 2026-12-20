// Host-side validation of the explicit files to share with an AI provider.
export function agentArgs(verb, args, resolve, current) {
  // WATT already parsed the flags. Keep the resolved path and range
  // visible in the confirmation before making a separate AI request.
  if (verb === "explain") {
    const [file, range, question, format, port] = args;
    if (args.length !== 5 || port) throw Error("Invalid explanation request.");
    return { path: resolve(file), question, lines: range || undefined, json: format === "json", use: [] };
  }
  const inputs = [],
    use = [];
  const flags = new Map();
  for (let i = 0; i < args.length; i++) {
    const name = args[i];
    if (!name.startsWith("--")) {
      inputs.push(name);
      continue;
    }
    const valid = ["--suite", "--use", ...(verb === "generate" ? ["--output"] : [])];
    if (!valid.includes(name) || !args[i + 1] || flags.has(name))
      throw Error("Invalid or repeated option " + name);
    if (name === "--use") use.push(resolve(args[++i]));
    else flags.set(name, args[++i]);
  }
  if (verb !== "generate" && inputs.length > 1) throw Error("Choose one file.");
  const path =
    verb === "generate" ? resolve(flags.get("--output")) : inputs.length ? resolve(inputs[0]) : current;
  if (!/\.watt?$/.test(path)) throw Error("Choose a .watt or .wat file.");
  const question = verb === "generate" ? inputs.join(" ") : undefined;
  const suite = flags.has("--suite") ? resolve(flags.get("--suite")) : undefined;
  return { path, question, suite, use };
}
