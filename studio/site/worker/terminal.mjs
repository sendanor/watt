// Host-side validation of the explicit files to share with an AI provider.
export function agentArgs(verb, args, resolve, current) {
  const inputs = [],
    use = [];
  const flags = new Map();
  for (let i = 0; i < args.length; i++) {
    const name = args[i];
    if (!name.startsWith("--")) {
      inputs.push(name);
      continue;
    }
    const valid =
      verb === "explain"
        ? ["--lines", "--question"]
        : ["--suite", "--use", ...(verb === "generate" ? ["--output"] : [])];
    if (!valid.includes(name) || !args[i + 1] || flags.has(name))
      throw Error("Invalid or repeated option " + name);
    if (name === "--use") use.push(resolve(args[++i]));
    else flags.set(name, args[++i]);
  }
  if (verb !== "generate" && inputs.length > 1) throw Error("Choose one file.");
  const path =
    verb === "generate" ? resolve(flags.get("--output")) : inputs.length ? resolve(inputs[0]) : current;
  if (!/\.watt?$/.test(path)) throw Error("Choose a .watt or .wat file.");
  const question = verb === "generate" ? inputs.join(" ") : flags.get("--question");
  const suite = flags.has("--suite") ? resolve(flags.get("--suite")) : undefined;
  return { path, question, lines: flags.get("--lines"), suite, use };
}
