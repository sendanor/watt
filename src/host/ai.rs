//! One explicit, text-only capability. Guests cannot choose the provider,
//! read credentials, set headers, select tools or speak the host protocol.
use super::{Command, Disk, Workspace};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::process::Stdio;
use std::sync::{
    atomic::{AtomicBool, Ordering},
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

#[derive(Clone)]
pub(super) struct Grant {
    provider: String,
    child: Option<(String, [u8; 32])>,
    spent: Arc<AtomicBool>,
}

impl Grant {
    pub fn new(
        provider: String,
        workspace: &Workspace<'_>,
        shell: bool,
        child: Option<String>,
    ) -> Result<Self> {
        ensure!(
            matches!(provider.as_str(), "echo" | "openai" | "codex"),
            "unknown AI provider"
        );
        let child = if let (true, Workspace::Image(disk)) = (shell, workspace) {
            let path = child.context("shell AI access requires --ai-command CHILD.wasm")?;
            let bytes = disk.get(crate::module_name(path.as_ref())?)?;
            Some((path, Sha256::digest(bytes).into()))
        } else {
            None
        };
        Ok(Self {
            provider,
            child,
            spent: Arc::default(),
        })
    }

    // Shell tools can replace files mid-session. Pin the original bytes and
    // share the call budget across launches, including unsuccessful calls.
    pub fn for_child(&self, path: &str, disk: &Disk) -> Option<Self> {
        let (name, digest) = self.child.as_ref()?;
        (name == path && Sha256::digest(disk.get(path).ok()?).as_slice() == digest)
            .then(|| self.clone())
    }
}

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
    if grant.spent.swap(true, Ordering::Relaxed) {
        return Ok(-3);
    }
    let Ok(reply) = request(&grant.provider, prompt) else {
        return Ok(-4);
    };
    if reply.len() > capacity {
        return Ok(-2);
    }
    bytes[output..output + reply.len()].copy_from_slice(&reply);
    Ok(reply.len() as i32)
}

fn request(provider: &str, prompt: &str) -> Result<Vec<u8>> {
    // Use the bundled adapter, never a project script. Only the OpenAI
    // backend receives a key, via the private stdin pipe, never argv.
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
    let mut names = vec!["WATT_MODEL"];
    if provider == "openai" {
        names.extend(["WATT_OPENAI_BASE_URL", "WATT_OPENAI_API"]);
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
    let body = serde_json::json!({"provider":provider, "prompt":prompt, "env":env});
    let mut child = node
        .arg("-e")
        .arg(ADAPTER)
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
