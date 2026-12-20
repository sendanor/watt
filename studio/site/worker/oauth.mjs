// MCP authorization for external clients, separate from Sites sign-in.
// Public clients use S256 PKCE. No arbitrary callbacks, client metadata
// fetches, client secrets, password grants or persistent refresh credentials.
import { allowed, digest, issue, random } from "./access.mjs";

const clients = new Map([
  ["https://chatgpt.com/connector_platform_oauth_redirect", "ChatGPT"],
  ["https://claude.ai/api/mcp/auth_callback", "Claude"],
]);
const scopes = ["watt.read", "watt.write"];
const reply = (body, status = 200) =>
  Response.json(body, { status, headers: { "Cache-Control": "no-store" } });
const invalid = (error = "invalid_request") => reply({ error }, 400);
const redirect = (location) =>
  new Response(null, { status: 303, headers: { Location: location, "Cache-Control": "no-store" } });
const b64url = (bytes) =>
  btoa(String.fromCharCode(...new Uint8Array(bytes)))
    .replaceAll("+", "-")
    .replaceAll("/", "_")
    .replace(/=+$/, "");
export async function challenge(verifier) {
  return b64url(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(verifier)));
}

async function bodyOf(req) {
  const reader = req.body.getReader(),
    chunks = [];
  let size = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) return new TextDecoder().decode(Uint8Array.from(chunks));
    size += value.length;
    if (size > 8192) {
      await reader.cancel();
      throw Error("Oversized request");
    }
    chunks.push(...value);
  }
}
async function register(req, db) {
  const data = JSON.parse(await bodyOf(req));
  const uri = data.redirect_uris?.[0];
  if (
    !Array.isArray(data.redirect_uris) ||
    data.redirect_uris.length !== 1 ||
    !clients.has(uri) ||
    (data.token_endpoint_auth_method ?? "none") !== "none"
  )
    return invalid("invalid_client_metadata");
  if (!(await allowed(db, "registration", "general"))) return reply({ error: "slow_down" }, 429);
  const id = crypto.randomUUID();
  await db.prepare("INSERT INTO clients(id,redirect) VALUES(?,?)").bind(id, uri).run();
  return reply(
    {
      client_id: id,
      redirect_uris: [uri],
      token_endpoint_auth_method: "none",
      grant_types: ["authorization_code"],
      response_types: ["code"],
    },
    201,
  );
}
async function exchange(req, db, audience) {
  const data = new URLSearchParams(await bodyOf(req));
  const code = data.get("code"),
    verifier = data.get("code_verifier");
  if (
    data.get("grant_type") !== "authorization_code" ||
    data.get("resource") !== audience ||
    !/^code_[a-f0-9]{64}$/.test(code) ||
    !/^[a-zA-Z0-9._~-]{43,128}$/.test(verifier)
  )
    return invalid("invalid_grant");
  const token = "watt_" + random();
  const now = Date.now();
  const row = await db
    .prepare(
      `UPDATE grants SET digest=?,challenge=NULL,expires=?
        WHERE digest=? AND expires>? AND challenge=? AND audience=? AND client=?
        AND client IN (SELECT id FROM clients WHERE redirect=?) RETURNING writable`,
    )
    .bind(
      await digest(token),
      now + 86400000,
      await digest(code),
      now,
      await challenge(verifier),
      audience,
      data.get("client_id"),
      data.get("redirect_uri"),
    )
    .first();
  if (!row) return invalid("invalid_grant");
  return reply({
    access_token: token,
    token_type: "Bearer",
    expires_in: 86400,
    scope: row.writable ? scopes.join(" ") : scopes[0],
  });
}

