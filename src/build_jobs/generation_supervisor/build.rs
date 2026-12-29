//! Single-use, controller-to-gate protocol for a sealed source build.
//! Neither endpoint accepts a client, executable, argv or free-form environment.
//! The operator independently pins the compiler at each end. Captured bytes
//! are provisional until the exact generation retires and the product store
//! verifies and seals them.
use super::*;
use serde::{Deserialize, Serialize};
use std::net::Shutdown;
use std::sync::atomic::{AtomicBool, Ordering};

/// Host-only capture of an already authorized immutable source snapshot.
pub struct BuildCapture<'a> {
    pub worker: &'a Tool,
    pub entry: &'a Path,
    pub work: &'a Path,
    pub profiles: &'a Path,
    pub output_limit: u64,
    pub deadline: Instant,
    pub host_limits: &'a BTreeMap<&'static str, u64>,
}

/// Produced only on a complete receipt from the identified gate. The host
/// must compare identity with Retired before publishing any payload.
pub struct Captured {
    identity: LeafIdentity,
    pub child_pid: u32,
    pub exit_code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub module: Option<Vec<u8>>,
}
impl Captured {
    pub fn identity(&self) -> &LeafIdentity {
        &self.identity
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    leaf: LeafIdentity,
    compiler: [u8; 32],
    entry: String,
    work: PathBuf,
    profiles: PathBuf,
    work_id: Id,
    profile_id: Id,
    output_limit: u64,
    host_limits: BTreeMap<String, u64>,
}

fn validate_entry(entry: &str) -> Result<()> {
    require(
        entry.split('/').all(|c| !matches!(c, "" | "." | ".."))
            && !entry.chars().any(char::is_control)
            && (entry.ends_with(".watt") || entry.ends_with(".wat")),
        "expected relative WATT build source",
    )
}

impl Request {
    fn check(&self) -> Result<()> {
        validate_entry(&self.entry)?;
        require(
            self.host_limits.iter().all(|(key, value)| {
                *value > 0
                    && matches!(
                        key.as_str(),
                        "WATT_MEMORY_BYTES"
                            | "WATT_TABLE_ELEMENTS"
                            | "WATT_TEST_CASES"
                            | "WATT_TEST_FUEL"
                            | "WATT_RUN_FUEL"
                            | "WATT_COMMAND_FUEL"
                            | "WATT_COMMAND_TIMEOUT_MS"
                            | "WATT_COMPILER_FUEL"
                            | "WATT_COMPILER_TIMEOUT_MS"
                            | "WATT_DISK_FILES"
                            | "WATT_DISK_DIRECTORIES"
                            | "WATT_DISK_FILE_BYTES"
                            | "WATT_DISK_BYTES"
                    )
            }),
            "invalid build host allowance",
        )?;
        require(
            self.output_limit > 0
                && self.work_id != self.profile_id
                && !self.work.starts_with(&self.profiles)
                && !self.profiles.starts_with(&self.work)
                && checked_private_root(&self.work)? == self.work_id
                && checked_private_root(&self.profiles)? == self.profile_id,
            "build roots or grant differ",
        )?;
        let mount = fd_mount_id(&pin_path(&self.work)?)?;
        let entry = pin_path(&self.work.join("input").join(&self.entry))?;
        require(
            entry.metadata()?.is_file()
                && fd_mount_id(&entry)? == mount
                && fd_mount_id(&pin_path(&self.profiles)?)? == mount,
            "invalid build entry or profile mount",
        )?;
        require(
            fs::read_dir(&self.profiles)?.next().is_none(),
            "unexpected producer in uninstrumented build",
        )
    }
    fn check_start(&self) -> Result<()> {
        self.check()?;
        match fs::symlink_metadata(self.work.join("result.wasm")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            _ => Err(invalid("unexpected previous build result")),
        }
    }
}

fn seal(request: &[u8]) -> [u8; 32] {
    Sha256::new_with_prefix(b"watt-gated-build-v1\0")
        .chain_update(request)
        .finalize()
        .into()
}

// A single canonical header followed by three exact byte strings. The
// request digest binds the durable ticket, invocation, worker pin and limits.
// No response field can authorize a different command or an admission release.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    request: [u8; 32],
    child_pid: u32,
    exit_code: i32,
    streams: [u64; 3],
    hashes: [[u8; 32]; 3],
}

