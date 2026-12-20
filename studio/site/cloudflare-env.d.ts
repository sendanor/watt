declare namespace Cloudflare {
  interface Env {
    DB: D1Database;
    WATT_SETTINGS_KEY?: string;
    BUCKET?: R2Bucket;
  }
}
declare module "*.wasm" {
  const wasm: WebAssembly.Module;
  export default wasm;
}
