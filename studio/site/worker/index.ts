import { reviewFindings } from "./evidence.mjs";
import handler from "vinext/server/fetch-handler";
import editorBytes from "./editor.mjs";
import compilerBytes from "./compiler-bytes.mjs";
import sourceBytes from "./source-bytes.mjs";
import catalog from "./catalog.mjs";
import library from "./library.wasm";
import watt from "./watt.wasm";
import measure from "./measure.wasm";
import source from "./source.wasm";
import tools from "./tools.wasm";
import compiler from "./compiler.wasm";
import runtime from "./runtime.wasm";
import ask from "./ask.wasm";
import { oauth } from "./oauth.mjs";
import { serve } from "./service.mjs";

export default {
  async fetch(request: Request, env: Cloudflare.Env, ctx: ExecutionContext) {
    const path = new URL(request.url).pathname;
    const api = ["/mcp", "/api/mcp", "/api/studio"].includes(path);
    const response =
      path.startsWith("/oauth/") || path.startsWith("/.well-known/oauth-")
        ? await oauth(request, env)
        : api
          ? await serve(request, env, { reviewFindings, compiler, runtime, ask, watt, tools, source, library, measure, catalog, editorBytes, sourceBytes, compilerBytes })
          : await handler.fetch(request, env, ctx);
    const headers = new Headers(response.headers);
    headers.set("Cache-Control", "private, no-store");
    headers.set("X-Content-Type-Options", "nosniff");
    // Same-origin consent forms need Origin on POST. Never forward the
    // authorization query to a callback on a different origin.
    headers.set("Referrer-Policy", "same-origin");
    const callbacks =
      path === "/oauth/authorize"
        ? " https://chatgpt.com/connector_platform_oauth_redirect https://claude.ai/api/mcp/auth_callback"
        : "";
    headers.set(
      "Content-Security-Policy",
      "frame-ancestors 'none'; object-src 'none'; base-uri 'none'; form-action 'self'" +
        callbacks,
    );
    return new Response(response.body, { status: response.status, headers });
  },
};