fn send(channel: &mut UnixStream, request: &[u8], output: Captured) -> Result<()> {
    let streams = [
        output.stdout,
        output.stderr,
        output.module.unwrap_or_default(),
    ];
    let header = Header {
        request: seal(request),
        child_pid: output.child_pid,
        exit_code: output.exit_code,
        streams: streams.each_ref().map(|b| b.len() as u64),
        hashes: streams.each_ref().map(|b| Sha256::digest(b).into()),
    };
    let bytes = serde_json::to_vec(&header)?;
    require(
        bytes.len() as u64 <= CONTROL_OUTPUT,
        "build receipt too large",
    )?;
    channel.write_all(&(bytes.len() as u32).to_le_bytes())?;
    channel.write_all(&bytes)?;
    for bytes in streams {
        channel.write_all(&bytes)?;
    }
    channel.shutdown(Shutdown::Write)
}

type Check<'a> = &'a dyn Fn() -> Result<()>;

const PAUSE: Duration = Duration::from_millis(5);
fn transfer(mut operation: impl FnMut() -> Result<usize>, check: Check<'_>) -> Result<usize> {
    loop {
        check()?;
        match operation() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(PAUSE),
            result => return result,
        }
    }
}

fn exact(channel: &mut UnixStream, mut length: u64, check: Check<'_>) -> Result<Vec<u8>> {
    let mut result = Vec::new();
    let mut chunk = [0; 8192];
    while length != 0 {
        let n = length.min(chunk.len() as u64) as usize;
        let size = transfer(|| channel.read(&mut chunk[..n]), check)?;
        require(size != 0, "truncated build receipt")?;
        result.extend_from_slice(&chunk[..size]);
        length -= size as u64;
    }
    Ok(result)
}
fn receive(
    channel: &mut UnixStream,
    request: &[u8],
    expected: &Request,
    check: Check<'_>,
) -> Result<Captured> {
    let length = u32::from_le_bytes(
        exact(channel, 4, check)?
            .try_into()
            .map_err(|_| invalid("missing receipt size"))?,
    );
    require(
        u64::from(length) <= CONTROL_OUTPUT,
        "build receipt header exceeds allowance",
    )?;
    let raw = exact(channel, length.into(), check)?;
    let header: Header = serde_json::from_slice(&raw)?;
    require(
        serde_json::to_vec(&header)? == raw,
        "noncanonical build receipt",
    )?;
    require(
        header.request == seal(request)
            && header.child_pid > 0
            && (0..=255).contains(&header.exit_code)
            && (header.exit_code == 0) == (header.streams[2] > 0),
        "wrong request, exit or result in build receipt",
    )?;
    let mut remaining = expected.output_limit;
    let mut streams = [Vec::new(), Vec::new(), Vec::new()];
    for ((bytes, length), digest) in streams.iter_mut().zip(header.streams).zip(header.hashes) {
        remaining = remaining
            .checked_sub(length)
            .ok_or_else(|| invalid("build streams exceed output grant"))?;
        *bytes = exact(channel, length, check)?;
        require(
            <[u8; 32]>::from(Sha256::digest(bytes.as_slice())) == digest,
            "build stream digest differs",
        )?;
    }
    require(
        transfer(|| channel.read(&mut [0]), check)? == 0,
        "trailing build receipt data",
    )?;
    let [stdout, stderr, wasm] = streams;
    Ok(Captured {
        identity: expected.leaf.clone(),
        child_pid: header.child_pid,
        exit_code: header.exit_code,
        stdout,
        stderr,
        module: (!wasm.is_empty()).then_some(wasm),
    })
}

