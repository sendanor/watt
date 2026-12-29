//! One local recipe on a sealed input tree. The caller owns the private
//! directory until both the WATT process and its output readers have stopped.
use super::{Identity, Recipe};
use anyhow::{ensure, Context, Result};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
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

/// Numeric operator settings for the sealed build and test recipes. Omitted
/// keys keep the pinned CLI's defaults and compiler-to-command fallbacks.
/// Only this reader can construct the map. A request cannot supply keys.
#[derive(Clone, Debug, serde::Serialize)]
pub struct HostLimits(BTreeMap<&'static str, u64>);

impl HostLimits {
    pub(super) fn read() -> Result<Self> {
        let mut settings = BTreeMap::new();
        for key in [
            "WATT_MEMORY_BYTES",
            "WATT_TABLE_ELEMENTS",
            "WATT_TEST_CASES",
            "WATT_TEST_FUEL",
            "WATT_RUN_FUEL",
            "WATT_COMMAND_FUEL",
            "WATT_COMMAND_TIMEOUT_MS",
            "WATT_COMPILER_FUEL",
            "WATT_COMPILER_TIMEOUT_MS",
            "WATT_DISK_FILES",
            "WATT_DISK_DIRECTORIES",
            "WATT_DISK_FILE_BYTES",
            "WATT_DISK_BYTES",
        ] {
            // The CLI rejects explicit zero. A zero default therefore
            // distinguishes absence without a second environment read.
            let value = crate::host::allowance(key, 0)?;
            if value != 0 {
                settings.insert(key, value);
            }
        }
        Ok(Self(settings))
    }
}

// Charge both pipes as they drain, then the artifact against the same
// allowance. A limit violation never returns a truncated success.
const PIPE_GRACE: Duration = Duration::from_millis(250);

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

    // Output pipes may remain open in a descendant after the direct child
    // exits. Bound drain time; do not mistake a closed reader for observed
    // EOF. A cancelled/over-budget job still drains into a discard buffer so
    // ordinary cancellation can prove EOF without retaining extra output.
    fn collect_pipe(
        &self,
        mut source: File,
        child_done: &AtomicBool,
        eof: &AtomicBool,
    ) -> Result<Vec<u8>> {
        let hard = self
            .deadline
            .checked_add(PIPE_GRACE)
            .unwrap_or(self.deadline);
        let mut after_exit = None;
        let mut failure = None;
        let mut bytes = Vec::new();
        let mut chunk = [0; 8192];
        loop {
            let now = Instant::now();
            if child_done.load(Ordering::Acquire) && after_exit.is_none() {
                after_exit = now.checked_add(PIPE_GRACE);
            }
            ensure!(
                now < hard && after_exit.is_none_or(|end| now < end),
                "WATT output pipe did not close; process-tree completion unconfirmed"
            );
            match source.read(&mut chunk) {
                Ok(0) => {
                    eof.store(true, Ordering::Release);
                    return failure.map_or(Ok(bytes), Err);
                }
                Ok(n) => {
                    if failure.is_none() {
                        self.used.fetch_add(n as u64, Ordering::Relaxed);
                        match self
                            .check()
                            .and_then(|_| bytes.try_reserve(n).map_err(anyhow::Error::from))
                        {
                            Ok(()) => bytes.extend_from_slice(&chunk[..n]),
                            Err(error) => failure = Some(error),
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error.into()),
            }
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

// Reopen only our own read end with O_NONBLOCK. The writer has a distinct
// open description and retains blocking semantics. Never read a substituted
// descriptor or a pathname supplied by a project.
fn nonblocking_pipe(source: io::PipeReader) -> Result<File> {
    let path = format!("/proc/self/fd/{}", source.as_raw_fd());
    let before = std::fs::metadata(&path)?;
    const O_NONBLOCK: i32 = 0x800;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK)
        .open(&path)?;
    let after = file.metadata()?;
    ensure!(
        before.file_type().is_fifo()
            && after.file_type().is_fifo()
            && (before.dev(), before.ino()) == (after.dev(), after.ino()),
        "WATT output pipe identity changed"
    );
    Ok(file)
}

pub(super) fn run(
    watt: &Path,
    private_dir: &Path,
    identity: &Identity,
    deadline: Instant,
    cancelled: &AtomicBool,
    profiles: Option<&Path>,
    child_safe: &mut bool,
) -> Result<Execution> {
    let recipe = identity.recipe;
    let limits = Limits {
        used: AtomicU64::new(0),
        limit: identity.limits.output_bytes,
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
        .env(
            "LLVM_PROFILE_FILE",
            profiles
                .map(|root| root.join("worker-%p.profraw"))
                .unwrap_or_else(|| "../worker-%p.profraw".into()),
        )
        .stdin(Stdio::null())
        .arg(match recipe {
            Recipe::Build => "build",
            Recipe::Test => "test",
        })
        // The snapshot already checked this relative path. Prefixing it
        // keeps a leading dash in a file name out of the CLI option parser.
        .arg(format!("./{}", identity.entry))
        .args(["--root", ".", "--no-cache"]);
    // Use the receipt's snapshot, even if the host environment has changed.
    for (&key, value) in &identity.host_limits.0 {
        command.env(key, value.to_string());
    }
    if matches!(recipe, Recipe::Build) {
        command.args(["-o", "../result.wasm"]);
    }

    let reserved = profiles.is_some();
    let mut reaped = false;
    let done = AtomicBool::new(false);
    let stdout_eof = AtomicBool::new(false);
    let stderr_eof = AtomicBool::new(false);
    let completed = thread::scope(|scope| -> Result<_> {
        // Set up both readers before spawning the child. Failure to create
        // either thread then closes the pipes without leaving a live job.
        let (out, to_out) = io::pipe()?;
        let (err, to_err) = io::pipe()?;
        let stdout = thread::Builder::new().spawn_scoped(scope, || {
            if reserved {
                limits.collect_pipe(nonblocking_pipe(out)?, &done, &stdout_eof)
            } else {
                limits.collect(out)
            }
        })?;
        let stderr = thread::Builder::new().spawn_scoped(scope, || {
            if reserved {
                limits.collect_pipe(nonblocking_pipe(err)?, &done, &stderr_eof)
            } else {
                limits.collect(err)
            }
        })?;
        limits.check()?;
        *child_safe = false;
        let mut child = match command.stdout(to_out).stderr(to_err).spawn() {
            Ok(child) => child,
            Err(error) => {
                *child_safe = true;
                return Err(error).context("start WATT job");
            }
        };
        drop(command); // Release the parent's write ends before waiting for EOF.

        // These two fixed recipes run entirely inside the WATT child.
        // On every error, including polling failures, reap it before joining.
        let watched = limits.monitor(&mut child);
        if watched.is_err() {
            // The child may have exited since the last poll. Always wait,
            // even if the request to terminate it lost that race.
            let _ = child.kill();
        }
        let status = child.wait().context("reap WATT job");
        reaped = status.is_ok();
        done.store(true, Ordering::Release);
        let stdout = stdout.join().ok().context("WATT stdout reader panicked")?;
        let stderr = stderr.join().ok().context("WATT stderr reader panicked")?;
        let status = status?;
        ensure!(
            !reserved || (stdout_eof.load(Ordering::Acquire) && stderr_eof.load(Ordering::Acquire)),
            "WATT output pipe did not close; process-tree completion unconfirmed"
        );
        watched?;
        let stdout = stdout?;
        let stderr = stderr?;
        let code = status
            .code()
            .context("WATT job terminated without an exit code")?;
        Ok((code, stdout, stderr))
    });
    // thread::scope has stopped all output readers, including on an error.
    // A panic or failed wait leaves proof false; no reservation can retire.
    if reaped
        && (profiles.is_none()
            || (stdout_eof.load(Ordering::Acquire) && stderr_eof.load(Ordering::Acquire)))
    {
        // This is direct-child/pipe evidence, NOT proof against a process
        // escaping and closing its pipes. Production requires the separate
        // trusted supervisor containment contract.
        *child_safe = true;
    }
    let (status, stdout, stderr) = completed?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inherited_writer_cannot_turn_a_drain_deadline_into_reap_evidence() -> Result<()> {
        let cancelled = AtomicBool::new(false);
        let done = AtomicBool::new(true);
        let eof = AtomicBool::new(false);
        let limits = Limits {
            used: AtomicU64::new(0),
            limit: 32,
            deadline: Instant::now() + Duration::from_secs(2),
            cancelled: &cancelled,
        };
        let (reader, writer) = io::pipe()?;
        // Simulate an inherited descriptor which survives the direct child.
        // The owned writer is held until the bounded drain returns.
        let started = Instant::now();
        let result = limits.collect_pipe(nonblocking_pipe(reader)?, &done, &eof);
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("completion unconfirmed"));
        assert!(!eof.load(Ordering::Acquire));
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(writer);
        // A genuine EOF is distinct even during a cancelled operation.
        cancelled.store(true, Ordering::Release);
        let (reader, writer) = io::pipe()?;
        drop(writer);
        assert!(limits
            .collect_pipe(nonblocking_pipe(reader)?, &done, &eof)?
            .is_empty());
        assert!(eof.load(Ordering::Acquire));
        Ok(())
    }

    #[test]
    fn owned_child_keeps_pipe_open_until_explicitly_reaped() -> Result<()> {
        let cancelled = AtomicBool::new(false);
        let done = AtomicBool::new(true);
        let eof = AtomicBool::new(false);
        let limits = Limits {
            used: AtomicU64::new(0),
            limit: 32,
            deadline: Instant::now() + Duration::from_secs(2),
            cancelled: &cancelled,
        };
        let (reader, writer) = io::pipe()?;
        // A real, test-owned pipe writer waits for the owner's stdin EOF.
        // No arbitrary PID signal, detached process, or timing-only barrier.
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "IFS= read -r line || :"])
            .stdin(Stdio::piped())
            .stdout(writer)
            .stderr(Stdio::null());
        let mut child = command.spawn()?;
        drop(command);
        let outcome = (|| -> Result<()> {
            let error = limits
                .collect_pipe(nonblocking_pipe(reader)?, &done, &eof)
                .unwrap_err();
            assert!(error.to_string().contains("completion unconfirmed"));
            assert!(!eof.load(Ordering::Acquire));
            assert!(child.try_wait()?.is_none());
            Ok(())
        })();
        // Always release the owned rendezvous and reap only this Child.
        drop(child.stdin.take());
        let end = Instant::now() + Duration::from_secs(2);
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= end {
                let _ = child.kill();
                child.wait()?;
                anyhow::bail!("owned fixture did not stop after stdin EOF");
            }
            thread::sleep(Duration::from_millis(5));
        };
        assert!(status.success());
        outcome
    }
}
