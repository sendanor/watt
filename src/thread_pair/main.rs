#![forbid(unsafe_code)]

//! Operator-only explicit native pair. The parent owns a disposable child,
//! deadline, cancellation pipe and complete response; ordinary WATT remains
//! unaffected even when this opt-in feature is present.
#[cfg(all(target_os = "linux", watt_coverage))]
#[path = "../../tests/common/coverage_process.rs"]
mod coverage_process;
mod engine;

use anyhow::{bail, ensure, Context, Result};
use engine::Grants;
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{self, Child, Command, ExitCode, Stdio};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread;
use std::time::{Duration, Instant};

const CANCELLED: i32 = 125;
const TIMEOUT: i32 = 124;
const HELP: &str = "watt-thread-pair · Explicit supervised native shared-memory pair\n\nUsage: watt-thread-pair run FILE SHA256 FIRST SECOND [--trace] [--cancel-on-eof]\n\nThe operator pins a Wasm binary and chooses both () -> i32 exports.\nOnly one fixed memory32 import watt.memory is authorized; no other imports.\nThe native feature does not change ordinary watt or Studio.\nThe optional cancellation pipe ends the run when standard input closes.\nReturns both i32 results in entry order only after complete reaping.";

#[derive(Clone, Copy, Eq, PartialEq)]
struct FileIdentity {
    dev: u64,
    ino: u64,
    len: u64,
}

struct Input {
    path: PathBuf,
    hash: String,
    identity: FileIdentity,
    entries: [String; 2],
}

fn text(value: OsString) -> Result<String> {
    value
        .into_string()
        .map_err(|_| anyhow::anyhow!("expected UTF-8 argument"))
}

fn pin_hash(hash: &str) -> Result<()> {
    ensure!(
        hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')),
        "expected the pinned lowercase SHA-256"
    );
    Ok(())
}

#[cfg(target_os = "linux")]
fn regular_identity(info: &fs::Metadata) -> Result<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    ensure!(
        info.is_file() && info.len() > 0,
        "expected a regular Wasm binary"
    );
    Ok(FileIdentity {
        dev: info.dev(),
        ino: info.ino(),
        len: info.len(),
    })
}

// Pin a Linux inode without opening for I/O. O_PATH|O_NOFOLLOW does not
// block on FIFO or activate devices; fstat checks the actual descriptor.
// Hold the pin until after reopening that exact kernel file descriptor.
#[cfg(target_os = "linux")]
fn pinned_regular(path: &std::path::Path) -> Result<(File, FileIdentity)> {
    use std::os::unix::fs::OpenOptionsExt;
    const O_PATH: i32 = 0x20_0000;
    const O_NOFOLLOW: i32 = 0x2_0000;
    let pin = fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_PATH | O_NOFOLLOW)
        .open(path)?;
    let identity = file_identity(&pin)?;
    Ok((pin, identity))
}

#[cfg(not(target_os = "linux"))]
fn pinned_regular(_path: &std::path::Path) -> Result<(File, FileIdentity)> {
    bail!("native pair requires the verified Linux file identity path")
}

#[cfg(target_os = "linux")]
fn read_pinned(input: &Input) -> Result<Vec<u8>> {
    use std::os::fd::AsRawFd;
    let (pin, identity) = pinned_regular(&input.path)?;
    ensure!(identity == input.identity, "pinned module identity changed");
    File::open(format!("/proc/self/fd/{}", pin.as_raw_fd()))
        .map_err(anyhow::Error::from)
        .and_then(|mut file| read_verified(&mut file, input))
}

#[cfg(target_os = "linux")]
fn file_identity(file: &File) -> Result<FileIdentity> {
    file.metadata()
        .map_err(anyhow::Error::from)
        .and_then(|meta| regular_identity(&meta))
}

