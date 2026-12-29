"""Collect only the two restrictive-umask unit children after authenticated exit.

The caller verifies the exact child executions and waits, and supplies the
leader's independently measured module and size. Never make a job directory
or a journal more permissive. Only owner read is added to the two raw inodes.
"""
from contextlib import contextmanager, ExitStack
import hashlib
import json
import os
from pathlib import Path
import re
import stat

CASES = frozenset({
    "build_jobs::admission::tests::restrictive_umask_preserves_cancelled_ledger_and_next_ticket",
    "build_jobs::journal::tests::restrictive_umask_does_not_publish_an_unusable_journal",
})
PREFIX = "group-watt-0"
RAW_MAGIC = bytes.fromhex("8172666f72706cff")
FIELDS = ("mode", "uid", "dev", "ino", "nlink", "size", "mtime_ns", "ctime_ns", "atime_ns")


def require(ok, message):
    if not ok:
        raise ValueError(message)


def names(prefix, module, expected, size):
    require(prefix == PREFIX and isinstance(module, str) and re.fullmatch(r"[0-9]+_[0-9]+", module)
            and type(size) is int and size >= 64 and type(expected) is dict and len(expected) == 2
            and all(type(pid) is int and pid > 0 and isinstance(case, str) for pid, case in expected.items())
            and set(expected.values()) == CASES, "unexpected restrictive profile inventory")
    return {f"{PREFIX}-{module}-{pid}.profraw": pid for pid in sorted(expected)}


def metadata(st):
    return {key: stat.S_IMODE(st.st_mode) if key == "mode" else getattr(st, "st_" + key)
            for key in FIELDS}


def directory(work, fd):
    st = os.fstat(fd)
    require(work.is_absolute() and work.resolve(strict=True) == work and stat.S_ISDIR(st.st_mode)
            and st.st_uid == os.getuid() == os.geteuid() and stat.S_IMODE(st.st_mode) == 0o700
            and os.path.samestat(st, work.lstat()), "expected original private coverage directory")
    return st.st_dev


def inventory(folder, targets, before):
    # Other shard groups can still be writing in this directory. They may
    # never supply one of these PIDs or another inaccessible raw file.
    unreadable = set()
    for name in os.listdir(folder):
        if not name.endswith(".profraw"):
            continue
        st = os.stat(name, dir_fd=folder, follow_symlinks=False)
        if not st.st_mode & stat.S_IRUSR:
            unreadable.add(name)
        if name.endswith(tuple(f"-{pid}.profraw" for pid in targets.values())):
            require(name in targets, "ambiguous restrictive profile PID")
    require(unreadable == (set(targets) if before else set()), "unexpected unreadable raw profiles")


def check(work, folder, name, pin, size, mode):
    device = directory(work, folder)
    st = os.fstat(pin)
    listed = os.stat(name, dir_fd=folder, follow_symlinks=False)
    require(stat.S_ISREG(st.st_mode) and st.st_uid == os.getuid() and st.st_dev == device
            and st.st_nlink == 1 and stat.S_IMODE(st.st_mode) == mode and st.st_size == size
            and metadata(st) == metadata(listed), "restrictive raw profile changed or untrusted")
    return metadata(st)


def restore(pin, original):
    # Even if the directory entry was replaced, revoke only our read grant
    # on the original, still private inode. O_PATH itself cannot be fchmod'd.
    fd = os.open(f"/proc/self/fd/{pin}", os.O_RDONLY | os.O_NONBLOCK | os.O_CLOEXEC)
    try:
        st = os.fstat(fd)
        require(os.path.samestat(st, os.fstat(pin)) and stat.S_ISREG(st.st_mode)
                and (st.st_dev, st.st_ino) == (original["dev"], original["ino"])
                and st.st_uid == original["uid"] == os.getuid() == os.geteuid()
                and st.st_nlink == 1 and stat.S_IMODE(st.st_mode) == 0o400,
                "unsafe restrictive profile rollback")
        os.fchmod(fd, 0)
        require(stat.S_IMODE(os.fstat(fd).st_mode) == 0, "restrictive profile rollback failed")
    finally:
        os.close(fd)


