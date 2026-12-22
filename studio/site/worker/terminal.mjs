// Host-side validation of the explicit files to share with an AI provider.
export function agentArgs(verb, args, resolve) {
  // WATT already parsed the flags. Keep the resolved path and range
  // visible in the confirmation before making a separate AI request.
  if (verb === "architecture") {
    const [packed, approve, port] = args;
    if (args.length !== 3 || port) throw Error("Studio uses your profile. Omit --mcp-port.");
    const [path, ...use] = packed.split("\n").map(file => resolve(file));
    return { path, use, approve: approve || undefined, json: true };
  }
  if (verb === "explain") {
    const [file, range, question, format, port] = args;
    if (args.length !== 5 || port) throw Error("Invalid explanation request.");
    return { path: resolve(file), question, lines: range || undefined, json: format === "json", use: [] };
  }
  const [file, task, checks, limit, checkpoint, operation, ...libraries] = args;
  const path = resolve(file);
  if (args.length < 6 || !/\.watt?$/.test(path)) throw Error("Choose a .watt or .wat file.");
  const use = libraries.map((spec) => {
    const [name, ...pin] = spec.split("@");
    return [resolve(name), ...pin].join("@");
  });
  return {
    path, question: task, suite: checks ? resolve(checks) : undefined, use,
    iterations: Number(limit), session: checkpoint ? resolve(checkpoint) : undefined, resume: operation === "resume",
  };
}
