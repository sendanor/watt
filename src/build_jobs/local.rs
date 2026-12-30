//! Owner-private Linux transport for one authorized broker session.
//! The operator owns the socket directory. The trusted local principal
//! controls every client with access to that directory. A request never
//! supplies an endpoint, a project, a worker, grants or admission policy.
//!
//! Each connection sends exactly one JSON document and half-closes.
//! Requests are never automatically retried after an ambiguous disconnect.
use super::admission::{checked_private_root, descriptor, pin_path, Available};
use super::broker::{Broker, Flight, Request, Response, Session};
use super::reserved::Policy;
use super::Unconfirmed;
use anyhow::{ensure, Context, Result};
use rustix::net::{connect, socket_with, AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub struct Settings {
    pub message_bytes: usize,
    pub clients: usize,
    pub timeout: Duration,
}

impl Settings {
    pub(super) fn check(&self) -> Result<()> {
        ensure!(
            self.message_bytes > 0
                && self.clients > 0
                && !self.timeout.is_zero()
                && Instant::now().checked_add(self.timeout).is_some(),
            "invalid local transport limits"
        );
        Ok(())
    }
}

type Id = (u64, u64);
fn parent(path: &Path) -> Result<Id> {
    let dir = path.parent().context("missing socket directory")?;
    let name = path.file_name().context("missing socket name")?;
    ensure!(
        dir.join(name).as_os_str() == path.as_os_str(),
        "expected canonical socket path"
    );
    Ok(checked_private_root(dir)?)
}

fn socket_id(path: &Path) -> Result<Id> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.file_type().is_socket()
            && metadata.nlink() == 1
            && metadata.uid() == fs::metadata("/proc/self")?.uid()
            && metadata.mode() & 0o777 == 0o600,
        "expected a private build socket"
    );
    Ok((metadata.dev(), metadata.ino()))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Call {
    version: u8,
    reply_bytes: usize,
    request: Request,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    version: u8,
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unconfirmed: Option<Unconfirmed>,
}

/// Recheck the authorized socket on every connection. A long-lived MCP
/// client must reconnect explicitly if the service has been replaced.
pub struct Connection {
    path: PathBuf,
    parent: Id,
    socket: Id,
    inode: fs::File,
    settings: Settings,
}

impl Connection {
    pub fn open(path: &Path, settings: Settings) -> Result<Self> {
        settings.check()?;
        let root = parent(path)?;
        let socket = socket_id(path)?;
        let inode = pin_path(path)?;
        let meta = inode.metadata()?;
        ensure!(
            (meta.dev(), meta.ino()) == socket,
            "build socket changed during open"
        );
        let client = Self {
            path: path.to_owned(),
            parent: root,
            socket,
            inode,
            settings,
        };
        client.check()?;
        Ok(client)
    }

    pub(super) fn check(&self) -> Result<()> {
        ensure!(
            parent(&self.path)? == self.parent && socket_id(&self.path)? == self.socket,
            "build endpoint changed"
        );
        Ok(())
    }

    fn connect(&self) -> Result<UnixStream> {
        // A blocking AF_UNIX connect can wait indefinitely when the queue
        // is full. Fail a busy connection before sending any request.
        let fd = socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::NONBLOCK | SocketFlags::CLOEXEC,
            None,
        )?;
        connect(&fd, &SocketAddrUnix::new(descriptor(&self.inode))?)?;
        let stream = UnixStream::from(fd);
        stream.set_nonblocking(false)?;
        Ok(stream)
    }

    pub fn send(&self, request: Request) -> Result<Value> {
        let cancelling = matches!(request, Request::Cancel { .. });
        let bytes = serde_json::to_vec(&Call {
            version: 1,
            reply_bytes: self.settings.message_bytes,
            request,
        })?;
        ensure!(
            bytes.len() <= self.settings.message_bytes,
            "build request too large"
        );
        self.check()?;
        let start = Instant::now();
        // Connect through the pinned socket even if the directory entry moves.
        let mut stream = self.connect()?;
        self.check()?;
        let time_left = || {
            self.settings
                .timeout
                .checked_sub(start.elapsed())
                .filter(|t| !t.is_zero())
                .context("build connection timed out")
        };
        let mut pending = &bytes[..];
        while !pending.is_empty() {
            stream.set_write_timeout(Some(time_left()?))?;
            let n = stream.write(pending)?;
            ensure!(n > 0, "build connection closed");
            pending = &pending[n..];
        }
        stream.shutdown(Shutdown::Write)?;
        let mut answer = Vec::new();
        let mut buffer = [0; 8192];
        loop {
            stream.set_read_timeout(Some(time_left()?))?;
            let n = stream.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            ensure!(
                n <= self.settings.message_bytes - answer.len(),
                "oversized build response"
            );
            answer.extend_from_slice(&buffer[..n]);
        }
        let reply: Reply = serde_json::from_slice(&answer).context("invalid build response")?;
        ensure!(reply.version == 1, "unsupported build protocol");
        if let Some(error) = reply.unconfirmed {
            ensure!(
                cancelling && reply.result.is_none(),
                "invalid build response"
            );
            return Err(error.into());
        }
        reply
            .result
            .filter(Value::is_object)
            .context("build operation declined")
    }
}

