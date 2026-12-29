#!/usr/bin/env python3
"""Bounded real-signal and inherited-lock controls for the optional JIT experiment."""

import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import select
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time


# A no-grant image command with an explicit rendezvous: the guest announces
# that compilation/instantiation completed, then waits for one stdin byte.
# No timing guess, host filesystem preopen, or guest disk write is needed.
WAIT = r'''(module
  (import "wasi_snapshot_preview1" "fd_write" (func $write (param i32 i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_read" (func $read (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 16) "guest-ready\0a")
  (data (i32.const 32) "guest-done\0a")
  (func (export "_start")
    (i32.store (i32.const 0) (i32.const 16))
    (i32.store (i32.const 4) (i32.const 12))
    (if (call $write (i32.const 1) (i32.const 0) (i32.const 1) (i32.const 8)) (then unreachable))
    (i32.store (i32.const 0) (i32.const 64))
    (i32.store (i32.const 4) (i32.const 1))
    (if (call $read (i32.const 0) (i32.const 0) (i32.const 1) (i32.const 8)) (then unreachable))
    (if (i32.ne (i32.load (i32.const 8)) (i32.const 1)) (then unreachable))
    (i32.store (i32.const 0) (i32.const 32))
    (i32.store (i32.const 4) (i32.const 11))
    (if (call $write (i32.const 1) (i32.const 0) (i32.const 1) (i32.const 8)) (then unreachable))))
'''
SCRIPT = Path(__file__).resolve()
SCRATCH = SCRIPT.with_name("scratch.sh")
PREFIX = "jit-cache-run."


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def private(path, data):
    with open(path, "xb", opener=lambda name, flags: os.open(name, flags, 0o600)) as stream:
        stream.write(data)


def cache_entries(work):
    modules = work / "jit/modules"
    return {str(p.relative_to(modules)): digest(p) for p in modules.rglob("*")
            if re.fullmatch(r"[A-Za-z0-9_-]{43}", p.name) and p.is_file() and not p.is_symlink()}


def unlockable(path):
    # Do not delete, replace or follow a foreign lock. The helper owns every
    # actual run path below our new private root.
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return True
        except BlockingIOError:
            return False
    finally:
        os.close(fd)


def worker(work, cli, image):
    """The real CLI retains fd9 even if both launcher and controller die."""
    assert stat.S_IMODE(work.stat().st_mode) == 0o700 and work.resolve() == work
    lock, path_lock = os.fstat(9), (work / ".watt-test-lock").stat()
    assert (lock.st_dev, lock.st_ino) == (path_lock.st_dev, path_lock.st_ino)
    cache = work / "jit"
    cache.mkdir(mode=0o700)
    modules = cache / "modules"
    modules.mkdir(mode=0o700)
    assert not list(modules.iterdir())
    token = secrets.token_hex(32)
    private(cache / "owner", f"watt-test-jit-v1\n{token}\n".encode())
    private(cache / "config.toml", f"[cache]\nenabled = true\ndirectory = {json.dumps(str(modules))}\n".encode())
    shutil.copyfile(image, work / "dev")
    env = dict(os.environ, WATT_TEST_JIT_CACHE_DIR=str(cache), WATT_TEST_JIT_CACHE_TOKEN=token,
               WATT_COMMAND_TIMEOUT_MS="15000")
    def interrupted(_signal, _frame):
        raise InterruptedError("owned JIT control interrupted")

    for signum in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
        signal.signal(signum, interrupted)
    child = subprocess.Popen([cli, "run", "--wasi", "--disk", "dev", "wait.wasm"], cwd=work,
                             env=env, pass_fds=(9,))
    print(json.dumps({"worker": os.getpid(), "child": child.pid, "work": str(work)}), flush=True)
    try:
        return child.wait(timeout=17)
    except BaseException:
        if child.poll() is None:
            child.terminate()
            try:
                child.wait(timeout=2)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait(timeout=2)
        raise


