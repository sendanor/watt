use super::*;
use crate::build_jobs::{Scratch, Status};
use std::os::unix::fs::{symlink, DirBuilderExt};
use std::time::{SystemTime, UNIX_EPOCH};

fn socket_dir() -> Result<(Scratch, PathBuf)> {
    // Use the namespace's authorized home even with a long ticket path.
    let home = PathBuf::from(std::env::var_os("HOME").context("test home")?).canonicalize()?;
    let path = home.join(format!(
        "watt-local-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::DirBuilder::new().mode(0o700).create(&path)?;
    Ok((Scratch(path.clone()), path))
}

fn config() -> Settings {
    Settings {
        message_bytes: 4096,
        clients: 3,
        timeout: Duration::from_secs(3),
    }
}

#[test]
fn build_socket_rejects_rebinding_and_never_unlinks_a_replacement() -> Result<()> {
    let (_keep, dir) = socket_dir()?;
    let path = dir.join("jobs");
    let settings = config();
    fs::write(&path, "owner")?;
    assert!(Endpoint::bind(&path, settings).is_err());
    assert_eq!(fs::read(&path)?, b"owner");
    assert!(Connection::open(&path, settings).is_err());
    fs::remove_file(&path)?;
    let server = Endpoint::bind(&path, settings)?;
    let pinned = Connection::open(&path, settings)?;
    assert!(Endpoint::bind(&path, settings).is_err());
    assert!(Connection::open(
        &path,
        Settings {
            clients: 0,
            ..settings
        }
    )
    .is_err());
    assert!(Connection::open(
        &path,
        Settings {
            timeout: Duration::ZERO,
            ..settings
        }
    )
    .is_err());
    let alias = dir.join("alias");
    symlink("jobs", &alias)?;
    assert!(Connection::open(&alias, settings).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o666))?;
    assert!(pinned.check().is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    fs::rename(&path, dir.join("old"))?;
    let new_listener = Endpoint::bind(&path, settings)?;
    assert!(pinned
        .send(Request::Status {
            job: "stale".into()
        })
        .is_err());
    drop(server);
    let valid = Connection::open(&path, settings)?;
    valid.check()?;
    drop(new_listener);
    assert!(!path.try_exists()?);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755))?;
    assert!(Endpoint::bind(&path, settings).is_err());
    Ok(())
}

#[test]
fn partial_or_multiple_documents_cannot_dispatch_a_build() -> Result<()> {
    let call = br#"{"version":1,"reply_bytes":4096,"request":{"op":"status","job":"x"}}"#;
    let config = Settings {
        message_bytes: call.len(),
        ..config()
    };
    let deny = |_, _| -> Result<Response> { panic!("unexpected dispatch") };
    for line in [
        br#"{"version":2,"reply_bytes":4096,"request":{"op":"status","job":"x"}}"#.as_slice(),
        br#"{"version":1,"reply_bytes":4096,"request":{"op":"status","job":"x"}"#,
        b"{}{}",
        br#"{"version":1,"version":1}"#,
        br#"{"version":1,"reply_bytes":4096,"request":{},"root":"/"}"#,
    ] {
        let (mut client, stream) = UnixStream::pair()?;
        stream.set_nonblocking(true)?;
        let mut work = Pending {
            stream,
            accepted: Instant::now(),
            bytes: Vec::new(),
            written: None,
        };
        client.write_all(line)?;
        assert!(work.advance(config, deny)?);
        assert!(work.advance(config, deny)?);
        client.shutdown(Shutdown::Write)?;
        assert!(work.advance(config, deny).is_err());
    }
    let (mut client, stream) = UnixStream::pair()?;
    stream.set_nonblocking(true)?;
    let mut work = Pending {
        stream,
        accepted: Instant::now(),
        bytes: Vec::new(),
        written: None,
    };
    client.write_all(call)?;
    assert!(work.advance(config, deny)?);
    client.write_all(b" ")?;
    assert!(work.advance(config, deny).is_err());
    work.accepted = Instant::now() - config.timeout;
    assert!(!work.advance(config, deny)?);
    Ok(())
}

#[test]
fn private_build_socket_waits_for_eof_and_sends_one_bounded_response() -> Result<()> {
    let (_keep, root) = socket_dir()?;
    let dir = root.join("long-directory-name-".repeat(6));
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let settings = config();
    let path = dir.join("jobs");
    let server = Endpoint::bind(&path, settings)?;
    let connection = Connection::open(&path, settings)?;
    let worker =
        std::thread::spawn(move || connection.send(Request::Status { job: "once".into() }));
    let started = Instant::now();
    let stream = loop {
        let attempt = server.listener.accept();
        match attempt {
            Ok((stream, _)) => break stream,
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    && !worker.is_finished()
                    && started.elapsed() < settings.timeout =>
            {
                std::thread::yield_now()
            }
            _ => {
                return worker
                    .join()
                    .unwrap()
                    .map(|_| panic!("client returned without server"))
            }
        }
    };
    stream.set_nonblocking(true)?;
    let mut work = Pending {
        stream,
        accepted: started,
        bytes: Vec::new(),
        written: None,
    };
    let mut count = 0;
    while work.advance(settings, |request, _| {
        count += 1;
        assert!(matches!(request,Request::Status{job} if job=="once"));
        Ok(Response::Status {
            job: "once".into(),
            project: "ipc".into(),
            worker: "local",
            status: Status::Running,
            queued_for: None,
        })
    })? {
        std::thread::yield_now();
    }
    drop(work);
    let result = worker.join().unwrap()?;
    assert_eq!(count, 1);
    assert_eq!(
        result,
        serde_json::json!({"op":"status","job":"once","status":"Running","project":"ipc","worker":"local"})
    );
    Ok(())
}

#[test]
fn full_build_queue_declines_without_waiting_for_a_free_slot() -> Result<()> {
    let (_keep, dir) = socket_dir()?;
    let path = dir.join("full");
    let server = Endpoint::bind(&path, config())?;
    // Linux permits one queued connection with a zero listen backlog.
    rustix::net::listen(&server.listener, 0)?;
    let conn = Connection::open(&path, config())?;
    let waiting = conn.connect()?;
    let failure = conn.connect().unwrap_err();
    assert_eq!(
        failure.downcast_ref::<rustix::io::Errno>(),
        Some(&rustix::io::Errno::AGAIN)
    );
    drop(server.listener.accept()?);
    drop(waiting);
    drop(conn.connect()?);
    Ok(())
}
