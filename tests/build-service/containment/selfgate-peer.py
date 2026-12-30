"""One real self-gate per invocation under a preauthorized broker controller.

No broker lease, publication or retirement. The caller pins this file, the
sibling broker-run.py and both tools, runs the reference and checks LLVM schemas.
"""
import hashlib
import json
import os
from pathlib import Path
import re
import socket
import stat
import struct
import subprocess
import time

# The launcher injects its pinned broker implementation and the exact
# affinity and ceilings derived from the approved coverage reservation.
require, save, identity, mount = (B[name] for name in ("require", "save", "identity", "mount"))
CLOCK = time.monotonic_ns
LIFETIME_MS = 10_000


def pin(path):
    s = path.stat()
    return [s.st_dev, s.st_ino, s.st_mode, s.st_uid, s.st_nlink, s.st_size, s.st_mtime_ns, s.st_ctime_ns]


def sha(data):
    return hashlib.sha256(data).hexdigest()


def profile(folder, pid):
    files = list(folder.iterdir())
    require(len(files) == 1, "expected exactly one raw profile")
    path = files[0]
    match = re.fullmatch(r"([0-9]+_[0-9]+)-([1-9][0-9]*)\.profraw", path.name)
    require(match and int(match[2]) == pid, "profile PID mismatch")
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW), "rb") as stream:
        m = os.fstat(stream.fileno())
        require(stat.S_ISREG(m.st_mode) and m.st_uid == os.getuid() and m.st_nlink == 1
                and m.st_size >= 64 and stream.read(8) == bytes.fromhex("8172666f72706cff"),
                "invalid raw profile")
        stream.seek(0)
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
        proof = [m.st_dev, m.st_ino, m.st_mode, m.st_uid, m.st_nlink, m.st_size, m.st_mtime_ns, m.st_ctime_ns]
        require(not path.is_symlink() and pin(path) == proof == pin(Path(f"/proc/self/fd/{stream.fileno()}")),
                "profile identity changed")
    return dict(path=str(path.relative_to(folder.parent)), module=match[1], pid=pid,
                sha256=digest, metadata=proof)


def run(root, cli, digest, instrumented, reference):
    return _run(root, cli, digest, instrumented, reference, False)


def run_extra(root, cli, digest, instrumented, reference, *, job_extra=False):
    return _run(root, cli, digest, instrumented, reference, True, job_extra)