def main():
    if len(sys.argv) != 3 or not __debug__ or sys.platform != "linux":
        raise SystemExit("usage: python3 scripts/test-jit-cache-cleanup.py ABSOLUTE_FEATURE_WATT REVIEWED_SHA256 (Linux; no -O)")
    cli = Path(sys.argv[1])
    assert cli.is_absolute()
    cli = cli.resolve(strict=True)
    assert cli.is_file() and os.access(cli, os.X_OK) and shutil.which("flock")
    expected = sys.argv[2]
    assert re.fullmatch(r"[0-9a-f]{64}", expected) and digest(cli) == expected, "wrong reviewed feature CLI"
    def identity():
        info = cli.stat()
        return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns

    cli_identity = identity()
    print(json.dumps({"feature_cli_sha256": expected, "wait_source_sha256": hashlib.sha256(WAIT.encode()).hexdigest()}), flush=True)
    assert hasattr(os, "pidfd_open") and hasattr(signal, "pidfd_send_signal"), "Linux pidfds required"
    # In a supported single-UID namespace the cache must be under the actual
    # private HOME anchor. Use a fresh private sibling under that same home
    # on ordinary hosts as well, never the active repository's target tree.
    home = Path(os.environ["HOME"]).resolve(strict=True)
    root = Path(tempfile.mkdtemp(prefix="watt-jit-cleanup-", dir=home))
    assert stat.S_IMODE(root.stat().st_mode) == 0o700
    env = {k: v for k, v in os.environ.items() if not k.startswith("WATT_") and k != "LLVM_PROFILE_FILE"}
    env.update(RAYON_NUM_THREADS="1", RUST_TEST_THREADS="1", CARGO_BUILD_JOBS="1", TMPDIR=str(root))
    template = root / (PREFIX + "XXXXXXXX")
    limit = time.monotonic() + 25
    launched = []

    def remaining(maximum=5):
        seconds = min(maximum, limit - time.monotonic())
        if seconds <= 0:
            raise TimeoutError("bounded JIT cleanup control")
        return seconds

    def command(args):
        subprocess.run([cli, *args], cwd=root, env=env, check=True, timeout=remaining(),
                       stdout=subprocess.PIPE, stderr=subprocess.PIPE)

    def next_line(run, deadline):
        while b"\n" not in run["pending"]:
            seconds = min(deadline - time.monotonic(), remaining())
            if seconds <= 0 or not select.select([run["proc"].stdout], [], [], seconds)[0]:
                raise TimeoutError("waiting for guest rendezvous")
            chunk = os.read(run["proc"].stdout.fileno(), 4096)
            assert chunk, "CLI closed before reaching the guest rendezvous"
            run["pending"] += chunk
        line, run["pending"] = run["pending"].split(b"\n", 1)
        return line

    def start():
        # Same actual scratch helper and inherited lock as the JIT launcher,
        # but with a deterministic blocking guest instead of its long test.
        proc = subprocess.Popen(["sh", "-c", '''set -eu
. "$1"
watt_testdir "$2"
status=0
"$3" "$4" --worker "$watt_tmp" "$5" "$6" || status=$?
exit "$status"
''', "cleanup", SCRATCH, template, sys.executable, SCRIPT, cli, root / "image"],
                                cwd=root, env=env, start_new_session=True, stdin=subprocess.PIPE,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        run = {"proc": proc, "pending": b"", "meta": None, "pidfds": {}}
        launched.append(run)
        ready = False
        deadline = time.monotonic() + remaining()
        while not ready or run["meta"] is None:
            line = next_line(run, deadline)
            if line == b"guest-ready":
                ready = True
            elif line.startswith(b"{"):
                run["meta"] = json.loads(line)
            else:
                raise AssertionError(f"unexpected test child output: {line!r}")
        meta = run["meta"]
        work = Path(meta["work"])
        assert work.parent == root and re.fullmatch(r"jit-cache-run\..{8}", work.name)
        assert work.is_dir() and not work.is_symlink()
        assert all(os.getpgid(meta[name]) == proc.pid for name in ("worker", "child"))
        for name in ("worker", "child"):
            run["pidfds"][name] = os.pidfd_open(meta[name])
            assert not select.select([run["pidfds"][name]], [], [], 0)[0]
        lock = work / ".watt-test-lock"
        assert not unlockable(lock)
        # The guest readiness proves execution. Also require an actual compiled
        # native-code entry before either interruption, never a fake marker.
        while not cache_entries(work):
            if time.monotonic() >= deadline:
                raise TimeoutError("no native cache entry produced by feature CLI")
            time.sleep(0.01)
        run["entries"] = cache_entries(work)
        assert run["entries"] and digest(work / "dev") == original
        return run, work

    def recover():
        result = subprocess.run(["sh", "-c", '''set -eu
. "$1"
watt_testdir "$2"
test ! -e "$watt_tmp/jit"
printf '%s\\n' "$watt_tmp"
''', "cleanup", SCRATCH, template], cwd=root, env=env, check=True,
                                capture_output=True, text=True, timeout=remaining())
        fresh = Path(result.stdout.strip())
        assert fresh.parent == root and not fresh.exists()
        return fresh

    def until_unlocked(lock):
        while not unlockable(lock):
            remaining()
            time.sleep(0.01)

    try:
        (root / "wait.wat").write_text(WAIT)
        command(["build", "wait.wat", "-o", "wait.wasm", "--no-cache"])
        command(["disk", "create", "image"])
        command(["disk", "put", "image", "wait.wasm", "wait.wasm"])
        original = digest(root / "image")
        foreign = root / (PREFIX + "foreign1")
        foreign.mkdir(mode=0o700)
        private(foreign / ".watt-test-owner", b"not-ours\n")
        private(foreign / ".watt-test-lock", b"")
        foreign_link = root / (PREFIX + "symlink1")
        foreign_link.symlink_to(foreign, target_is_directory=True)

        run, work = start()
        # Actual TERM, not a simulated trap removal: all processes belong to
        # our new process group. The launcher's real EXIT trap must remove
        # its populated private cache without touching the foreign sibling.
        os.killpg(run["proc"].pid, signal.SIGTERM)
        assert run["proc"].wait(timeout=remaining()) == 143
        assert not work.exists() and foreign.is_dir() and foreign_link.is_symlink()
        print("PASS actual TERM cleaned the owned populated JIT run", flush=True)

        run, work = start()
        proc, meta = run["proc"], run["meta"]
        # Kill the actual launcher and controller, not the live CLI. Its
        # inherited fd9 must retain the lock while the parent keeps stdin
        # open. SIGKILL prevents the launcher from executing the EXIT trap.
        assert os.getpgid(meta["worker"]) == proc.pid
        proc.kill()
        signal.pidfd_send_signal(run["pidfds"]["worker"], signal.SIGKILL)
        assert proc.wait(timeout=remaining()) == -signal.SIGKILL
        # Wait for the worker itself to exit (not just delivery of SIGKILL).
        # Its pidfd stays bound to that process even if the numeric PID is reused.
        assert select.select([run["pidfds"]["worker"]], [], [], remaining())[0]
        assert not select.select([run["pidfds"]["child"]], [], [], 0)[0]
        assert os.getpgid(meta["child"]) == proc.pid
        lock = work / ".watt-test-lock"
        assert not unlockable(lock)
        assert recover() != work and work.is_dir() and not unlockable(lock)
        assert cache_entries(work) == run["entries"]
        assert foreign.is_dir() and foreign_link.is_symlink()
        print("PASS real CLI retained abandoned run lock; concurrent recovery preserved active code", flush=True)

        # Release only this deliberately blocked guest. The completion output
        # confirms the guest resumed; lock release proves last holder exited.
        proc.stdin.write(b"x")
        proc.stdin.flush()
        assert next_line(run, time.monotonic() + remaining()) == b"guest-done"
        assert select.select([run["pidfds"]["child"]], [], [], remaining())[0]
        until_unlocked(lock)
        assert digest(work / "dev") == original and cache_entries(work) == run["entries"]
        assert recover() != work and not work.exists()
        assert (foreign / ".watt-test-owner").read_bytes() == b"not-ours\n" and foreign_link.is_symlink()
        assert identity() == cli_identity and digest(cli) == expected, "feature CLI changed during control"
        print("PASS released CLI; next owned recovery collected stale cache without reuse or sibling loss")
    finally:
        # Never kill a process outside one of our newly started groups. If
        # any owned inherited lock remains, keep the private scratch root for
        # diagnosis rather than deleting files still used by a live child.
        all_exited = True
        teardown_deadline = time.monotonic() + 4
        for run in launched:
            proc = run["proc"]
            # While the original launcher is live, its newly created group
            # is still ours. After its exit, use pidfds for any known survivors;
            # never signal an arbitrary numeric PID or reused group ID.
            if proc.poll() is None:
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            for fd in run["pidfds"].values():
                try:
                    signal.pidfd_send_signal(fd, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                if not select.select([fd], [], [], max(0, teardown_deadline - time.monotonic()))[0]:
                    all_exited = False
                    print("Owned child has not exited; preserving scratch", file=sys.stderr)
                os.close(fd)
            try:
                proc.wait(timeout=max(0, teardown_deadline - time.monotonic()))
            except subprocess.TimeoutExpired:
                all_exited = False
                print("Owned launcher has not exited; preserving scratch", file=sys.stderr)
            try:
                proc.stdin.close()
            except BrokenPipeError:
                pass
            proc.stdout.close()
        locks = [p / ".watt-test-lock" for p in root.glob(PREFIX + "*")
                 if p.is_dir() and not p.is_symlink() and (p / ".watt-test-lock").is_file()]
        if all_exited and all(unlockable(lock) for lock in locks):
            shutil.rmtree(root)
        else:
            print("Active lock remains; preserved private JIT cleanup fixture", file=sys.stderr)


if __name__ == "__main__":
    if len(sys.argv) == 5 and sys.argv[1] == "--worker":
        sys.exit(worker(*(Path(arg) for arg in sys.argv[2:])))
    main()
