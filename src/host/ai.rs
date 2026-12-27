//! One explicit, text-only capability. Guests cannot choose the provider,
//! read credentials, set headers, select tools or speak the host protocol.
use super::{Command, Disk, Workspace};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::process::Stdio;
use std::sync::{
    atomic::{AtomicU8, Ordering},
    Arc,
};
use wasmtime::Caller;

pub(super) const ABI: &str = "watt_ai_v1";
const MAX_INPUT: usize = 8192;
const MAX_OUTPUT: usize = 32768;
const ADAPTER: &str = concat!(
    include_str!("../../scripts/ai.cjs"),
    "\nconst input = JSON.parse(require('node:fs').readFileSync(0, 'utf8'));",
    "\nmain({...configuration(input.provider, input.env), prompt:input.prompt}).then(s => process.stdout.write(s), () => process.exitCode = 1);"
);

// Bind the client to the host's loopback port and one MCP method. Use
// the same HTTP transport as the native agent without its command loop.
const MCP: &str = concat!(
    "const bundledAI = {};\n",
    include_str!("../../scripts/agent.cjs"),
    r#"
const input = JSON.parse(fs.readFileSync(0,'utf8'));
const env = input.env;
const selection = JSON.parse(protect(input.prompt,env));
mcp({env,fetch},Number(env.WATT_MCP_PORT),input.method,selection).then(result=>{
    if(input.method==='architecture'){
        assert(result.diskRevision===selection.diskRevision && typeof result.revision==='string' &&
            (!selection.approve || (result.revision===selection.approve && Array.isArray(result.findings))) &&
            result.files.length===selection.paths.length &&
            result.files.every((file,i)=>file.path===selection.paths[i]));
        process.stdout.write(protect(JSON.stringify(result),env));
        return;
    }
    assert(result.path===selection.path && result.revision===selection.revision &&
        result.lines===selection.lines && typeof result.explanation==='string');
    process.stdout.write(protect(result.explanation,env));
}).catch(()=>process.exitCode=1);
"#
);

#[derive(Clone)]
pub(super) struct Grant {
    provider: String,
    child: Option<(String, [u8; 32])>,
    builtin: Option<String>,
    remaining: Arc<AtomicU8>,
}

impl Grant {
    pub fn new(
        provider: String,
        workspace: &Workspace<'_>,
        shell: bool,
        child: Option<String>,
        requests: u8,
    ) -> Result<Self> {
        let builtin = child.clone().filter(|name| {
            shell
                && matches!(
                    name.as_str(),
                    "explain" | "generate" | "optimize" | "architecture"
                )
        });
        ensure!(
            match builtin.as_deref() {
                Some("architecture") => provider == "mcp",
                _ =>
                    matches!(provider.as_str(), "echo" | "openai" | "codex")
                        || (builtin.as_deref() == Some("explain") && provider == "mcp"),
            },
            "unknown AI provider"
        );
        let child = if let (true, Workspace::Image(disk)) = (shell && builtin.is_none(), workspace)
        {
            let path = child.context("shell AI access requires --ai-command CHILD.wasm")?;
            let bytes = disk.get(crate::module_name(path.as_ref())?)?;
            Some((path, Sha256::digest(bytes).into()))
        } else {
            None
        };
        Ok(Self {
            provider,
            child,
            builtin,
            remaining: Arc::new(AtomicU8::new(requests)),
        })
    }

    pub(super) fn seconds(&self) -> u64 {
        30 + 95 * u64::from(self.remaining.load(Ordering::Relaxed))
    }

    fn reserve(&self) -> bool {
        self.remaining
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                left.checked_sub(1)
            })
            .is_ok()
    }

    // Only the fingerprint crosses into WATT. Never include a key, a
    // token or a user-controlled file in the transport identity.
    pub(super) fn identity(&self, verb: &str) -> Result<String> {
        ensure!(
            self.builtin.as_deref() == Some(verb),
            "use --ai-command {verb} for this request"
        );
        let model = std::env::var("WATT_MODEL").ok();
        let base = std::env::var("WATT_OPENAI_BASE_URL").ok();
        let api = std::env::var("WATT_OPENAI_API").ok();
        let settings = serde_json::json!([self.provider, model, base, api]);
        Ok(format!("{:x}", Sha256::digest(settings.to_string())))
    }

    fn check_port(port: &str) -> Result<()> {
        let approved = std::env::var("WATT_MCP_PORT").context("set WATT_MCP_PORT on the host")?;
        ensure!(
            approved.parse::<u16>().is_ok_and(|n| n != 0) && (port.is_empty() || port == approved),
            "MCP port must match WATT_MCP_PORT"
        );
        Ok(())
    }

    pub(super) fn architecture(&self, port: &str, selection: &serde_json::Value) -> Result<String> {
        ensure!(
            self.builtin.as_deref() == Some("architecture"),
            "use --ai-command architecture for this request"
        );
        Self::check_port(port)?;
        if selection.get("approve").is_some() {
            ensure!(self.reserve(), "AI request budget exhausted");
        }
        let bytes = request(&self.provider, &selection.to_string(), "architecture")?;
        Ok(String::from_utf8(bytes)?)
    }

    pub(super) fn explain(
        &self,
        port: &str,
        prompt: &str,
        selection: &serde_json::Value,
    ) -> Result<String> {
        ensure!(
            self.builtin.as_deref() == Some("explain"),
            "use --ai-command explain for this request"
        );
        let limit = super::explain_limit()? as usize;
        ensure!(
            prompt.len() <= limit,
            "WATT_EXPLAIN_BYTES: need {} bytes, allowed {limit} bytes",
            prompt.len()
        );
        let body;
        let input = if self.provider == "mcp" {
            Self::check_port(port)?;
            body = selection.to_string();
            &body
        } else {
            ensure!(port.is_empty(), "--mcp-port requires --allow-ai mcp");
            prompt
        };
        // Built-in explanations use host strings, not the guest ask buffer.
        let allowed = super::allowance("WATT_EXPLAIN_REPLY_BYTES", 32768)?;
        ensure!(
            allowed < (1 << 53),
            "WATT_EXPLAIN_REPLY_BYTES exceeds the exact JavaScript integer range"
        );
        ensure!(self.reserve(), "AI request budget exhausted");
        let reply = request(&self.provider, input, "explain")?;
        let received = reply.len() as u64;
        ensure!(
            received <= allowed,
            "WATT_EXPLAIN_REPLY_BYTES: received {received} bytes, allowed {allowed} bytes."
        );
        Ok(String::from_utf8(reply)?)
    }

    pub(super) fn preview(
        &self,
        prompt: &str,
        save: impl FnOnce() -> Result<()>,
    ) -> Result<Option<String>> {
        ensure!(prompt.len() <= MAX_INPUT, "authoring request too large");
        ensure!(self.reserve(), "AI request budget exhausted");
        if self.provider == "echo" {
            println!("{prompt}");
            return Ok(None);
        }
        // A failed or interrupted transport may have consumed the request.
        save()?;
        Ok(Some(self.send(prompt)?))
    }

    fn send(&self, input: &str) -> Result<String> {
        let reply = request(&self.provider, input, "explain")?;
        ensure!(reply.len() <= MAX_OUTPUT, "AI response too large");
        Ok(String::from_utf8(reply)?)
    }

    // Shell tools can replace files mid-session. Pin the original bytes and
    // share the call budget across launches, including unsuccessful calls.
    pub fn for_child(&self, path: &str, disk: &Disk) -> Option<Self> {
        let (name, digest) = self.child.as_ref()?;
        (name == path && Sha256::digest(disk.get(path).ok()?).as_slice() == digest)
            .then(|| self.clone())
    }
}

