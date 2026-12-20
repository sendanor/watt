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
async function readReply(reply) {
  if (!reply.ok) throw Error("Provider rejected request");
  const reader = reply.body.getReader();
  const decoder = new TextDecoder();
  let bytes = 0,
    json = "";
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    bytes += value.byteLength;
    if (bytes > 1048576) {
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

export async function requestText(secret, owner, settings, prompt, send = fetch) {
  const key = await decrypt(secret, owner, settings);
  if (!prompt || prompt.includes(key)) throw Error("Invalid input");
  const result = await readReply(
    await send("https://api.openai.com/v1/responses", {
      method: "POST",
      redirect: "error",
      signal: AbortSignal.timeout(30000),
      headers: { "Content-Type": "application/json", Authorization: "Bearer " + key },
      body: JSON.stringify({ input: prompt, model: settings.model, store: false, max_output_tokens: 1024 }),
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