impl BuildCapture<'_> {
    /// Caller retains the Active handle even on error. Retire only that
    /// handle through the supervisor and keep uncertain work unresolved.
    pub fn capture(&self, active: &mut Active, cancelled: &AtomicBool) -> Result<Captured> {
        let check = || {
            require(!cancelled.load(Ordering::Acquire), "gated build cancelled")?;
            require(
                Instant::now() < self.deadline,
                "gated build deadline exceeded",
            )
        };
        check()?;
        let request = Request {
            leaf: active.identity().clone(),
            compiler: self.worker.digest(),
            entry: self
                .entry
                .to_str()
                .ok_or_else(|| invalid("invalid build entry"))?
                .to_owned(),
            work: self.work.into(),
            profiles: self.profiles.into(),
            work_id: checked_private_root(self.work)?,
            profile_id: checked_private_root(self.profiles)?,
            output_limit: self.output_limit,
            host_limits: self
                .host_limits
                .iter()
                .map(|(&k, &v)| (k.to_owned(), v))
                .collect(),
        };
        request.check_start()?;
        self.worker.check_with(check)?;
        let bytes = serde_json::to_vec(&request)?;
        require(
            bytes.len() as u64 <= CONTROL_OUTPUT,
            "build dispatch exceeds allowance",
        )?;
        let channel = active.channel();
        channel.set_nonblocking(true)?;
        let mut rest = &bytes[..];
        while !rest.is_empty() {
            let size = transfer(|| channel.write(rest), &check)?;
            require(size != 0, "build gate closed during dispatch")?;
            rest = &rest[size..];
        }
        channel.shutdown(Shutdown::Write)?;
        let output = receive(channel, &bytes, &request, &check)?;
        self.worker.check_with(check)?;
        request.check()?;
        check()?;
        Ok(output)
    }
}