def _run(root, cli, digest, instrumented, reference, extra, job_extra=False):
    start = CLOCK()
    require(root.resolve(strict=True) == root and "%" not in str(root)
            and root.stat().st_uid == os.getuid() and stat.S_IMODE(root.stat().st_mode) == 0o700
            and not any(root.iterdir()), "fresh private case root required")
    require(type(instrumented) is bool and type(reference) is bytes and reference.startswith(b"\0asm"),
            "invalid role or reference")
    image = pin(cli)
    B["verify_tools"]({"WATT_BUILD_CLI": str(cli), "WATT_BUILD_CLI_SHA256": digest},
                      root, ("WATT_BUILD_CLI",))
    membership = Path("/proc/self/cgroup").read_text()
    require(re.fullmatch(r"0::/[^\n]+/watt-generation-[a-zA-Z0-9-]+\.service\n", membership),
            "not a generation controller")
    unit = B["CGROUP"] / membership[4:].rstrip("\n")
    invocation = os.environ["INVOCATION_ID"]
    require(re.fullmatch(r"[a-fA-F0-9]{32}", invocation) and int(invocation, 16), "invalid invocation")
    unit_id = identity(unit)
    unit_mount = mount(unit)
    namespace = identity(Path("/proc/self/ns/mnt"))
    work, profiles, raw, worker_raw = (root / n for n in ("gate-work", "gate-profiles", "raw", "worker-raw"))
    roots = {}
    for folder in (work, profiles, raw, worker_raw, work / "input"):
        folder.mkdir(mode=0o700)
        roots[folder] = identity(folder)
    source = work / "input/accept.watt"
    save(source, B["ACCEPT"])
    source.chmod(0o400)
    source_id = pin(source)
    worker_extra = extra and instrumented and not job_extra
    trap = (worker_raw if worker_extra else profiles) / "extra"
    if extra:
        save(trap, b"unexpected file\n")
        trap_id = pin(trap)
    env = dict(INVOCATION_ID=invocation, WATT_GENERATION_PARENT=str(os.getpid()),
               WATT_GENERATION_UNIT=unit.name, WATT_GENERATION_RUNTIME_MS=str(LIFETIME_MS),
               LLVM_PROFILE_FILE=str(raw / "%m-%p.profraw"), RAYON_NUM_THREADS="1")
    argv = [str(cli), "--watt-generation-gate"]

    def verify(pid):
        proc = Path("/proc") / str(pid)
        require((proc / "cgroup").read_text() == membership and os.sched_getaffinity(pid) == {CPU}
                and identity(proc / "ns/mnt") == namespace and identity(unit) == unit_id
                and mount(unit) == unit_mount == mount(B["CGROUP"])
                and {k: (unit / k).read_text().strip() for k in CONTROLS} == CONTROLS,
                "generation containment changed")
        require(pin(cli) == image and all(identity(p) == i and p.resolve() == p
                and mount(p) == mount(root) for p, i in roots.items()), "image or case roots changed")
        if pid != os.getpid():
            leaf = proc / "root" / unit.relative_to("/")
            require(pin(proc / "exe") == image and identity(leaf) == unit_id and mount(leaf) == unit_mount
                    and (proc / "cmdline").read_bytes() == b"\0".join(map(os.fsencode, argv)) + b"\0"
                    and identity(proc / "cwd") == roots[work], "wrong generation image, command or leaf")

    verify(os.getpid())
    save(root / "identity.json", dict(unit=str(unit), invocation=invocation, identity=unit_id,
         mount=unit_mount, namespace=namespace, controls=CONTROLS, parent=os.getpid(), image=image,
         argv=argv, sha256=digest, instrumented=instrumented, extra=extra, runtime_ms=LIFETIME_MS,
         extra_path=str(trap.relative_to(root)) if extra else None,
         roots={str(p): i for p, i in roots.items()}, reference_sha256=sha(reference)))
    with (root / "events.jsonl").open("x") as log, socket.socket(socket.AF_UNIX) as listener:
        def mark(event, **fields):
            now = CLOCK()
            print(json.dumps(dict(event=event, ns=now, elapsed_ns=now-start, **fields),
                             sort_keys=True), file=log, flush=True)

        listener.bind("\0" + unit.name)
        listener.listen(1)
        listener.settimeout(15)
        mark("before_popen")
        launched = CLOCK()
        proc = subprocess.Popen(argv, cwd=work, env=env, stdin=subprocess.DEVNULL,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        try:
            mark("popen", pid=proc.pid)
            channel, _ = listener.accept()
            with channel:
                channel.settimeout(15)

                def exact(count):
                    data = bytearray()
                    while len(data) < count:
                        chunk = channel.recv(count-len(data))
                        require(chunk, "truncated gate handshake")
                        data.extend(chunk)
                    return bytes(data)

                def eof():
                    with channel.makefile("rb") as stream:
                        frame = stream.read(131073)
                    require(len(frame) <= 131072, "excessive frame or missing EOF")
                    mark("frame_eof", size=len(frame), sha256=sha(frame))
                    return frame

                peer = struct.unpack("3i", channel.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED,
                                                            struct.calcsize("3i")))
                require(peer == (proc.pid, os.getuid(), os.getgid()), "wrong generation peer")
                require(exact(32) == invocation.encode(), "wrong gate invocation")
                mark("peer", credentials=peer, invocation=invocation)
                verify(proc.pid)
                request = B["gate_request"](unit, invocation, proc.pid, work, profiles, digest)
                save(root / "gate-request.bin", request)
                channel.sendall(b"\x03" + struct.pack("<I", len(request)) + request)
                mark("sent", request_sha256=sha(request))
                tag = exact(1)
                mark("reply", tag=tag.hex())
                child = None
                if tag == b"\0":
                    frame = tag + eof()
                    save(root / "refusal.bin", frame)
                    reason = (b"gated build verify worker and materialized sources: unexpected gate coverage producer"
                              if worker_extra else
                              b"gated build validate plan: unexpected producer in uninstrumented build")
                    require(extra and frame == tag + struct.pack("<H", len(reason)) + reason,
                            f"unexpected refusal: {frame[:515]!r}")
                    mark("refused", reason=reason.decode())
                else:
                    require(not extra and tag == b"\x01", "unexpected gate readiness")
                    seal = hashlib.sha256(b"watt-gated-build-v1\0" + request).digest()
                    ready = tag + exact(32)
                    require(ready == b"\x01" + seal, "wrong readiness seal")
                    verify(proc.pid)
                    require(not any(profiles.iterdir()) and not any(worker_raw.iterdir()),
                            "unexpected pre-dispatch producer")
                    mark("ready_checked", seal=seal.hex())
                    channel.sendall(struct.pack("<Q", LIFETIME_MS * 1_000_000) + b"\x01")
                    mark("GO", grant_ns=LIFETIME_MS * 1_000_000)
                    frame = eof()
                    save(root / "gate-result.bin", frame)
                    require(frame[:1] == b"\x02", f"unexpected gate outcome: {frame[:515]!r}")
                    child = B["gate_frame"](frame, request, reference)
                    require(child not in (proc.pid, os.getpid()) and not Path(f"/proc/{child}").exists(),
                            "gate did not reap compiler child")
                    mark("receipt", child_pid=child, child_exit=0, module_sha256=sha(reference))
                    save(root / "ready.bin", ready)
        finally:
            expired = False
            try:
                out, err = proc.communicate(timeout=max(1, 25-(CLOCK()-launched)/1e9))
            except subprocess.TimeoutExpired:
                expired = True
                proc.kill()
                out, err = proc.communicate(timeout=5)
            mark("reaped_output_eof", pid=proc.pid, status=proc.returncode, expired=expired,
                 runtime_ns=CLOCK()-launched)
            save(root / "gate.stdout", out)
            save(root / "gate.stderr", err)
            save(root / "exit.json", dict(pid=proc.pid, status=proc.returncode, expired=expired))
            os.fsync(log.fileno())
            require(not expired, "gate did not exit within controller limit")

    verify(os.getpid())
    require(B["digest"](cli) == digest, "changed CLI after exit")
    require(not out and proc.returncode == (2 if extra else 0)
            and (err == b"error: " + reason.split(b": ", 1)[1] + b"\n" if extra else not err), f"unexpected gate exit or output: {err[:512]!r}")
    require(pin(source) == source_id and source.read_bytes() == B["ACCEPT"]
            and set(source.parent.iterdir()) == {source}, "source changed")
    result = work / "result.wasm"
    require(set(work.iterdir()) == ({work / "input"} if extra else {work / "input", result}),
            "unexpected work product")
    if extra:
        require(pin(trap) == trap_id and trap.read_bytes() == b"unexpected file\n", "extra file changed")
    else:
        require(not result.is_symlink() and result.stat().st_nlink == 1
                and result.read_bytes() == reference, "different output on disk")
    records = {}
    if instrumented:
        records["gate"] = profile(raw, proc.pid)
        if not extra:
            records["worker"] = profile(worker_raw, child)
            require(records["gate"]["module"] == records["worker"]["module"], "different raw modules")
    expected = {root / row["path"] for row in records.values()}
    require(set(root.rglob("*.profraw")) == expected, "unexpected profile producer")
    if extra:
        expected.add(trap)
    require(set(raw.iterdir()) | set(worker_raw.iterdir()) | set(profiles.iterdir()) == expected,
            "unexpected profile directory contents")
    save(root / "raw.json", records)
    verified = dict(event="refused" if extra else "verified", gate_pid=proc.pid, child_pid=child,
                    sha256=digest, module_sha256=None if extra else sha(reference), elapsed_ns=CLOCK()-start)
    for name in ("gate", "worker"):
        verified[name + "_raw"] = records.get(name, {}).get("path")
        verified[name + "_raw_sha256"] = records.get(name, {}).get("sha256")
    save(root / "verified.json", verified)
    return verified
