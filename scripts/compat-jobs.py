#!/usr/bin/env python3
"""Run independent Linux compatibility checks. Read NUL-framed argv from compat.sh."""
import ctypes
import fcntl
import json
import math
import os
from pathlib import Path
import re
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time

stop = 0


def interrupt(signum, _frame):
    global stop
    stop = stop or signum


def require(condition, message):
    if not condition:
        raise ValueError(message)


def positive(value):
    require(re.fullmatch("[1-9][0-9]*", value), "expected a positive decimal integer")
    return int(value)


def slots():
    count = positive(os.environ.get("WATT_COMPAT_JOBS", "1"))
    require(sys.platform == "linux", "parallel compatibility checks require Linux")
    require(not any(os.environ.get(key) for key in (
        "WATT_BUILD_CACHE_DIR", "WATT_TEST_CACHE_DIR", "WATT_JIT_CACHE_DIR",
        "WATT_TEST_JIT_CACHE_DIR", "WATT_TEST_JIT_CACHE_TOKEN", "LLVM_PROFILE_FILE"
    )), "parallel checks require a fresh, uninstrumented environment")
    limit = len(os.sched_getaffinity(0))
    require(count <= limit, f"WATT_COMPAT_JOBS exceeds CPU reservation ({limit})")
    # Affinity applies even on hosts without a cgroup filesystem. A parent
    # slice can cap an otherwise unlimited leaf on the reserved v2 runner.
    root = Path("/sys/fs/cgroup")
    if not (root / "cgroup.controllers").exists():
        return count
    group = next(row[3:] for row in Path("/proc/self/cgroup").read_text().splitlines()
                 if row.startswith("0::"))
    path = root / group.lstrip("/")
    require(path.is_dir() and path.resolve() == path, "expected visible cgroup v2 hierarchy")
    while path != root.parent:
        if (path / "cpu.max").exists():
            quota, period = (path / "cpu.max").read_text().split()
            if quota != "max":
                limit = min(limit, max(1, positive(quota) // positive(period)))
        path = path.parent
    require(count <= limit, f"WATT_COMPAT_JOBS exceeds CPU reservation ({limit})")
    return count


def batch(args):
    jobs = []
    while args:
        require(len(args) >= 3 and args[0] in ("node", "plain-node", "boundary"), "invalid batch header")
        size = positive(args[1])
        require(size <= len(args) - 2 and args[2] == "node", "incomplete Node command")
        argv = args[2:2 + size]
        if args[0] == "boundary":
            require(argv in (["node", "scripts/check-capacity.mjs"],
                             ["node", "scripts/check-name-resolution.mjs"]), "invalid boundary checker")
        jobs.append((args[0], argv))
        args = args[2 + size:]
    require(jobs, "empty batch")
    return jobs


def scratch():
    root = Path(os.environ["TMPDIR"])
    info = root.lstat()
    lock = root / ".watt-test-lock"
    require(root.resolve() == root and stat.S_ISDIR(info.st_mode) and info.st_uid == os.getuid()
            and info.st_mode & 0o077 == 0 and stat.S_ISREG(lock.lstat().st_mode)
            and os.path.samestat(lock.stat(), os.fstat(9))
            and (root / ".watt-test-owner").read_bytes() == b"watt-test-v1\n",
            "expected private compat scratch and inherited lock")
    with lock.open("rb") as other:
        try:
            fcntl.flock(other, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            fcntl.flock(9, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return root
    raise ValueError("compat scratch is not locked")


def launch(directory, watt, phase, argv, timed):
    directory.mkdir(mode=0o700)
    work = directory / "tmp"
    work.mkdir(mode=0o700)
    env = dict(os.environ, LLVM_PROFILE_FILE=str(work / "%m-%p.profraw"))
    # copyBootstrap verifies the original settings and direct parent of each
    # boundary checker's own mkdtemp. Never redirect those two scratch roots.
    if phase != "boundary":
        env.update(TMPDIR=str(work), WATT_TEST_SCRATCH=str(work))
    env.pop("NODE_COMPILE_CACHE", None)
    if phase != "plain-node":
        env["WATT"] = watt
    if timed:
        # The existing timer observes just this command's waited children.
        path = directory / "time.jsonl"
        path.touch(mode=0o600, exist_ok=False)
        env["WATT_COMPAT_TIMING_FILE"] = str(path)
        argv = [sys.executable, "scripts/compat-time.py", str(path), "node", *argv]
    with (directory / "stdout").open("xb") as out, (directory / "stderr").open("xb") as err:
        return subprocess.Popen(argv, env=env, stdout=out, stderr=err,
                                start_new_session=True, pass_fds=(9,))


def unique(pairs):
    row = dict(pairs)
    require(len(row) == len(pairs), "duplicate timing field")
    return row


def retain(fd, directory, argv, rc):
    line = (directory / "time.jsonl").read_bytes()
    require(line.endswith(b"\n") and line.count(b"\n") == 1, "expected one timing record")
    row = json.loads(line, object_pairs_hook=unique)
    require(isinstance(row, dict) and row.get("argv") == argv and row.get("phase") == "node"
            and row.get("cwd") == os.getcwd(), "timing identity mismatch")
    status, sig = row["status"], row["signal"]
    require((type(status) is int and sig is None and rc == status)
            or (status is None and type(sig) is int and sig > 0 and rc == 128 + sig),
            "timing status mismatch")
    for key in ("started_ns", "elapsed_ns", "max_rss_kib", "user_seconds", "system_seconds"):
        value = row[key]
        require((type(value) is int or (key.endswith("_seconds") and type(value) is float
                                      and math.isfinite(value))) and value >= 0,
                "invalid timing measurement")
    require(os.write(fd, line) == len(line), "short timing write")


def reap(child):
    # Hold the leader's PID until the last group signal. Also wait for any
    # helpers orphaned by a failed checker, adopted via PR_SET_CHILD_SUBREAPER.
    try:
        os.killpg(child.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    _, status, _ = os.wait4(child.pid, 0)
    child.returncode = os.waitstatus_to_exitcode(status)
    try:
        while True:
            os.waitpid(-child.pid, 0)
    except ChildProcessError:
        pass
    return child.returncode if child.returncode >= 0 else 128 - child.returncode


def run(root, jobs, watt, count, fd):
    active, results = {}, {}
    failed = index = 0
    try:
        while not stop and not failed and (active or index < len(jobs)):
            for i, child in list(active.items()):
                if os.waitid(os.P_PID, child.pid, os.WEXITED | os.WNOHANG | os.WNOWAIT):
                    results[i] = failed = reap(active.pop(i))
                    if failed:
                        break
            while not stop and not failed and len(active) < count and index < len(jobs):
                active[index] = launch(root / str(index), watt, *jobs[index], fd is not None)
                index += 1
            if active and not (failed or stop):
                time.sleep(.02)
    finally:
        if active:
            for child in active.values():
                try:
                    os.killpg(child.pid, stop or signal.SIGTERM)
                except ProcessLookupError:
                    pass
            time.sleep(.25)
            for i, child in active.items():
                results[i] = reap(child)
    for i in range(index):
        directory = root / str(i)
        for channel in ("stdout", "stderr"):
            with (directory / channel).open("rb") as source:
                shutil.copyfileobj(source, getattr(sys, channel).buffer)
        if fd is not None:
            try:
                retain(fd, directory, jobs[i][1], results[i])
            except (KeyError, OSError, ValueError) as error:
                print(f"compat timing job {i + 1}: {error}", file=sys.stderr)
                failed = failed or 2
    return 128 + stop if stop else failed


def main():
    count = slots()
    if sys.argv[1:] == ["--check"]:
        return 0
    require(len(sys.argv) == 2, "expected the WATT executable")
    data = sys.stdin.buffer.read()
    require(data.endswith(b"\0"), "truncated batch")
    jobs = batch([os.fsdecode(arg) for arg in data[:-1].split(b"\0")])
    for sig in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, interrupt)
    if ctypes.CDLL(None, use_errno=True).prctl(36, 1, 0, 0, 0):
        raise OSError(ctypes.get_errno(), "cannot supervise compat children")
    with tempfile.TemporaryDirectory(dir=scratch(), prefix="jobs-") as root:
        path = os.environ.get("WATT_COMPAT_TIMING_FILE")
        if not path:
            return run(Path(root), jobs, sys.argv[1], count, None)
        require(os.path.isabs(path), "expected absolute timing file")
        fd = os.open(path, os.O_APPEND | os.O_WRONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        try:
            info = os.fstat(fd)
            require(stat.S_ISREG(info.st_mode) and info.st_uid == os.getuid()
                    and info.st_mode & 0o077 == 0, "expected private timing file")
            return run(Path(root), jobs, sys.argv[1], count, fd)
        finally:
            os.close(fd)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (KeyError, OSError, ValueError, StopIteration) as error:
        print(f"compat jobs: {error}", file=sys.stderr)
        sys.exit(2)