#[cfg(target_os = "linux")]
fn read_verified(file: &mut File, input: &Input) -> Result<Vec<u8>> {
    let identity = file_identity(file)?;
    ensure!(identity == input.identity, "pinned module identity changed");
    // Reserve only the reviewed length. A single additional byte detects
    // growth without reading an unbounded concurrently extended file.
    read_bounded(file, identity.len).and_then(|bytes| {
        file_identity(file).and_then(|final_id| {
            ensure!(final_id == identity, "pinned module identity changed");
            ensure!(
                bytes.len() as u64 == identity.len
                    && format!("{:x}", Sha256::digest(&bytes)) == input.hash,
                "pinned module changed"
            );
            Ok(bytes)
        })
    })
}

#[cfg(target_os = "linux")]
fn read_bounded(file: &mut File, length: u64) -> Result<Vec<u8>> {
    usize::try_from(length)
        .context("module exceeds host address space")
        .and_then(|size| {
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(size)?;
            length
                .checked_add(1)
                .context("module size overflow")
                .and_then(|limit| {
                    file.take(limit).read_to_end(&mut bytes)?;
                    Ok(bytes)
                })
        })
}

#[cfg(not(target_os = "linux"))]
fn read_pinned(_input: &Input) -> Result<Vec<u8>> {
    bail!("native pair requires the verified Linux file identity path")
}

// Linux process starttime plus PID identifies the actual child even if
// the kernel immediately reuses its PID after the supervisor reaps it.
#[cfg(target_os = "linux")]
fn process_start(pid: u32) -> Result<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    parse_start(&stat)
}

#[cfg(target_os = "linux")]
fn parse_start(stat: &str) -> Result<u64> {
    let (_, rest) = stat
        .rsplit_once(')')
        .context("invalid child process identity")?;
    rest.split_whitespace()
        .nth(19)
        .context("missing child starttime")?
        .parse()
        .context("invalid child starttime")
}

#[cfg(not(target_os = "linux"))]
fn process_start(_pid: u32) -> Result<u64> {
    bail!("native pair requires Linux process identity")
}

fn child(input: Input, trace: bool, grants: Grants) -> Result<()> {
    // The supervisor sends a launch byte and keeps control open. EOF or any
    // further byte means cancel, including parent death. The self watchdog
    // also exits while a guest is parked, independently of epoch/fuel.
    // Bound a withheld launch byte as well as an infinite guest wait.
    let deadline = Instant::now()
        .checked_add(grants.timeout)
        .context("native pair timeout exceeds host clock")?;
    thread::Builder::new()
        .spawn(move || {
            thread::sleep(deadline.saturating_duration_since(Instant::now()));
            process::exit(TIMEOUT);
        })
        .map_err(anyhow::Error::from)
        .and_then(|_watchdog| await_launch(input, trace, grants))
}

fn await_launch(input: Input, trace: bool, grants: Grants) -> Result<()> {
    let mut ticket = [0];
    if std::io::stdin().read_exact(&mut ticket).is_err() || ticket != [1] {
        process::exit(CANCELLED);
    }
    thread::Builder::new()
        .spawn(|| {
            let _ = std::io::stdin().read_exact(&mut [0]);
            process::exit(CANCELLED);
        })
        .map_err(anyhow::Error::from)
        .and_then(|_control| run_pair(input, trace, grants))
}

fn run_pair(input: Input, trace: bool, grants: Grants) -> Result<()> {
    let bytes = read_pinned(&input)?;
    let result = engine::run(
        &bytes,
        [&input.entries[0], &input.entries[1]],
        grants,
        trace,
    )?;
    write_pair(&mut std::io::stdout().lock(), result)
}

fn write_pair(out: &mut dyn Write, result: [i32; 2]) -> Result<()> {
    for value in result {
        out.write_all(&value.to_le_bytes())?;
    }
    out.flush().map_err(anyhow::Error::from)
}

