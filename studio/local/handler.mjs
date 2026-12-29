// Node local ingress. The same service handles all Studio and MCP calls.
// No raw browser/forwarded identity header is trusted.
import { realpath } from "node:fs/promises";
import { dirname, join, extname } from "node:path";
import { serve } from "../site/worker/service.mjs";
import { digest } from "../site/worker/access.mjs";
import { secureAncestors } from "./ui/paths.mjs";
import { sha, stageFile } from "./ui/integrity.mjs";

const json = (body, status = 200, headers = {}) => Response.json(body, { status, headers });
const denied = () => json({ error: "Same-origin requests only." }, 403);
const sameOrigin = (request, origin) =>
  request.headers.get("origin") === origin && request.headers.get("sec-fetch-site") !== "cross-site";
const mime = new Map([
  [".html", "text/html; charset=utf-8"], [".js", "text/javascript; charset=utf-8"],
  [".css", "text/css; charset=utf-8"], [".json", "application/json"],
  [".svg", "image/svg+xml"], [".png", "image/png"], [".ico", "image/x-icon"],
  [".txt", "text/plain; charset=utf-8"], [".woff2", "font/woff2"],
]);

async function smallJson(request) {
  if (request.headers.get("content-type")?.split(";")[0] !== "application/json") return null;
  const reader = request.body?.getReader();
  if (!reader) return null;
  const decoder = new TextDecoder("utf-8", { fatal: true });
  let raw = "", size = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    size += value.length;
    if (size > 1024) { await reader.cancel(); return null; }
    raw += decoder.decode(value, { stream: true });
  }
  return JSON.parse(raw + decoder.decode());
}

async function asset(request, root, path, assets) {
  if (!["GET", "HEAD"].includes(request.method)) return json({ error: "Use GET." }, 405);
  const relative = path === "/" ? "index.html" : path.slice(1);
  if (!relative.split("/").every(part => /^[a-zA-Z0-9_.-]+$/.test(part) && !part.startsWith(".")))
    return json({ error: "Not found." }, 404);
  try {
    if (!assets || !Object.hasOwn(assets, relative)) throw Error();
    const requested = join(root, relative);
    secureAncestors(dirname(requested));
    const file = await realpath(requested);
    const type = mime.get(extname(file));
    if (file !== requested || !type) throw Error();
    const bytes = stageFile(file);
    const expected = assets[relative];
    if (bytes.length !== expected.size || sha(bytes) !== expected.sha256) throw Error();
    return new Response(request.method === "HEAD" ? null : bytes, { headers: { "Content-Type": type } });
  } catch {
    return json({ error: "Not found." }, 404);
  }
}

export function localHandler({ origin, auth, env, modules, publicRoot, assets, service = serve }) {
  async function handle(request) {
    const url = new URL(request.url);
    if (url.origin !== origin || request.headers.get("host") !== url.host) return denied();
    if (request.headers.get("sec-fetch-site") === "cross-site") return denied();
    const current = auth.session(request.headers, origin);
    if (url.pathname === "/api/local/session" && request.method === "GET") {
      return current ? json({ name: "Local owner", profile: await digest("profile:" + current.owner) })
        : json({ error: "Sign in to this Studio." }, 401);
    }
    if (url.pathname === "/api/local/sign-in" && request.method === "POST") {
      if (!sameOrigin(request, origin)) return denied();
      const body = await smallJson(request).catch(() => null);
      const { cookie, limited } = auth.login(body?.token, origin);
      if (limited) return json({ error: "Too many sign-in attempts." }, 429);
      return cookie ? json({ signedIn: true }, 200, { "Set-Cookie": cookie })
        : json({ error: "Invalid sign-in token." }, 401);
    }
    if (url.pathname === "/local/sign-out") {
      if (request.method === "GET") {
        return new Response('<!doctype html><html lang="en"><title>Sign out</title><p>Sign out of WATT Studio?</p><form method="post"><button>Sign out</button> <a href="/">Cancel</a></form></html>',
          { headers: { "Content-Type": "text/html; charset=utf-8" } });
      }
      if (request.method !== "POST" || !sameOrigin(request, origin)) return denied();
      return new Response(null, { status: 303, headers: { "Set-Cookie": auth.logout(request.headers, origin), Location: "/" } });
    }
    if (["/api/studio", "/mcp", "/api/mcp"].includes(url.pathname)) {
      // External bearer MCP uses the existing independently scoped grant.
      // Same-origin /mcp and browser operations require local authentication.
      if (url.pathname !== "/api/mcp" && !current) return json({ error: "Sign in to this Studio." }, 401);
      const headers = new Headers(request.headers);
      for (const name of [...headers.keys()]) {
        if (name.startsWith("oai-") || name.startsWith("x-forwarded-") || name === "forwarded") headers.delete(name);
      }
      return service(new Request(request, { headers }), env, modules, { owner: current?.owner ?? null });
    }
    if (url.pathname.startsWith("/api/") || url.pathname.startsWith("/oauth/") || url.pathname.startsWith("/.well-known/"))
      return json({ error: "Not available in the local host." }, 404);
    return asset(request, publicRoot, url.pathname, assets);
  }
  return async request => {
    let response;
    try { response = await handle(request); }
    catch { response = json({ error: "Operation failed." }, 400); }
    const headers = new Headers(response.headers);
    headers.set("Cache-Control", "private, no-store");
    headers.set("X-Content-Type-Options", "nosniff");
    headers.set("Referrer-Policy", "same-origin");
    headers.set("Content-Security-Policy", "frame-ancestors 'none'; object-src 'none'; base-uri 'none'; form-action 'self'");
    return new Response(response.body, { status: response.status, headers });
  };
}