// TODO WATT-040 Exercise provider adapters with synthetic replies and require a separate host grant for each allowed request.
pub(super) fn generate(
    mut caller: Caller<'_, Command>,
    input: u32,
    length: u32,
    output: u32,
    capacity: u32,
) -> Result<i32> {
    let memory = caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .context("missing guest memory")?;
    let (bytes, state) = memory.data_and_store_mut(&mut caller);
    let grant = state.ai.as_ref().context("missing AI grant")?;
    let (length, capacity) = (length as usize, capacity as usize);
    let (input, output) = (input as usize, output as usize);
    // Check both ranges before any billable operation. No guest code can
    // execute during the call, so the two ranges may overlap.
    if !(1..=MAX_INPUT).contains(&length)
        || !(1..=MAX_OUTPUT).contains(&capacity)
        || length > bytes.len().saturating_sub(input)
        || capacity > bytes.len().saturating_sub(output)
    {
        return Ok(-1);
    }
    let Ok(prompt) = std::str::from_utf8(&bytes[input..input + length]) else {
        return Ok(-1);
    };
    if !grant.reserve() {
        return Ok(-3);
    }
    let Ok(reply) = request(&grant.provider, prompt, "explain") else {
        return Ok(-4);
    };
    if reply.len() > capacity {
        return Ok(-2);
    }
    bytes[output..output + reply.len()].copy_from_slice(&reply);
    Ok(reply.len() as i32)
}

fn request(provider: &str, prompt: &str, method: &str) -> Result<Vec<u8>> {
    // A preview should work on the same offline host as the compiler.
    // No interpreter process, settings or credentials are needed.
    if provider == "echo" {
        return Ok(prompt.as_bytes().to_vec());
    }
    // Use the bundled adapter, never a project script. Each provider
    // receives only its own settings via the private stdin pipe.
    let mut node = std::process::Command::new("node");
    node.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default());
    if provider == "codex" {
        for name in [
            "HOME",
            "CODEX_HOME",
            "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS",
        ] {
            if let Some(value) = std::env::var_os(name) {
                node.env(name, value);
            }
        }
    }
    let mut env = serde_json::Map::new();
    let mut names = vec!["WATT_MODEL", "WATT_AI_WIRE_BYTES", "WATT_AI_TIMEOUT_MS"];
    if provider == "mcp" {
        names = vec!["WATT_MCP_PORT", "WATT_MCP_TOKEN"];
    }
    if provider == "openai" {
        names.extend([
            "WATT_OPENAI_BASE_URL",
            "WATT_OPENAI_API",
            "WATT_AI_OUTPUT_TOKENS",
        ]);
        names.push(if std::env::var_os("WATT_OPENAI_BASE_URL").is_some() {
            "WATT_OPENAI_API_KEY"
        } else {
            "OPENAI_API_KEY"
        });
    }
    for name in names {
        if let Some(value) = std::env::var_os(name) {
            env.insert(
                name.into(),
                value
                    .into_string()
                    .ok()
                    .context("invalid AI setting")?
                    .into(),
            );
        }
    }
    let body = serde_json::json!({"provider":provider, "prompt":prompt, "env":env,"method":method});
    let mut child = node
        .arg("-e")
        .arg(if provider == "mcp" { MCP } else { ADAPTER })
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let sent = child
        .stdin
        .take()
        .context("AI input pipe")?
        .write_all(body.to_string().as_bytes());
    let result = child.wait_with_output()?;
    sent?;
    ensure!(
        result.status.success() && !result.stdout.is_empty(),
        "AI request failed"
    );
    Ok(result.stdout)
}
