import { executeWasi } from "./wasm.mjs";
import { digest } from "./access.mjs";
import { parent, resolvePath } from "./paths.mjs";
import { DiskError, loadSources } from "./disk.mjs";

const encoder = new TextEncoder();
const encode = (data) => btoa(String.fromCharCode(...new Uint8Array(data)));
const decode = (text) => Uint8Array.from(atob(text), (ch) => ch.charCodeAt(0));

async function master(secret) {
  if (!/^[a-f0-9]{64}$/i.test(secret)) throw Error("Missing encryption key");
  const bytes = Uint8Array.from(secret.match(/../g), (pair) => parseInt(pair, 16));
  return crypto.subtle.importKey("raw", bytes, "AES-GCM", false, ["encrypt", "decrypt"]);
}

function params(owner, model, iv) {
  const additionalData = encoder.encode(JSON.stringify(["watt-studio", "openai", 1, owner, model]));
  return { name: "AES-GCM", iv, additionalData, tagLength: 128 };
}

const validKey = (value) => typeof value === "string" && /^sk-[A-Za-z0-9_-]{16,512}$/.test(value);
const validModel = (model, key) =>
  typeof model === "string" &&
  /^[a-zA-Z0-9_.:-]{1,128}$/.test(model) &&
  !model.startsWith("sk-") &&
  !model.includes(key);
export async function seal(secret, owner, model, value) {
  if (!validKey(value) || !validModel(model, value)) throw Error("Invalid settings");
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const bytes = await crypto.subtle.encrypt(
    params(owner, model, iv),
    await master(secret),
    encoder.encode(value),
  );
  return ["v1", encode(iv), encode(bytes)].join(".");
}

async function decrypt(secret, owner, { model, envelope }) {
  const [version, nonce, data, ...rest] = envelope.split(".");
  const iv = decode(nonce);
  if (version !== "v1" || iv.length !== 12 || rest.length) throw Error("Invalid envelope");
  const value = await crypto.subtle.decrypt(params(owner, model, iv), await master(secret), decode(data));
  return new TextDecoder().decode(value);
}

// Both endpoints use a fixed host, refuse redirects and bound response size.
async function readReply(reply, maxBytes = 1048576) {
  if (!reply.ok) throw Error("Provider rejected request");
  const reader = reply.body.getReader();
  const decoder = new TextDecoder();
  let bytes = 0,
    json = "";
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    bytes += value.byteLength;
    if (bytes > maxBytes) {
      await reader.cancel();
      throw Error("Oversized reply");
    }
    json += decoder.decode(value, { stream: true });
  }
  return JSON.parse(json + decoder.decode());
}

export async function changeModel(secret, owner, settings, model) {
  return seal(secret, owner, model, await decrypt(secret, owner, settings));
}

export async function listModels(secret, owner, settings, preview, send = fetch) {
  const key = preview === undefined ? await decrypt(secret, owner, settings) : preview;
  if (!validKey(key)) throw Error("Invalid key");
  const result = await readReply(
    await send("https://api.openai.com/v1/models", {
      method: "GET",
      redirect: "error",
      signal: AbortSignal.timeout(10000),
      headers: { Authorization: "Bearer " + key },
    }),
  );
  const ids = result.data.map((item) => item?.id).filter((id) => validModel(id, key));
  return [...new Set(ids)].sort();
}

export async function requestText(secret, owner, settings, prompt, send = fetch, instructions) {
  const key = await decrypt(secret, owner, settings);
  if (!prompt || prompt.includes(key)) throw Error("Invalid input");
  const result = await readReply(
    await send("https://api.openai.com/v1/responses", {
      method: "POST",
      redirect: "error",
      signal: AbortSignal.timeout(30000),
      headers: { "Content-Type": "application/json", Authorization: "Bearer " + key },
      body: JSON.stringify({ input: prompt, ...(instructions && { instructions, text: { format: { type: "json_object" } } }), model: settings.model, store: false, max_output_tokens: 1024 }),
    }),
  );
  const text = result.output
    .filter((x) => x.type === "message" && x.role === "assistant")
    .flatMap((x) => x.content)
    .filter((x) => x.type === "output_text")
    .map((x) => x.text)
    .join("");
  if (result.status !== "completed" || !text || text.includes(key)) throw Error("Invalid reply");
  return text;
}

// Use the bundled policy even when the profile has a private compiler.
export async function reviewSelection(secret, owner, settings, body, disk, modules, reserve) {
  const paths = [body.path, ...(Array.isArray(body.use) ? body.use : [])];
  if (disk.revision !== body.revision || paths.length < 2 ||
      new Set(paths).size !== paths.length || !paths.every(path =>
        typeof path === "string" && /\.watt?$/.test(path) && Object.hasOwn(disk.files, path)))
    throw new DiskError("Select distinct saved WATT sources on the current disk.");
  const key = await decrypt(secret, owner, settings);
  await loadSources(disk, paths);
  const sources = paths.map(path => [path, disk.files[path]]);
  const files = [], analysis = [], omitted = ["Only selected files. No execution or history."];
  let instructions;
  for (const [path, input] of sources) {
    if (input.includes(key) || path.includes(key)) throw Error("Invalid input");
    const { output } = executeWasi(modules.source, ["source.wasm", "architecture-entry", "input"],
      { input }, "", null, { outputs: [] });
    const split = output.indexOf("\n");
    if (split < 1) throw new DiskError("Cannot prepare review.");
    instructions = output.slice(0, split);
    const report = JSON.parse(output.slice(split + 1));
    analysis.push({ path, report });
    files.push({ path, sha256: await digest(input) });
    for (const dependency of report.dependencies) {
      let target;
      try { target = resolvePath(disk, parent(path), dependency, true); } catch { target = null; }
      if (!paths.includes(target)) omitted.push({ path, dependency });
    }
  }
  const prompt = JSON.stringify({ sources, analysis, omitted });
  const destination = { provider: "openai", model: settings.model, endpoint: "https://api.openai.com/v1/responses" };
  const revision = await digest(JSON.stringify([owner, settings.envelope, destination, disk.revision, instructions, prompt]));
  const preview = { revision, files, analysis, omitted, destination };
  if (body.approve !== undefined) {
    if (body.approve !== revision) throw new DiskError("Review selection changed. Preview again.");
    await reserve();
    const reply = await requestText(secret, owner, settings, prompt, fetch, instructions);
    preview.findings = modules.reviewFindings(reply, sources, [key]);
  }
  return { output: JSON.stringify(preview) };
}

// Responses function calls and their outputs are replayed within one
// assistant turn. The caller persists only the visible two-message exchange.
export async function requestAssistant(secret, owner, settings, request, signal, limits, send = fetch) {
  const key = await decrypt(secret, owner, settings);
  const body = JSON.stringify({
    ...request, model: settings.model, store: false,
    include: ["reasoning.encrypted_content"], max_output_tokens: limits.tokens,
  });
  if (body.includes(key)) throw new DiskError("Remove credentials from the assistant input.");
  try {
    const result = await readReply(await send("https://api.openai.com/v1/responses", {
      method: "POST",
      redirect: "error",
      signal,
      headers: { "Content-Type": "application/json", Authorization: "Bearer " + key },
      body,
    }), limits.wire);
    if (JSON.stringify(result).includes(key)) throw Error("Provider returned credential");
    return result;
  } catch {
    throw new DiskError("Cannot complete the OpenAI request. Check your model and key, then try again.");
  }
}