fn append(buffer: &mut Vec<u8>, bytes: &[u8], remaining: &mut u64) -> Result<()> {
    *remaining = remaining
        .checked_sub(bytes.len() as u64)
        .ok_or_else(|| invalid("build exceeded output grant"))?;
    buffer.extend_from_slice(bytes);
    Ok(())
}
fn drain(pipe: &mut impl Read, bytes: &mut Vec<u8>, remaining: &mut u64) -> Result<bool> {
    let mut buffer = [0; 8192];
    match pipe.read(&mut buffer) {
        Ok(0) => Ok(true),
        Ok(n) => {
            append(bytes, &buffer[..n], remaining)?;
            Ok(false)
        }
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) =>
        {
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// A receipt requires the actual wait and independent EOF on each pipe.
/// A direct child exit alone does not close inherited descriptors.
fn collect(
    child: &mut Child,
    remaining: &mut u64,
    check: Check<'_>,
) -> Result<(i32, Vec<u8>, Vec<u8>)> {
    let mut out = child
        .stdout
        .take()
        .ok_or_else(|| invalid("missing gated stdout"))?;
    let mut err = child
        .stderr
        .take()
        .ok_or_else(|| invalid("missing gated stderr"))?;
    use rustix::fs::{fcntl_getfl, fcntl_setfl, OFlags};
    fcntl_setfl(&out, fcntl_getfl(&out)? | OFlags::NONBLOCK)?;
    fcntl_setfl(&err, fcntl_getfl(&err)? | OFlags::NONBLOCK)?;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let (mut out_closed, mut err_closed) = (false, false);
    let mut status = None;
    loop {
        check()?;
        let before = *remaining;
        if !out_closed {
            out_closed = drain(&mut out, &mut stdout, remaining)?;
        }
        if !err_closed {
            err_closed = drain(&mut err, &mut stderr, remaining)?;
        }
        if status.is_none() {
            status = child.try_wait()?;
        }
        if let Some(exit) = status {
            if out_closed && err_closed {
                let code = exit
                    .code()
                    .ok_or_else(|| invalid("gated build exited by signal"))?;
                return Ok((code, stdout, stderr));
            }
        }
        if *remaining == before {
            std::thread::sleep(PAUSE);
        }
    }
}

fn run(request: &Request, worker: &Tool, check: Check<'_>) -> Result<Captured> {
    require(
        worker.digest() == request.compiler
            && request.leaf.main_pid == std::process::id()
            && std::env::var("INVOCATION_ID").ok().as_ref() == Some(&request.leaf.invocation)
            && std::env::var("WATT_GENERATION_UNIT").ok().as_ref() == Some(&request.leaf.unit)
            && std::env::current_dir()? == request.work,
        "build gate identity differs",
    )?;
    let leaf = pin_path(&request.leaf.cgroup)?;
    require(
        id(&leaf.metadata()?) == (request.leaf.device, request.leaf.inode)
            && fd_mount_id(&leaf)? == request.leaf.mount,
        "worker cgroup changed before build",
    )?;
    verify_membership(&request.leaf)?;
    let mut command = Command::new(worker.path());
    command
        .current_dir(request.work.join("input"))
        .env_clear()
        .env("RAYON_NUM_THREADS", "1")
        .env("TMPDIR", &request.work)
        .env(
            "LLVM_PROFILE_FILE",
            request.profiles.join("worker-%p.profraw"),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .arg("build")
        .arg(format!("./{}", request.entry))
        .args(["--root", ".", "--no-cache", "-o", "../result.wasm"]);
    for (name, value) in &request.host_limits {
        command.env(name, value.to_string());
    }
    request.check_start()?;
    check()?;
    let mut child = command.spawn()?;
    let child_pid = child.id();
    let mut remaining = request.output_limit;
    let (exit_code, stdout, stderr) = collect(&mut child, &mut remaining, check)
        .inspect_err(|_| reap_helper(&mut child, Duration::from_secs(1)))?;
    request.check()?;
    let module = if exit_code == 0 {
        let path = request.work.join("result.wasm");
        let pin = pin_path(&path)?;
        let meta = pin.metadata()?;
        require(
            meta.is_file()
                && meta.nlink() == 1
                && meta.uid() == uid()?
                && meta.len() >= 8
                && meta.len() <= remaining
                && fd_mount_id(&pin)? == fd_mount_id(&pin_path(&request.work)?)?,
            "invalid gated build result",
        )?;
        let mut file = File::open(descriptor(&pin))?;
        let mut bytes = Vec::new();
        let mut chunk = [0; 8192];
        loop {
            check()?;
            let n = file.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            append(&mut bytes, &chunk[..n], &mut remaining)?;
        }
        require(
            bytes.len() as u64 == meta.len() && id(&pin_path(&path)?.metadata()?) == id(&meta),
            "gated module changed during capture",
        )?;
        Some(bytes)
    } else {
        request.check_start()?;
        None
    };
    worker.check_with(check)?;
    Ok(Captured {
        identity: request.leaf.clone(),
        child_pid,
        exit_code,
        stdout,
        stderr,
        module,
    })
}

/// Called only by the separately pinned cooperative gate binary. The
/// operator supplies the independently provisioned compiler and digest.
/// The protocol never contains an executable path. The manager's finite
/// service runtime is the outer bound, including controller loss.
pub fn serve_build(compiler: &Path, digest: [u8; 32], timeout: Duration) -> Result<()> {
    let end = deadline(timeout)?;
    let mut channel = operator_gate(timeout)?;
    let check = || require(Instant::now() < end, "build gate deadline exceeded");
    let result = (|| -> Result<()> {
        let mut bytes = Vec::new();
        (&channel)
            .take(CONTROL_OUTPUT + 1)
            .read_to_end(&mut bytes)?;
        require(
            bytes.len() as u64 <= CONTROL_OUTPUT,
            "excessive build dispatch",
        )?;
        let request: Request = serde_json::from_slice(&bytes)?;
        require(
            serde_json::to_vec(&request)? == bytes,
            "noncanonical build dispatch",
        )?;
        request.check_start()?;
        check()?;
        let worker = Tool::open(compiler, digest)?;
        let captured = run(&request, &worker, &check)?;
        check()?;
        send(&mut channel, &bytes, captured)
    })();
    if result.is_err() {
        let _ = channel.shutdown(Shutdown::Write);
    }
    // Preserve the original live MainPID even on capture failure. Only
    // the external manager can retire the entire generation.
    std::thread::sleep(end.saturating_duration_since(Instant::now()));
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    fn request() -> Request {
        Request {
            leaf: LeafIdentity {
                binding: JobBinding {
                    generation: 1,
                    ticket: [2; 32],
                    submission: [3; 32],
                },
                invocation: "1".repeat(32),
                unit: "fixture.service".into(),
                cgroup: "/fixture".into(),
                device: 1,
                inode: 2,
                mount: 3,
                main_pid: 4,
            },
            compiler: [5; 32],
            work: "/work".into(),
            profiles: "/profiles".into(),
            entry: "main.watt".into(),
            work_id: (1, 1),
            profile_id: (1, 2),
            output_limit: 16,
            host_limits: BTreeMap::new(),
        }
    }

    fn envelope(plan: &Request, status: i32) -> Result<Vec<u8>> {
        let (mut client, mut worker) = UnixStream::pair()?;
        send(
            &mut worker,
            &serde_json::to_vec(plan)?,
            Captured {
                identity: plan.leaf.clone(),
                child_pid: 9,
                exit_code: status,
                stdout: b"out".to_vec(),
                stderr: b"err".to_vec(),
                module: (status == 0).then(|| b"\0asm\x01\0\0\0".to_vec()),
            },
        )?;
        let mut bytes = Vec::new();
        client.read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    fn parse(plan: &Request, bytes: &[u8]) -> Result<Captured> {
        let (mut client, mut worker) = UnixStream::pair()?;
        worker.write_all(bytes)?;
        worker.shutdown(Shutdown::Write)?;
        receive(&mut client, &serde_json::to_vec(plan)?, plan, &|| Ok(()))
    }

    #[test]
    fn exact_result_refuses_cross_generation_truncation_corruption_and_trailing_data() -> Result<()>
    {
        let mut plan = request();
        let data = envelope(&plan, 0)?;
        let result = parse(&plan, &data)?;
        assert_eq!(result.identity(), &plan.leaf);
        assert_eq!(result.child_pid, 9);
        assert_eq!(result.stdout, b"out");
        assert_eq!(result.stderr, b"err");
        assert_eq!(result.module.unwrap(), b"\0asm\x01\0\0\0");
        assert!(parse(&plan, &data[..data.len() - 1]).is_err());
        assert!(parse(&plan, &[0xff; 4]).is_err());
        let mut corrupt = data.clone();
        *corrupt.last_mut().unwrap() ^= 1;
        assert!(parse(&plan, &corrupt).is_err());
        let mut trailing = data.clone();
        trailing.push(0);
        assert!(parse(&plan, &trailing).is_err());
        plan.leaf.binding.ticket[0] ^= 1;
        assert!(parse(&plan, &data).is_err());
        Ok(())
    }

    #[test]
    fn failed_build_has_no_module_and_aggregate_output_includes_both_pipes() -> Result<()> {
        let mut plan = request();
        let failure = parse(&plan, &envelope(&plan, 2)?)?;
        assert_eq!(failure.exit_code, 2);
        assert!(failure.module.is_none());
        plan.output_limit = 6;
        assert!(parse(&plan, &envelope(&plan, 2)?).is_ok());
        assert!(parse(&plan, &envelope(&plan, 0)?).is_err());
        plan.output_limit = 5;
        assert!(parse(&plan, &envelope(&plan, 2)?).is_err());
        assert!(parse(&plan, &envelope(&plan, -1)?).is_err());
        Ok(())
    }

    #[test]
    fn build_protocol_denies_binary_input_path_escape_or_non_numeric_environment() {
        for name in [
            "main.wasm",
            "../other.watt",
            "/root.wat",
            "sub/./file.watt",
            "a//b.wat",
            "x\0.watt",
        ] {
            assert!(validate_entry(name).is_err(), "{name}");
        }
        validate_entry("-leading space/main.watt").unwrap();
        for (key, n) in [
            ("WATT_MEMORY_BYTES", 0),
            ("LD_PRELOAD", 1),
            ("WATT_BUILD_SOCKET", 1),
        ] {
            let mut plan = request();
            plan.host_limits.insert(key.into(), n);
            assert!(plan
                .check()
                .unwrap_err()
                .to_string()
                .contains("host allowance"));
        }
    }
}
