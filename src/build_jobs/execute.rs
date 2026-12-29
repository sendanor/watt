//! One local recipe on a sealed input tree. The caller owns the private
//! directory until both the WATT process and its output readers have stopped.
use super::Recipe;
use anyhow::{ensure, Context, Result};
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug)]
pub(super) struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("WATT job cancelled")
    }
}

impl std::error::Error for Cancelled {}

#[derive(Debug)]
pub(super) struct Execution {
    pub(super) status: i32,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
    pub(super) wasm: Option<Vec<u8>>,
}

// Charge both pipes as they drain, then the artifact against the same
// allowance. A limit violation never returns a truncated success.
struct Limits<'a> {
    used: AtomicU64,
    limit: u64,
    deadline: Instant,
    cancelled: &'a AtomicBool,
}

impl Limits<'_> {
    fn check(&self) -> Result<()> {
        ensure!(!self.cancelled.load(Ordering::Acquire), Cancelled);
        ensure!(Instant::now() < self.deadline, "WATT job timed out");
        ensure!(
            self.used.load(Ordering::Relaxed) <= self.limit,
            "WATT job output exceeds {} bytes",
            self.limit
        );
        Ok(())
    }

    fn monitor(&self, child: &mut Child) -> Result<()> {
        loop {
            self.check()?;
            if child.try_wait()?.is_some() {
                return Ok(());
            }
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            thread::sleep(Duration::from_millis(10).min(remaining));
        }
    }

    fn collect(&self, mut source: impl Read) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        let mut chunk = [0; 8192];
        loop {
            let n = source.read(&mut chunk)?;
            if n == 0 {
                return Ok(bytes);
            }
            self.used.fetch_add(n as u64, Ordering::Relaxed);
            self.check()?;
            bytes.try_reserve(n)?;
            bytes.extend_from_slice(&chunk[..n]);
        }
    }
}

pub(super) fn run(
    watt: &Path,
    private_dir: &Path,
    entry: &str,
    recipe: Recipe,
    max_output: u64,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> Result<Execution> {
    let limits = Limits {
        used: AtomicU64::new(0),
        limit: max_output,
        deadline,
        cancelled,
    };
    limits.check()?;
    ensure!(
        watt.is_absolute(),
        "expected an absolute WATT executable path"
    );
    let work = private_dir
        .canonicalize()
        .context("resolve private WATT job directory")?;

    let mut command = Command::new(watt);
    command
        .current_dir(work.join("input"))
        .env_clear()
        .env("RAYON_NUM_THREADS", "1")
        .env("TMPDIR", &work)
        // Even an instrumented CLI must keep its private profile outside
        // the sealed sources and separate from any parent acceptance run.
        .env("LLVM_PROFILE_FILE", "../worker-%p.profraw")
        .stdin(Stdio::null())
        .arg(match recipe {
            Recipe::Build => "build",
            Recipe::Test => "test",
        })
        // The snapshot already checked this relative path. Prefixing it
        // keeps a leading dash in a file name out of the CLI option parser.
        .arg(format!("./{entry}"))
        .args(["--root", ".", "--no-cache"]);
    // Only the operator can set the existing numeric resource limits.
    // In particular no home, credentials, grant flags or caches are inherited.
    for key in [
        "WATT_MEMORY_BYTES",
        "WATT_TABLE_ELEMENTS",
        "WATT_TEST_FUEL",
        "WATT_RUN_FUEL",
        "WATT_COMMAND_FUEL",
        "WATT_COMPILER_FUEL",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    if matches!(recipe, Recipe::Build) {
        command.args(["-o", "../result.wasm"]);
    }

    let (status, stdout, stderr) = thread::scope(|scope| -> Result<_> {
        // Set up both readers before spawning the child. Failure to create
        // either thread then closes the pipes without leaving a live job.
        let (out, to_out) = io::pipe()?;
        let (err, to_err) = io::pipe()?;
        let stdout = thread::Builder::new().spawn_scoped(scope, || limits.collect(out))?;
        let stderr = thread::Builder::new().spawn_scoped(scope, || limits.collect(err))?;
        limits.check()?;
        let mut child = command
            .stdout(to_out)
            .stderr(to_err)
            .spawn()
            .context("start WATT job")?;
        drop(command); // Release the parent's write ends before waiting for EOF.

        // These two fixed recipes run entirely inside the WATT child.
        // On every error, including polling failures, reap it before joining.
        let watched = limits.monitor(&mut child);
        if watched.is_err() {
            // The child may have exited since the last poll. Always wait,
            // even if the request to terminate it lost that race.
            let _ = child.kill();
        }
        let status = child.wait().context("reap WATT job")?;
        watched?;
        let stdout = stdout
            .join()
            .ok()
            .context("WATT stdout reader panicked")??;
        let stderr = stderr
            .join()
            .ok()
            .context("WATT stderr reader panicked")??;
        let code = status
            .code()
            .context("WATT job terminated without an exit code")?;
        Ok((code, stdout, stderr))
    })?;
    // Report a failed wait before checking for late cancellation or timeout.
    limits.check()?;
    let wasm = if status == 0 && matches!(recipe, Recipe::Build) {
        let file = File::open(work.join("result.wasm")).context("open WATT build output")?;
        Some(limits.collect(file)?)
    } else {
        None
    };
    limits.check()?;
    Ok(Execution {
        status,
        stdout,
        stderr,
        wasm,
    })
}