async function authorize(req, db, url, audience) {
  const query = url.searchParams;
  if (url.search.length > 4096 || new Set(query.keys()).size !== query.size) return invalid();
  const client = query.get("client_id"),
    callback = query.get("redirect_uri"),
    state = query.get("state");
  const pkce = query.get("code_challenge");
  const requested = (query.get("scope") ?? scopes[0]).split(" ");
  if (
    !client ||
    !state ||
    !clients.has(callback) ||
    query.get("resource") !== audience ||
    query.get("response_type") !== "code" ||
    query.get("code_challenge_method") !== "S256" ||
    !/^[A-Za-z0-9_-]{43}$/.test(pkce) ||
    !requested.includes(scopes[0]) ||
    requested.some((s) => !scopes.includes(s))
  )
    return invalid();
  const match = await db
    .prepare("SELECT id FROM clients WHERE id=? AND redirect=?")
    .bind(client, callback)
    .first();
  if (!match) return invalid("invalid_client");
  const owner = req.headers.get("oai-authenticated-user-id");
  if (!owner) {
    // Start Sites sign-in from a same-origin top-level link, including
    // when an external client opened this page across origins.
    const next = encodeURIComponent(url.pathname + url.search);
    return new Response(
      `<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Sign in to WATT Studio</title>
<style>body{background:#10151d;color:#eef3fc;font:17px/1.6 system-ui;max-width:500px;margin:12vh auto;padding:24px}a{color:#65dfb2}</style>
<h1>WATT Studio</h1><p>Sign in to review the connection request from ${clients.get(callback)}.</p>
<a href="/signin-with-chatgpt?return_to=${next}" target="_top">Continue with ChatGPT</a></html>`,
      { headers: { "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store" } },
    );
  }
  const label = clients.get(callback);
  const wantsWrite = requested.includes(scopes[1]);
  const bind = (nonce) => digest(JSON.stringify([owner, nonce, url.href]));
  if (req.method === "GET") {
    if (!(await allowed(db, owner, "general"))) return reply({ error: "slow_down" }, 429);
    const nonce = random();
    await db
      .prepare(
        `INSERT INTO connections(owner,digest,expires,writable) VALUES(?,?,?,?)
            ON CONFLICT(owner) DO UPDATE SET digest=excluded.digest,expires=excluded.expires,writable=excluded.writable`,
      )
      .bind(owner, await bind(nonce), Date.now() + 300000, wantsWrite ? 1 : 0)
      .run();
    // Only constant allowlisted labels and a random hex string enter HTML.
    return new Response(
      `<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Connect ${label} to WATT Studio</title>
<style>body{background:#10151d;color:#eef3fc;font:17px/1.6 system-ui;max-width:500px;margin:12vh auto;padding:24px}button{padding:12px 20px;font:inherit;background:#65dfb2;border:0;border-radius:8px}a{color:#65dfb2}label{display:block;margin:20px 0}</style>
<h1>Connect ${label}?</h1><p>For 24 hours, ${label} can read all source files on your WATT Studio disk, build modules and run code and tests. The client can receive private code. It cannot access your API key or use AI commands.</p>
<form method="post"><input type="hidden" name="nonce" value="${nonce}">
${wantsWrite ? '<label><input type="checkbox" name="write"> Also allow creating and replacing files, creating directories and removing empty directories</label>' : ""}
<button name="decision" value="allow">Allow access</button> <a href="/">Cancel</a></form></html>`,
      { headers: { "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store" } },
    );
  }
  if (req.method !== "POST" || req.headers.get("Origin") !== url.origin) return invalid();
  const form = new URLSearchParams(await bodyOf(req));
  const confirmed = await db
    .prepare("DELETE FROM connections WHERE owner=? AND digest=? AND expires>? RETURNING writable")
    .bind(owner, await bind(form.get("nonce")), Date.now())
    .first();
  if (!confirmed || form.get("decision") !== "allow") return invalid("access_denied");
  const { token } = await issue(
    db,
    owner,
    audience,
    label + " (OAuth)",
    !!confirmed.writable && form.has("write"),
    client,
    pkce,
  );
  return redirect(callback + "?" + new URLSearchParams({ code: token, state, iss: url.origin }));
}

export async function oauth(req, env) {
  const url = new URL(req.url);
  const issuer = url.origin,
    resource = issuer + "/api/mcp";
  try {
    if (
      url.pathname === "/.well-known/oauth-protected-resource/api/mcp" ||
      url.pathname === "/.well-known/oauth-protected-resource"
    )
      return reply({
        resource,
        authorization_servers: [issuer],
        scopes_supported: scopes,
        bearer_methods_supported: ["header"],
      });
    if (url.pathname === "/.well-known/oauth-authorization-server")
      return reply({
        issuer,
        authorization_endpoint: issuer + "/oauth/authorize",
        token_endpoint: issuer + "/oauth/token",
        registration_endpoint: issuer + "/oauth/register",
        response_types_supported: ["code"],
        scopes_supported: scopes,
        grant_types_supported: ["authorization_code"],
        token_endpoint_auth_methods_supported: ["none"],
        code_challenge_methods_supported: ["S256"],
        authorization_response_iss_parameter_supported: true,
      });
    if (url.pathname === "/oauth/register" && req.method === "POST") return await register(req, env.DB);
    if (url.pathname === "/oauth/token" && req.method === "POST")
      return await exchange(req, env.DB, resource);
    if (url.pathname === "/oauth/authorize") return await authorize(req, env.DB, url, resource);
    return invalid();
  } catch {
    return invalid();
  }
}