fn encode(
    response: Option<&Response>,
    unconfirmed: Option<Unconfirmed>,
    limit: usize,
) -> Result<Vec<u8>> {
    let result = response.map(serde_json::to_value).transpose()?;
    let bytes = serde_json::to_vec(&Reply {
        version: 1,
        result,
        unconfirmed,
    })?;
    ensure!(bytes.len() <= limit, "oversized build reply");
    Ok(bytes)
}

struct Pending {
    stream: UnixStream,
    accepted: Instant,
    bytes: Vec<u8>,
    written: Option<usize>,
}

impl Pending {
    // At most one read or write per tick per client. A slowly written
    // request cannot prevent polling, cancellation or maintenance.
    fn advance(
        &mut self,
        settings: Settings,
        dispatch: impl FnOnce(Request, usize) -> Result<Response>,
    ) -> Result<bool> {
        let (request, limit) = match self.transfer(settings)? {
            std::ops::ControlFlow::Break(keep) => return Ok(keep),
            std::ops::ControlFlow::Continue(call) => call,
        };
        self.prepare_reply(dispatch(request, limit), limit)
    }

    fn transfer(
        &mut self,
        settings: Settings,
    ) -> Result<std::ops::ControlFlow<bool, (Request, usize)>> {
        use std::ops::ControlFlow::{Break, Continue};
        if self.accepted.elapsed() >= settings.timeout {
            return Ok(Break(false));
        }
        if let Some(sent) = self.written {
            let n = match self.stream.write(&self.bytes[sent..]) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(Break(true)),
                result => result?,
            };
            self.written = Some(sent + n);
            return Ok(Break(n != 0 && sent + n < self.bytes.len()));
        }
        let mut buffer = [0; 8192];
        let n = match self.stream.read(&mut buffer) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(Break(true)),
            result => result?,
        };
        if n != 0 {
            ensure!(
                n <= settings.message_bytes - self.bytes.len(),
                "oversized build request"
            );
            self.bytes.extend_from_slice(&buffer[..n]);
            return Ok(Break(true));
        }
        let call: Call = serde_json::from_slice(&self.bytes)?;
        ensure!(call.version == 1, "unsupported build protocol");
        let limit = settings.message_bytes.min(call.reply_bytes);
        Ok(Continue((call.request, limit)))
    }

    fn prepare_reply(&mut self, reply: Result<Response>, limit: usize) -> Result<bool> {
        let (result, unconfirmed) = match reply {
            Ok(mut response) => {
                // Rust's error chain can mention host paths. Only the
                // declared artifacts carry diagnostics for a client.
                if let Response::Result { receipt } = &mut response {
                    if receipt.error.is_some() {
                        receipt.error = Some("build worker failure".into());
                    }
                }
                (Some(response), None)
            }
            Err(error) => (None, error.downcast::<Unconfirmed>().ok()),
        };
        self.bytes = encode(result.as_ref(), unconfirmed, limit)?;
        self.written = Some(0);
        Ok(true)
    }
}

/// Host-only worker pilot. A verified external resource controller
/// supplies fresh observations and owns the server's lifetime.
pub struct Endpoint {
    listener: UnixListener,
    connection: Connection,
    clients: Vec<Pending>,
    binding: Option<(std::sync::Arc<()>, u64)>,
}

