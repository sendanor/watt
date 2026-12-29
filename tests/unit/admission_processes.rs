//! Exercise real subprocess lifetimes with the fixture's synthetic slot and
//! byte budgets. All three jobs can run on a single OS CPU. No timing target.
use super::*;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

#[test]
fn pipe_worker() {
    let Some(dir) = std::env::var_os("WATT_ADMISSION_PIPE_WORKER") else {
        return;
    };
    // Do not open any output until both the private directory and the
    // controller's pipe instruction agree on this worker's role.
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(cwd, PathBuf::from(dir));
    private_directory(&cwd).unwrap();
    let mut role = String::new();
    std::io::stdin().read_line(&mut role).unwrap();
    let job = role.strip_suffix('\n').unwrap();
    let expected = match job {
        "heavy" | "writer" => "cache",
        "short" => "short-scratch",
        _ => panic!("unexpected admission worker"),
    };
    assert!(cwd.ends_with(expected));
    let mut out = OpenOptions::new()
        .append(true)
        .create_new(job != "writer")
        .open("sequence")
        .unwrap();
    writeln!(out, "{job}").unwrap();
    eprintln!("started {job} {}", std::process::id());
    let mut signal = [0];
    std::io::stdin().read_exact(&mut signal).unwrap();
    assert_eq!(signal, [1]);
    out.sync_all().unwrap();
}

struct Job {
    child: Child,
    messages: Receiver<String>,
    reader: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        // Assertion failure must not strand a worker waiting for the pipe.
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

impl Job {
    fn start(name: &str, dir: &Path) -> Self {
        let test = format!(
            "{}::pipe_worker",
            module_path!().split_once("::").unwrap().1
        );
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.env_clear()
            .env("WATT_ADMISSION_PIPE_WORKER", dir)
            .current_dir(dir)
            .args([&test, "--exact", "--nocapture", "--test-threads=1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
            cmd.env("LLVM_PROFILE_FILE", profile);
        }
        let (send, messages) = channel();
        let mut job = Self {
            child: cmd.spawn().unwrap(),
            messages,
            reader: None,
        };
        let stderr = job.child.stderr.take().unwrap();
        job.reader = Some(std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                send.send(line.unwrap()).unwrap();
            }
            send.send("closed".into()).unwrap();
        }));
        writeln!(job.child.stdin.as_mut().unwrap(), "{name}").unwrap();
        assert_eq!(job.message(), format!("started {name} {}", job.child.id()));
        assert!(job.child.try_wait().unwrap().is_none());
        job
    }

    fn message(&self) -> String {
        self.messages
            .recv_timeout(Duration::from_secs(5))
            .expect("worker pipe timed out or closed")
    }

    fn finish(mut self) {
        self.child.stdin.take().unwrap().write_all(&[1]).unwrap();
        assert_eq!(self.message(), "closed");
        assert!(self.child.wait().unwrap().success());
        self.reader.take().unwrap().join().unwrap();
    }
}

#[test]
fn short_process_finishes_before_the_writer_can_reuse_the_busy_cache() {
    let f = Fixture::new();
    let pool = f.pool();
    let cache = f.dir("cache");
    let sealed = f.artifact("sealed");
    // All times are observed by the same controller. Ready means submitted,
    // start means the child has written its marker, finish means reaped.
    let clock = Instant::now();
    let mark = |event: &str| {
        let t = clock.elapsed();
        eprintln!("{} ns {event}", t.as_nanos());
        t
    };
    let heavy = pool.submit(f.heavy("heavy", &cache, &[0], 60, 50)).unwrap();
    let heavy_ready = mark("heavy ready");
    let mut held = pool.try_start(heavy, &free()).unwrap().unwrap();
    let mut heavy = Job::start("heavy", &cache);
    let heavy_start = mark(&format!("heavy start pid={}", heavy.child.id()));

    // The writer is older than the short job. Only the cache conflicts.
    let writer = pool.submit(f.heavy("writer", &cache, &[1], 5, 5)).unwrap();
    let writer_ready = mark("writer ready");
    assert!(pool.try_start(writer, &free()).unwrap().is_none());
    let short = pool.submit(f.light("short", &sealed, &[2], 5, 5)).unwrap();
    let short_ready = mark("short ready");
    let mut light = pool
        .try_start(short, &free())
        .unwrap()
        .expect("independent job blocked");
    let short = Job::start("short", &f.0.join("short-scratch"));
    assert_ne!(heavy.child.id(), short.child.id());
    let short_start = mark(&format!("short start pid={}", short.child.id()));
    short.finish();
    let short_finish = mark("short finish");
    light.release().unwrap();
    assert_eq!(
        fs::read(f.0.join("short-scratch/sequence")).unwrap(),
        b"short\n"
    );
    assert!(heavy.child.try_wait().unwrap().is_none());
    assert!(pool.try_start(writer, &free()).unwrap().is_none());
    heavy.finish();
    let heavy_finish = mark("heavy finish");
    assert!(pool.try_start(writer, &free()).unwrap().is_none());
    assert_eq!(fs::read(cache.join("sequence")).unwrap(), b"heavy\n");
    held.release().unwrap();
    let released = mark("heavy released");

    let mut lease = pool.try_start(writer, &free()).unwrap().unwrap();
    let writer = Job::start("writer", &cache);
    let writer_start = mark(&format!("writer start pid={}", writer.child.id()));
    writer.finish();
    let writer_finish = mark("writer finish");
    lease.release().unwrap();
    assert_eq!(
        fs::read(cache.join("sequence")).unwrap(),
        b"heavy\nwriter\n"
    );
    assert!(heavy_ready <= heavy_start && heavy_start <= writer_ready);
    assert!(writer_ready <= short_ready && short_ready <= short_start);
    assert!(short_start < short_finish && short_finish < heavy_finish);
    assert!(heavy_finish <= released && released <= writer_start && writer_start < writer_finish);
}