struct Job(Child);
impl Drop for Job {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
impl Job {
    fn stop(&mut self) -> Result<()> {
        // A racing natural exit never changes a cancelled/expired result.
        let _ = self.0.kill();
        self.0.wait().context("reap native shared pair").map(drop)
    }
}

fn supervise(input: Input, trace: bool, cancel_on_eof: bool, end: Instant) -> Result<[i32; 2]> {
    let cancelled = Arc::new(AtomicBool::new(false));
    if cancel_on_eof {
        let flag = cancelled.clone();
        thread::Builder::new()
            .spawn(move || {
                // Any input or EOF is cancellation. Do not construct commands.
                let _ = std::io::stdin().read(&mut [0]);
                flag.store(true, Ordering::Release);
            })
            .map(drop)
    } else {
        Ok(())
    }
    .map_err(anyhow::Error::from)
    .and_then(|()| launch(input, trace, &cancelled, end))
}

fn launch(input: Input, trace: bool, cancelled: &AtomicBool, end: Instant) -> Result<[i32; 2]> {
    ensure!(
        Instant::now() < end,
        "native pair deadline exceeded before launch"
    );
    ensure!(
        !cancelled.load(Ordering::Acquire),
        "native pair cancelled before launch"
    );
    std::env::current_exe()
        .map_err(anyhow::Error::from)
        .and_then(|exe| worker_command(exe, &input, trace))
        .and_then(|mut command| start(&mut command, trace, cancelled, end))
}

fn worker_command(exe: PathBuf, input: &Input, trace: bool) -> Result<Command> {
    let mut command = Command::new(exe);
    command
        .arg("--worker")
        .arg(&input.path)
        .arg(&input.hash)
        .arg(input.identity.len.to_string())
        .arg(input.identity.dev.to_string())
        .arg(input.identity.ino.to_string())
        .args(&input.entries)
        .arg(if trace { "1" } else { "0" })
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    for name in engine::SETTINGS {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    #[cfg(all(target_os = "linux", watt_coverage))]
    return coverage_process::forward(&mut command).map(|()| command);
    #[cfg(not(all(target_os = "linux", watt_coverage)))]
    Ok(command)
}

fn start(
    command: &mut Command,
    trace: bool,
    cancelled: &AtomicBool,
    end: Instant,
) -> Result<[i32; 2]> {
    let mut job = Job(command.spawn()?);
    if trace {
        let pid = job.0.id();
        process_start(pid).map(|start| std::eprintln!("supervised child {pid} {start}"))
    } else {
        Ok(())
    }
    .and_then(|()| exchange(&mut job, cancelled, end))
}

fn exchange(job: &mut Job, cancelled: &AtomicBool, end: Instant) -> Result<[i32; 2]> {
    let mut control = job.0.stdin.take().context("missing control pipe")?;
    if cancelled.load(Ordering::Acquire) {
        return job
            .stop()
            .and(Err(anyhow::anyhow!("native pair cancelled before launch")));
    }
    control.write_all(&[1])?;
    // Keep the write end alive until the direct child has exited and reaped.
    loop {
        if cancelled.load(Ordering::Acquire) {
            return job
                .stop()
                .and(Err(anyhow::anyhow!("native pair cancelled")));
        }
        if Instant::now() >= end {
            return job
                .stop()
                .and(Err(anyhow::anyhow!("native pair deadline exceeded")));
        }
        if let Some(status) = job.0.try_wait().transpose() {
            return status
                .map_err(anyhow::Error::from)
                .and_then(|status| check_exit(status, cancelled, end))
                .and_then(|()| {
                    drop(control);
                    let stdout = job.0.stdout.take().context("missing result pipe")?;
                    response(stdout, cancelled, end)
                });
        }
        thread::sleep(Duration::from_millis(2));
    }
}

fn check_exit(status: process::ExitStatus, cancelled: &AtomicBool, end: Instant) -> Result<()> {
    ensure!(Instant::now() < end, "late native pair response");
    ensure!(!cancelled.load(Ordering::Acquire), "native pair cancelled");
    match status.code() {
        Some(TIMEOUT) => bail!("native pair deadline exceeded"),
        Some(CANCELLED) => bail!("native pair cancelled"),
        _ => ensure!(status.success(), "native pair failed"),
    }
    Ok(())
}

fn response(reader: impl Read, cancelled: &AtomicBool, end: Instant) -> Result<[i32; 2]> {
    // The child has exited and been reaped. It cannot spawn guest processes;
    // all output is a fixed pair of scalars, never an arbitrary guest stream.
    let mut bytes = Vec::new();
    reader.take(9).read_to_end(&mut bytes)?;
    let [a, b, c, d, e, f, g, h] = bytes.as_slice() else {
        bail!("invalid native pair response");
    };
    ensure!(
        Instant::now() < end && !cancelled.load(Ordering::Acquire),
        "native pair response no longer authorized"
    );
    Ok([
        i32::from_le_bytes([*a, *b, *c, *d]),
        i32::from_le_bytes([*e, *f, *g, *h]),
    ])
}

fn parse_input(path: PathBuf, hash: String, entries: [String; 2]) -> Result<Input> {
    pin_hash(&hash)?;
    ensure!(
        entries
            .iter()
            .all(|s| !s.is_empty() && !s.chars().any(char::is_control)),
        "expected nonempty entry names"
    );
    let path = if path.is_absolute() {
        Ok(path)
    } else {
        std::env::current_dir().map(|directory| directory.join(path))
    };
    path.map_err(anyhow::Error::from).and_then(|path| {
        let (_pin, identity) = pinned_regular(&path)?;
        Ok(Input {
            path,
            hash,
            identity,
            entries,
        })
    })
}

fn execute(args: &[OsString]) -> Result<()> {
    if args.is_empty() || args.len() == 1 && (args[0] == "--help" || args[0] == "help") {
        std::println!("{HELP}");
        return Ok(());
    }
    if args.len() == 1 && args[0] == "--version" {
        std::println!(
            "watt-thread-pair {} Wasmtime 48.0.12",
            env!("CARGO_PKG_VERSION")
        );
        return Ok(());
    }
    let grants = Grants::read()?;
    execute_granted(args, grants)
}

fn execute_granted(args: &[OsString], grants: Grants) -> Result<()> {
    if args.len() == 9 && args[0] == "--worker" {
        let input = Input {
            path: PathBuf::from(&args[1]),
            hash: text(args[2].clone())?,
            identity: FileIdentity {
                len: text(args[3].clone())?.parse()?,
                dev: text(args[4].clone())?.parse()?,
                ino: text(args[5].clone())?.parse()?,
            },
            entries: [text(args[6].clone())?, text(args[7].clone())?],
        };
        pin_hash(&input.hash)?;
        ensure!(
            input.path.is_absolute()
                && input.identity.len > 0
                && input
                    .entries
                    .iter()
                    .all(|s| !s.is_empty() && !s.chars().any(char::is_control))
                && (args[8] == "0" || args[8] == "1"),
            "invalid child frame"
        );
        return child(input, args[8] == "1", grants);
    }
    ensure!(args.len() >= 5 && args[0] == "run", "{HELP}");
    let end = Instant::now()
        .checked_add(grants.timeout)
        .context("native pair timeout exceeds host clock")?;
    let (mut trace, mut cancel) = (false, false);
    for arg in &args[5..] {
        match arg.to_str() {
            Some("--trace") if !trace => trace = true,
            Some("--cancel-on-eof") if !cancel => cancel = true,
            _ => bail!("unknown or repeated native pair option"),
        }
    }
    let input = parse_input(
        PathBuf::from(&args[1]),
        text(args[2].clone())?,
        [text(args[3].clone())?, text(args[4].clone())?],
    )?;
    let result = supervise(input, trace, cancel, end)?;
    std::println!("{} {}", result[0], result[1]);
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match execute(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // Reject/trap details are bounded host diagnostics. No guest
            // stream, raw credential or uncontrolled control character.
            let text: String = format!("{error:#}")
                .chars()
                .take(600)
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            std::eprintln!("error: {text}");
            ExitCode::from(2)
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "../../tests/unit/thread_pair.rs"]
mod tests;