impl Endpoint {
    pub fn bind(path: &Path, settings: Settings) -> Result<Self> {
        settings.check()?;
        let root = parent(path)?;
        // Pin the owner directory for bind. The kernel socket address
        // stays short even in long, nested worktree ticket directories.
        let dir = pin_path(path.parent().context("missing socket directory")?)?;
        let meta = dir.metadata()?;
        ensure!(
            (meta.dev(), meta.ino()) == root,
            "build socket parent changed"
        );
        let target = descriptor(&dir).join(path.file_name().context("missing socket name")?);
        // bind never unlinks a live endpoint or a stale file.
        let listener = UnixListener::bind(target)?;
        let inode = pin_path(path)?;
        let bound = inode.metadata()?;
        ensure!(bound.file_type().is_socket(), "invalid build listener");
        fs::set_permissions(descriptor(&inode), fs::Permissions::from_mode(0o600))?;
        let connection = Connection::open(path, settings)?;
        ensure!(
            connection.parent == root && connection.socket == (bound.dev(), bound.ino()),
            "build socket changed during bind"
        );
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            connection,
            clients: Vec::new(),
            binding: None,
        })
    }

    pub(super) fn witness(&self) -> Result<Connection> {
        self.connection.check()?;
        let witness = Connection::open(&self.connection.path, self.connection.settings)?;
        self.connection.check()?;
        Ok(witness)
    }

    pub fn tick(
        &mut self,
        broker: &mut Broker,
        session: &Session,
        policy: &Policy,
        observer: impl FnMut() -> Result<Available>,
    ) -> Result<()> {
        self.tick_with(broker, session, policy, observer, None)
    }

    pub(super) fn tick_with(
        &mut self,
        broker: &mut Broker,
        session: &Session,
        policy: &Policy,
        mut observer: impl FnMut() -> Result<Available>,
        flight: Option<&Flight>,
    ) -> Result<()> {
        // Check the broker incarnation and session before touching its
        // ledger. Only the original binding may retire work after revocation.
        let live = if let Some(bound) = &self.binding {
            broker.live_binding(session, bound)?
        } else {
            self.connection.check()?;
            self.binding = Some(broker.binding(session)?);
            true
        };
        // A revoked client cannot prevent its host from retiring work.
        let maintenance = broker.reap_finished();
        let pending = broker.maintain_pending(|| {
            // Expiry/revocation remains independent of the listener path,
            // but never start a child after the private socket identity drifts.
            self.connection.check()?;
            observer()
        });
        let host_result = maintenance_result(maintenance, pending);
        if !live {
            // Withhold even replies buffered under the old authorization.
            self.clients.clear();
            host_result?;
            anyhow::bail!("session denied");
        }
        self.connection.check()?;
        let settings = self.connection.settings;
        self.accept_pending(settings)?;
        // Never dispatch Submit through the legacy unreserved path.
        // Each operation, including chunk reads, checks the live session.
        self.advance_clients(settings, broker, session, policy, flight);
        host_result
    }

    fn advance_clients(
        &mut self,
        settings: Settings,
        broker: &mut Broker,
        session: &Session,
        policy: &Policy,
        flight: Option<&Flight>,
    ) {
        self.clients.retain_mut(|client| {
            client
                .advance(settings, |request, limit| match request {
                    Request::Submit { recipe, entry } => {
                        ensure!(flight.is_none(), "project worker busy");
                        let identity = broker.submit_checked(
                            session,
                            recipe,
                            Path::new(&entry),
                            policy,
                            None,
                            |identity| {
                                encode(
                                    Some(&Response::Submit {
                                        identity: identity.clone(),
                                    }),
                                    None,
                                    limit,
                                )
                                .map(drop)
                            },
                        )?;
                        Ok(Response::Submit { identity })
                    }
                    request => {
                        // The uncertain reply must also fit before cancellation.
                        if matches!(request, Request::Cancel { .. }) {
                            encode(None, Some(Unconfirmed::Cancel), limit)?;
                        }
                        if let Some(active) = flight {
                            if let Some(reply) = broker.flight_request(session, active, &request)? {
                                return Ok(reply);
                            }
                        }
                        broker.dispatch_checked(session, request, &|reply| {
                            encode(Some(reply), None, limit).map(drop)
                        })
                    }
                })
                .unwrap_or(false)
        });
    }
    fn accept_pending(&mut self, settings: Settings) -> Result<()> {
        if self.clients.len() < settings.clients {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(true)?;
                    self.clients.push(Pending {
                        stream,
                        accepted: Instant::now(),
                        bytes: Vec::new(),
                        written: None,
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
}

fn maintenance_result(maintenance: Result<()>, pending: Result<()>) -> Result<()> {
    match (maintenance, pending) {
        (Err(error), Err(other)) => Err(error.context(format!("pending maintenance: {other:#}"))),
        (Err(error), _) | (_, Err(error)) => Err(error),
        (Ok(()), Ok(())) => Ok(()),
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        if self.connection.check().is_ok() {
            let _ = fs::remove_file(&self.connection.path);
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/build_endpoint_jobs.rs"]
mod jobs;
#[cfg(test)]
#[path = "../../tests/unit/build_endpoint.rs"]
mod tests;

#[test]
fn descriptor_pressure_preserves_pending_socket_and_both_errors() -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn wait_until(child: &mut std::process::Child, deadline: Instant) -> Result<()> {
        while child.try_wait()?.is_none() {
            if Instant::now() >= deadline {
                let killed = child.kill();
                child.wait()?;
                killed?;
                anyhow::bail!("descriptor pressure child timed out");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }

    fn fill_descriptors(path: &Path) -> Result<Vec<fs::File>> {
        let mut files = Vec::new();
        while files.len() < 64 {
            match fs::File::open(path) {
                Ok(file) => files.push(file),
                Err(err) if err.raw_os_error() == Some(rustix::io::Errno::MFILE.raw_os_error()) => {
                    break
                }
                Err(err) => return Err(err.into()),
            }
        }
        Ok(files)
    }

    // Restrict only a fresh child process. The parent test harness and
    // unrelated coverage writers must retain their normal descriptor budget.
    const CHILD: &str = "WATT_TEST_LOCAL_FD_LIMIT";
    if std::env::var_os(CHILD).is_none() {
        // Keep stdin open so the shell cannot finish before the deadline.
        let mut blocked = std::process::Command::new("/bin/sh")
            .args(["-c", "read -r value"])
            .stdin(std::process::Stdio::piped())
            .spawn()?;
        let error = wait_until(&mut blocked, Instant::now()).unwrap_err();
        assert_eq!(error.to_string(), "descriptor pressure child timed out");
        assert!(!blocked.try_wait()?.unwrap().success());

        let mut child = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                r#"[ "$(ulimit -n)" -ge 64 ] && ulimit -n 64 && exec "$@""#,
                "watt-local-limit",
            ])
            .arg(std::env::current_exe()?)
            .args([
                "--exact",
                "build_jobs::local::descriptor_pressure_preserves_pending_socket_and_both_errors",
                "--nocapture",
            ])
            .env(CHILD, "64")
            .stdout(std::process::Stdio::piped())
            .spawn()?;
        wait_until(&mut child, Instant::now() + Duration::from_secs(30))?;
        let output = child.wait_with_output()?;
        assert!(output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .any(|line| line.contains("queued connection recovered")),
            "{output:?}"
        );
        return Ok(());
    }

    ensure!(
        fs::read_to_string("/proc/self/limits")?
            .lines()
            .any(|line| line.starts_with("Max open files")
                && line.split_whitespace().nth(3) == Some("64")),
        "missing descriptor limit"
    );
    let home = fs::canonicalize(std::env::var_os("HOME").context("test home")?)?;
    let root = home.join(format!(
        "watt-local-pressure-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::DirBuilder::new().mode(0o700).create(&root)?;
    let _scratch = super::Scratch(root.clone());
    let settings = Settings {
        message_bytes: 4096,
        clients: 1,
        timeout: Duration::from_secs(5),
    };
    let mut server = Endpoint::bind(&root.join("socket"), settings)?;
    let mut queued = server.connection.connect()?;
    queued.write_all(b"pending")?;
    let error = fill_descriptors(&root.join("missing")).unwrap_err();
    assert_eq!(
        error.downcast_ref::<io::Error>().unwrap().kind(),
        io::ErrorKind::NotFound
    );
    let files = fill_descriptors(Path::new("/dev/null"))?;
    let connect = server.connection.connect().unwrap_err();
    let accept = server.accept_pending(settings).unwrap_err();
    drop(files);
    assert!(server.clients.is_empty());
    assert_eq!(
        connect.downcast_ref::<rustix::io::Errno>(),
        Some(&rustix::io::Errno::MFILE)
    );
    assert_eq!(
        accept.downcast_ref::<io::Error>().unwrap().raw_os_error(),
        Some(rustix::io::Errno::MFILE.raw_os_error())
    );
    let detail = accept.to_string();
    let combined = maintenance_result(Err(connect), Err(accept)).unwrap_err();
    assert_eq!(
        combined.to_string(),
        format!("pending maintenance: {detail}")
    );
    assert_eq!(
        combined.downcast_ref::<rustix::io::Errno>(),
        Some(&rustix::io::Errno::MFILE)
    );

    server.accept_pending(settings)?;
    let mut bytes = [0; 7];
    server.clients[0].stream.read_exact(&mut bytes)?;
    assert_eq!(&bytes, b"pending");
    server.connection.connect()?;
    println!("queued connection recovered");
    Ok(())
}