@contextmanager
def pinned(work, targets, size, before, changed=()):
    with ExitStack() as stack:
        folder = os.open(work, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
        stack.callback(os.close, folder)
        directory(work, folder)
        inventory(folder, targets, before)
        files = {}
        # Check both names before changing either mode. O_PATH also pins
        # an unexpected symlink itself so it can be rejected without a read.
        for name in targets:
            fd = os.open(name, os.O_PATH | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=folder)
            stack.callback(os.close, fd)
            files[name] = fd, check(work, folder, name, fd, size, 0 if before else 0o400)
        try:
            yield folder, files
            inventory(folder, targets, False)
            directory(work, folder)
        except BaseException as failure:
            # Keep all pins open through the final inventory. A failed
            # rollback of either inode must still allow the other attempt.
            for pin, original in reversed(changed):
                try:
                    restore(pin, original)
                except (OSError, ValueError) as error:
                    failure.add_note(f"restrictive profile rollback failed: {error}")
            raise


def transition(original, final):
    require(all(type(row) is dict and row.keys() == set(FIELDS)
                and all(type(value) is int for value in row.values()) for row in (original, final))
            and original["mode"] == 0 and final["mode"] == 0o400
            and dict(original, mode=0o400, ctime_ns=final["ctime_ns"]) == final,
            "unexpected restrictive profile permission transition")


def read_profile(work, folder, name, pin, size, final):
    # Reopen the pinned inode. O_NOATIME avoids changing our own evidence.
    fd = os.open(f"/proc/self/fd/{pin}", os.O_RDONLY | os.O_NONBLOCK | os.O_CLOEXEC | os.O_NOATIME)
    with os.fdopen(fd, "rb") as stream:
        require(metadata(os.fstat(fd)) == final and stream.read(8) == RAW_MAGIC,
                "invalid restrictive raw profile header or inode")
        stream.seek(0)
        sha = hashlib.file_digest(stream, "sha256").hexdigest()
        require(metadata(os.fstat(fd)) == check(work, folder, name, pin, size, 0o400) == final,
                "restrictive raw profile changed during read")
        return sha


def normalize(work: Path, prefix: str, module: str, expected: dict[int, str], expected_size: int) -> list[dict]:
    targets = names(prefix, module, expected, expected_size)
    receipts = []
    changed = []
    with pinned(work, targets, expected_size, True, changed) as (folder, files):
        for name, pid in targets.items():
            pin, original = files[name]
            require(check(work, folder, name, pin, expected_size, 0) == original,
                    "restrictive raw profile changed before collection")
            # chmod on an O_PATH fd itself fails. Follow only the kernel's
            # reference to that descriptor, never the mutable directory name.
            os.chmod(f"/proc/self/fd/{pin}", 0o400)
            changed.append((pin, original))
            final = check(work, folder, name, pin, expected_size, 0o400)
            transition(original, final)
            sha = read_profile(work, folder, name, pin, expected_size, final)
            receipts.append(dict(id=name, module=module, pid=pid, case=expected[pid],
                                 bytes=expected_size, sha256=sha, original=original, final=final))
        for row in receipts:
            name = row["id"]
            require(check(work, folder, name, files[name][0], expected_size, 0o400) == row["final"],
                    "restrictive raw profile changed after collection")
    return receipts


def verify(work: Path, receipts: list[dict], records: list[dict]) -> None:
    require(type(receipts) is list and len(receipts) == 2 and type(records) is list
            and all(type(r) is dict and r.keys() == {
                "id", "module", "pid", "case", "bytes", "sha256", "original", "final"
            } and type(r["pid"]) is int for r in receipts), "invalid restrictive profile receipts")
    size, module = receipts[0]["bytes"], receipts[0]["module"]
    targets = names(PREFIX, module, {row["pid"]: row["case"] for row in receipts}, size)
    with pinned(work, targets, size, False) as (folder, files):
        for row, (name, pid) in zip(receipts, targets.items(), strict=True):
            require(row["id"] == name and row["pid"] == pid and row["module"] == module
                    and row["bytes"] == size and type(row["bytes"]) is int, "wrong restrictive profile")
            transition(row["original"], row["final"])
            pin, current = files[name]
            # Subsequent LLVM reads may legitimately update atime.
            require(dict(row["final"], atime_ns=current["atime_ns"]) == current,
                    "restrictive profile identity changed")
            sha = read_profile(work, folder, name, pin, size, current)
            matches = [r for r in records if r["id"] == name or r["pid"] == pid]
            require(row["sha256"] == sha and matches == [dict(id=name, module=module, pid=pid,
                    bytes=size, sha256=sha)], "restrictive profile differs from ordinary raw record")
        for name, (pin, current) in files.items():
            require(check(work, folder, name, pin, size, 0o400) == current,
                    "restrictive raw profile changed after replay")


def needed(kind, selected):
    cases = CASES.intersection(selected)
    require(not cases or (kind == "watt" and cases == CASES), "incomplete restrictive test group")
    return bool(cases)


def trace(work, command):
    # strace follows forks until every tracee exits. The watchdog still
    # terminates the entire group on cancellation, including the tracer.
    folder = work / "owner-trace"
    folder.mkdir(mode=0o700)
    return ["strace", "-ff", "--kill-on-exit", "-s", "4096", "-e",
            "trace=execve,execveat,open,openat,openat2,clone,clone3,fork,vfork,wait4,umask",
            "-o", str(folder / "trace"), *map(str, command)]


def trace_bytes(path):
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as stream:
        fd = stream.fileno()
        st = os.fstat(fd)
        require(stat.S_ISREG(st.st_mode) and st.st_uid == os.getuid() and st.st_nlink == 1
                and os.path.samestat(st, path.lstat()), "invalid unit trace member")
        data = stream.read()
        current = metadata(os.fstat(fd))
        require(dict(metadata(st), atime_ns=current["atime_ns"]) == current == metadata(path.lstat())
                and len(data) == st.st_size, "changed unit trace member")
        return data


def proof(work, command, module):
    """Recover the libtest leader and both self-execs, never a PID from a filename alone."""
    folder = work / "owner-trace"
    require(folder.resolve(strict=True) == folder and folder.is_dir()
            and folder.stat().st_uid == os.getuid() and stat.S_IMODE(folder.stat().st_mode) == 0o700,
            "wrong unit trace directory")
    argv = list(map(str, command))
    binary = argv[0]
    leaders, children, created, waited, writers, hashes = [], {}, {}, {}, {}, {}
    for path in sorted(folder.iterdir()):
        require(re.fullmatch(r"trace\.[1-9][0-9]*", path.name), "invalid unit trace name")
        pid = int(path.suffix[1:])
        data = trace_bytes(path)
        hashes[path.name] = hashlib.sha256(data).hexdigest()
        lines = data.decode("ascii").splitlines()
        require(lines and re.fullmatch(r"\+\+\+ (exited with \d+|killed by SIG[A-Z0-9]+(?: \(core dumped\))?) \+\+\+",
                                       lines[-1]), "unit trace without a terminal event")
        execs, masks = [], []
        for i, line in enumerate(lines):
            if line.startswith("execveat(") and re.search(r"= 0$", line):
                raise ValueError("unexpected unit execveat")
            match = re.fullmatch(r'execve\("([^"\\]+)", (\[.*\]), .*\)\s+= 0', line)
            if match:
                execs.append((i, match[1], match[2]))
            if re.fullmatch(r"umask\(0777\)\s+= 0[0-7]*", line):
                masks.append(i)
            spawn = re.fullmatch(r"(?:clone3?|v?fork)\(.*\)\s+= ([1-9][0-9]*)", line)
            if spawn:
                child = int(spawn[1])
                require(child not in created, "duplicate traced task")
                created[child] = (pid, i, "CLONE_THREAD" in line)
            reap = re.fullmatch(r"wait4\(([1-9][0-9]*), \[\{WIFEXITED\(s\) && WEXITSTATUS\(s\) == 0\}\], "
                                r"(?:0|WNOHANG), NULL\)\s+= \1", line)
            if reap:
                waited.setdefault(int(reap[1]), []).append((pid, i))
            if (line.startswith(("open(", "openat(", "openat2(")) and
                    re.search(r"\bO_(?:WRONLY|RDWR)\b", line) and re.search(r"\)\s+= [0-9]+$", line)):
                for name in re.findall(r'"([^"\\]+\.profraw)"', line):
                    writers.setdefault(name, []).append((pid, i))
        if not execs or execs[-1][1] != binary:
            continue
        if len(execs) == 1 and execs[0][2] == json.dumps(argv):
            require(lines[-1] == "+++ exited with 0 +++", "unit leader failed")
            leaders.append(pid)
            continue
        for case in CASES:
            args = [binary, "--exact", case]
            if execs[-1][2] != json.dumps(args):
                continue
            label = "watt-ledger-umask" if "::admission::" in case else "watt-journal-umask"
            shell = ["/bin/sh", "-c", 'umask 777; exec "$@"', label, *args]
            require(len(execs) == 2 and execs[0][1:] == ("/bin/sh", json.dumps(shell))
                    and len(masks) == 1 and execs[0][0] < masks[0] < execs[1][0]
                    and lines[-1] == "+++ exited with 0 +++", "wrong restrictive child execution")
            children[pid] = (case, execs[1][0])
    require(len(leaders) == 1, "ambiguous unit leader")
    leader = leaders[0]
    require(leader not in created and {f"trace.{p}" for p in (leader, *created)} == hashes.keys()
            and hashes.keys() == {p.name for p in folder.iterdir()}, "incomplete traced process tree")
    for tid in created:
        seen = set()
        while tid != leader:
            require(tid in created and tid not in seen, "disconnected traced process")
            seen.add(tid)
            tid = created[tid][0]
    expected = {pid: pair[0] for pid, pair in children.items()}
    for name, pid in names(PREFIX, module, expected, 64).items():
        parent, birth, thread = created.get(pid, (None, None, None))
        wait = waited.get(pid, [])
        require(parent and not thread and len(wait) == 1 and wait[0][0] == parent
                and wait[0][1] > birth, "missing parent reap of restrictive child")
        require(parent == leader or (parent in created and created[parent][0] == leader
                                     and created[parent][2]), "wrong restrictive parent")
        opened = writers.get(str(work / name), [])
        require(opened and all(tid == pid and i > children[pid][1] for tid, i in opened),
                "missing unique restrictive writer")
    return leader, expected, hashlib.sha256(json.dumps(hashes, sort_keys=True).encode()).hexdigest()
