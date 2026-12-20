// Parse a small argv grammar. Never interpolate shell variables, start
// processes or treat a model response as a terminal command.
export function words(raw) {
  const words = [];
  let word = "",
    quote = "";
  for (const char of raw.trim()) {
    if (quote) {
      if (char === quote) quote = "";
      else word += char;
    } else if (char === '"' || char === "'") quote = char;
    else if (/\s/.test(char)) {
      if (word) words.push(word);
      word = "";
    } else word += char;
  }
  if (quote) throw Error("Close the quoted string.");
  if (word) words.push(word);
  if (words[0] === "watt") words.shift();
  return words;
}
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
export const native = [
  "doc",
  "lint",
  "fmt",
  "query",
  "review",
  "patch",
  "tool",
  "expand",
  "lsp",
  "prove",
  "verify",
  "bench",
  "profile",
];
export const help = [
  "Use watt COMMAND or COMMAND.",
  "pwd · ls [DIR] · cd [DIR] · mkdir DIR · rmdir DIR · disk list",
  "cat FILE · open FILE · new FILE · cp FROM TO · mv FROM TO · rm FILE",
  "check [FILE] · build [FILE] · test [FILE] · run [FILE] [--invoke] [EXPORT] [ARGS…]",
  "repl i32.const 42 · index [FILE…]",
  "library [orgs | projects [ORG] | list | search TEXT | show PATH | install ORG/PROJECT[/PATH]]",
  'explain [FILE] [--lines 2-5] [--question "How does it work?"]',
  'generate "Task" --output NEW.watt [--use FILE] [--suite FILE]',
  "optimize [FILE] [--suite FILE] · ask QUESTION · models · model [ID] · clear · help",
  "Native CLI required: " + native.join(", "),
].join("\n");
