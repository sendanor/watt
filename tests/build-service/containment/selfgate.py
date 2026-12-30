"""Run the five real CLI gate cases under the existing broker approval.

Only the joint coverage driver calls launch. The command-line entry below is
the transient unit's controller, with a pinned request and directory handoff.
"""
import hashlib
import json
import os
from pathlib import Path
import re
import signal
import stat
import subprocess
import sys
import time
import types
import uuid

HERE = Path(__file__).absolute().parent
BROKER = HERE / "broker-run.py"
PEER = HERE / "selfgate-peer.py"
CASES = (("a", "normal", False), ("b", "instrumented", False),
         ("c", "normal", True), ("d", "instrumented", True), ("e", "instrumented", True))


def check(ok, why):
    if not ok:
        raise ValueError(why)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def save(path, data):
    raw = (json.dumps(data, sort_keys=True) + "\n").encode()
    with path.open("xb") as f:
        f.write(raw)
        f.flush()
        os.fsync(f.fileno())
    return sha(raw)


def ident(path):
    s = path.stat()
    return [s.st_dev, s.st_ino]


def mount_fd(fd):
    info = Path(f"/proc/self/fdinfo/{fd}").read_text()
    value, = re.findall(r"^mnt_id:\s+(\d+)$", info, re.M)
    return int(value)


def mount(path):
    fd = os.open(path, os.O_PATH | os.O_NOFOLLOW)
    try:
        return mount_fd(fd)
    finally:
        os.close(fd)


def directory(path, empty=False):
    m = path.lstat()
    check(path.is_absolute() and path.resolve(strict=True) == path and stat.S_ISDIR(m.st_mode)
          and m.st_uid == os.getuid() and stat.S_IMODE(m.st_mode) == 0o700
          and (not empty or not any(path.iterdir())), f"unsafe directory {path}")
    return [*ident(path), mount(path)]


def read(path, mode="data"):
    check(path.is_absolute() and path.resolve(strict=True) == path, f"noncanonical {path}")

    def stamp(m):
        return [m.st_dev, m.st_ino, m.st_mode, m.st_uid, m.st_size, m.st_mtime_ns, m.st_ctime_ns]

    m = path.lstat()
    check(stat.S_ISREG(m.st_mode) and m.st_uid in (0, os.getuid()) and not m.st_mode & 0o6022,
          f"unsafe input {path}")
    if mode == "cli":
        check(stat.S_IMODE(m.st_mode) == 0o500 and m.st_nlink == 1 and m.st_uid == os.getuid(),
              f"unsealed {path}")
    if mode == "tool":
        check(m.st_mode & 0o111, f"not executable {path}")
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as f:
        check(stamp(os.fstat(f.fileno())) == stamp(m), "input changed opening")
        mid = mount_fd(f.fileno())
        if mode == "data":
            check(m.st_size <= 4 << 20, "oversize metadata")
            buf = f.read()
            digest = sha(buf)
        else:
            buf = None
            digest = hashlib.file_digest(f, "sha256").hexdigest()
        check(stamp(os.fstat(f.fileno())) == stamp(m) == stamp(path.lstat())
              and mid == mount(path), "input drift")
    return dict(path=str(path), identity=stamp(m), mount=mid, sha256=digest), buf


def unique(pairs):
    check(len(dict(pairs)) == len(pairs), "duplicate JSON key")
    return dict(pairs)


def load(path):
    return json.loads(read(path)[1], object_pairs_hook=unique)


# Source identity comes from the same reviewed tree as coverage-broker.
# Keep the loaded protocol and ceiling implementation tied to those bytes.
BROKER_RECORD, BROKER_SOURCE = read(BROKER)
B = {"__name__": "broker_helper", "__file__": str(BROKER)}
exec(compile(BROKER_SOURCE, str(BROKER), "exec"), B)
CG = B["CGROUP"]


def limits(cpu):
    quota = B["controller_quota"](cpu, True)
    return {"cpu.max": f"{quota} 100000", "memory.max": str(B["MEMORY"]),
            "memory.swap.max": "0", "pids.max": str(B["TASKS"])}


def check_approval(inputs):
    # coverage-broker.approval has already validated the source tree, trust,
    # CPU reservation and tools. Re-bind the exact file and selected values.
    path = Path(os.environ["WATT_COVERAGE_BROKER_PLAN"])
    check(path.is_absolute() and path.resolve(strict=True) == path and path.is_file(),
          "expected canonical broker approval")
    raw = path.read_bytes()
    check(sha(raw) == inputs["approval_sha256"] == os.environ["WATT_COVERAGE_BROKER_PLAN_SHA256"],
          "broker approval digest differs")
    plan = json.loads(raw, object_pairs_hook=unique)
    check(plan["storage"] == "trusted-cooperative" and plan["trust"] == "cooperative-user-manager"
          and type(inputs["cpu"]) is int and inputs["cpu"] == plan["cpu"]
          and type(inputs["floor"]) is int and inputs["floor"] == plan["free_floor_bytes"]
          and os.sched_getaffinity(0) == {inputs["cpu"]}, "unexpected broker reservation")
    for role, name in (("normal", "WATT_BUILD_CLI"), ("systemd_run", "WATT_SYSTEMD_RUN")):
        check(inputs[role] == plan["tools"][name]
              and inputs[role + "_sha256"] == plan["tools"][name + "_SHA256"],
              f"unexpected approved tool {name}")


def snapshot(root, config):
    records = {}
    records["inputs"], data = read(root / "inputs.json")
    pins = json.loads(data, object_pairs_hook=unique)
    paths = ("normal", "instrumented", "reference", "systemd_run")
    check(set(pins) == set(paths) | {k + "_sha256" for k in paths} | {"cpu", "floor", "approval_sha256"}
          and all(pins[k] == config[k] for k in ("cpu", "floor", "approval_sha256"))
          and pins["normal_sha256"] != pins["instrumented_sha256"], "wrong pins")
    records["launch"], _ = read(HERE / "selfgate.py")
    records["python"], _ = read(Path("/proc/self/exe").resolve(strict=True), "tool")
    data = {}
    for name in paths:
        path = Path(pins[name])
        kind = "cli" if name in paths[:2] else "tool" if name == "systemd_run" else "data"
        records[name], data[name] = read(path, kind)
        check(records[name]["sha256"] == pins[name + "_sha256"], f"changed {name}")
        if name != "systemd_run":
            check(records[name]["mount"] == mount(root), f"wrong mount {name}")
    records["broker"], _ = read(BROKER)
    records["peer"], data["peer"] = read(PEER)
    check(records["broker"] == BROKER_RECORD and
          records["peer"]["mount"] == records["broker"]["mount"] == mount(root),
          "changed broker source or cross-mount fixture")
    check(data["reference"].startswith(b"\x00asm\x01\x00\x00\x00"), "expected reference module")
    return records, data


def handoff(root):
    m = root.lstat()
    return dict(path=str(root), identity=[m.st_dev, m.st_ino, m.st_mode, m.st_uid, m.st_size,
                                         m.st_mtime_ns, m.st_ctime_ns])


def view(root, records):
    check(CG.resolve(strict=True) == CG, "noncanonical cgroup root")
    return dict(namespace=ident(Path("/proc/self/ns/mnt")), root=directory(root),
                cgroup=[*ident(CG), mount(CG)], files={k:v["mount"] for k, v in records.items()})


def correspondence(outer, inner, original, current):
    check(original.keys() == current.keys(), "different tool inventory")
    for k in original:
        check(dict(original[k], mount=current[k]["mount"]) == current[k], f"changed input {k}")
    check(outer["root"][:2] == inner["root"][:2] and outer["cgroup"][:2] == inner["cgroup"][:2],
          "different root or cgroup filesystem")
    if outer["namespace"] == inner["namespace"]:
        check(outer == inner, "same-namespace mount drift")

    def groups(v):
        return dict(v["files"], root=v["root"][2], cgroup=v["cgroup"][2])

    left, right = groups(outer), groups(inner)
    check(left.keys() == right.keys(), "different mount inventory")
    pairs = sorted(set((left[k], right[k]) for k in left))
    check(len(set(left.values())) == len(pairs) == len(set(right.values())),
          "mount groups split or merged")
    return [list(pair) for pair in pairs]


def live(root, request, mounts):
    check(Path.cwd() == root, "controller cwd differs")
    check(directory(root) == mounts["inner"]["root"], "controller root changed")
    check(os.sched_getaffinity(0) == {request["cpu"]}, "controller affinity changed")
    check(ident(Path("/proc/self/ns/mnt")) == mounts["inner"]["namespace"] and
          [*ident(CG), mount(CG)] == mounts["inner"]["cgroup"], "controller mount drift")
    member = Path("/proc/self/cgroup").read_text().strip()
    check(member.startswith("0::/") and "\n" not in member, "not unified")
    unit = CG / member[4:]
    check(unit.is_relative_to(CG) and unit.resolve(strict=True) == unit
          and unit.name == request["unit"], "wrong generation")
    check(mount(unit) == mount(CG), "unit outside controller cgroup mount")
    iid = os.environ["INVOCATION_ID"]
    check(re.fullmatch("[0-9a-f]{32}", iid) and iid != "0" * 32, "bad invocation")
    ceilings = limits(request["cpu"])
    controls = {k:(unit / k).read_text().strip() for k in ceilings}
    check(controls == ceilings and (unit / "cgroup.procs").read_text().split() == [str(os.getpid())],
          "unexpected ceilings or other controller members")
    status = Path("/proc/self/status").read_text()
    check(re.search(r"^NoNewPrivs:\s+1$", status, re.M) and os.nice(0) >= 10,
          "controller privileges or priority")
    B["capacity"](root, request["floor"])
    return dict(unit=str(unit), identity=ident(unit), cpu=request["cpu"], invocation=iid, values=controls,
                namespace=ident(Path("/proc/self/ns/mnt")), mount=mount(root), unit_mount=mount(unit),
                controller_pid=os.getpid(), mounts=mounts)


def controller(root, expected):
    info, raw = read(root / "request.json")
    req = json.loads(raw, object_pairs_hook=unique)
    check(info["sha256"] == expected and type(req["floor"]) is int and req["floor"] > 0
          and type(req["cpu"]) is int and req["cpu"] >= 0
          and re.fullmatch(r"[a-f0-9]{64}", req["approval_sha256"])
          and req["storage"] == "trusted-cooperative"
          and re.fullmatch(r"watt-generation-1-[0-9a-f]{32}\.service", req["unit"]), "wrong request")
    # Match the entire directory stamp before the first evidence write.
    # Afterwards this directory changes as each case is created.
    before = handoff(root)
    diagnostic = dict(cwd=os.getcwd(), resolved_root=str(root.resolve(strict=True)),
                      root=before, root_mount=mount(root), namespace=ident(Path("/proc/self/ns/mnt")),
                      affinity=sorted(os.sched_getaffinity(0)), outer=req["outer"],
                      member=Path("/proc/self/cgroup").read_text().strip(),
                      invocation=os.environ.get("INVOCATION_ID"), request_sha256=expected)
    if directory(root)[:2] != req["root"][:2]:
        print(json.dumps(diagnostic, sort_keys=True), file=sys.stderr, flush=True)
        raise ValueError("wrong proof inode, no safe evidence directory")
    save(root / "preflight.json", diagnostic)
    try:
        check(sha(json.dumps(before, sort_keys=True).encode()) ==
              os.environ["WATT_HANDOFF_SHA256"], "handoff stamp changed")
        baseline, _ = snapshot(root, req)
        inner = view(root, baseline)
        save(root / "controller-mounts.json", inner)
        outer = req["outer"]
        pairs = correspondence(outer, inner, req["records"], baseline)
        mounts = dict(outer=outer, inner=inner, pairs=pairs)
        first = live(root, req, mounts)
    except Exception as error:
        save(root / "preflight-error.json", dict(kind=type(error).__name__, reason=str(error)))
        raise
    save(root / "controller.json", dict(first, free=B["capacity"](root, req["floor"])))
    results = {}
    for name, tool, extra in CASES:
        case = root / name
        case.mkdir(mode=0o700)
        caseid = directory(case, True)
        check(caseid[-1] == first["mount"], "case mount")
        records, data = snapshot(root, req)
        check(records == baseline and live(root, req, mounts) == first, "changed before trial")
        peer = types.ModuleType("peer")
        peer.__file__ = str(PEER)
        peer.B = B
        peer.CPU = req["cpu"]
        peer.CONTROLS = limits(req["cpu"])
        sys.modules["peer"] = peer
        exec(compile(data["peer"], peer.__file__, "exec"), peer.__dict__)
        check(peer.LIFETIME_MS == 10_000, "wrong generation deadline")
        run = peer.run_extra if extra else peer.run
        opts = {"job_extra": True} if name == "e" else {}
        start = time.monotonic_ns()
        save(root / f"{name}.start.json", dict(start_ns=start, free=B["capacity"](root, req["floor"]),
             directory=caseid, tool=tool, extra=extra, request_sha256=expected))
        reply = run(case, Path(records[tool]["path"]), records[tool]["sha256"],
                    tool == "instrumented", data["reference"], **opts)
        stop = time.monotonic_ns()
        check(directory(case) == caseid and live(root, req, mounts) == first, "changed after trial")
        proof, buf = read(case / "verified.json")
        check(json.loads(buf, object_pairs_hook=unique) == reply, "peer evidence mismatch")
        check(reply["sha256"] == records[tool]["sha256"], "unexpected tool receipt")
        if not extra:
            check(reply["event"] == "verified" and reply["module_sha256"] == records["reference"]["sha256"],
                  "bad positive result")
        else:
            check(reply["event"] == "refused" and reply["child_pid"] is None
                  and reply["module_sha256"] is None and reply["worker_raw"] is None,
                  "extra file did not prevent launch")
            trap = "worker-raw/extra" if name == "d" else "gate-profiles/extra"
            check(read(case / trap)[1] == b"unexpected file\n", "wrong refusal input")
        results[name] = dict(start_ns=start, stop_ns=stop, verified_sha256=proof["sha256"],
                             free=B["capacity"](root, req["floor"]), tool=tool, extra=extra)
        save(root / f"{name}.done.json", results[name])
    check(snapshot(root, req)[0] == baseline and live(root, req, mounts) == first, "final pin drift")
    save(root / "compared.json", dict(controller=first, results=results, request_sha256=expected))


def locks():
    held = []
    for fd in (7, 9):
        s = os.fstat(fd)
        details = Path(f"/proc/self/fdinfo/{fd}").read_text()
        check(stat.S_ISREG(s.st_mode) and re.search(r"^lock:\s+\d+:\s+FLOCK\s+ADVISORY\s+WRITE\s+", details, re.M),
              f"FD{fd} missing exclusive flock")
        held.append([s.st_dev, s.st_ino])
    check(held[0] != held[1], "repeated lock")
    return held


def retired(root, name, outer):
    state = load(root / "controller.json")
    path = Path(state["unit"])
    check(state["mounts"]["outer"] == outer and
          state["unit_mount"] == state["mounts"]["inner"]["cgroup"][2] and
          ident(Path("/proc/self/ns/mnt")) == outer["namespace"] and
          [*ident(CG), mount(CG)] == outer["cgroup"] and
          path.name == name and path.parent.is_relative_to(CG) and
          path.parent.resolve(strict=True) == path.parent and
          mount(path.parent) == outer["cgroup"][2], "unexpected cgroup location")
    end = time.monotonic() + 8
    while True:
        try:
            s = path.lstat()
        except FileNotFoundError:
            check(path.parent.is_dir(), "missing cgroup parent")
            return state
        check([s.st_dev, s.st_ino] == state["identity"] and time.monotonic() < end,
              "controller cgroup replaced or retained")
        time.sleep(0.05)


def dispatch(command, record):
    # Bind exec to the checked inode while preserving the operator's argv[0].
    path = Path(command[0])
    check(str(path) == record["path"], "launcher path differs")
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as stream:
        m = os.fstat(fd)
        check(stat.S_ISREG(m.st_mode) and
              [m.st_dev, m.st_ino, m.st_mode, m.st_uid, m.st_size, m.st_mtime_ns, m.st_ctime_ns]
              == record["identity"] and mount_fd(fd) == record["mount"]
              and hashlib.file_digest(stream, "sha256").hexdigest() == record["sha256"]
              and path.resolve(strict=True) == path and os.path.samestat(path.lstat(), m),
              "systemd-run changed at dispatch")
        # Never kill the waiting client in lieu of draining the actual unit.
        with subprocess.Popen(command, executable=f"/proc/self/fd/{fd}",
                              stdin=subprocess.DEVNULL, pass_fds=(7, 9, fd),
                              env={"XDG_RUNTIME_DIR":f"/run/user/{os.getuid()}"}) as proc:
            return proc.wait()


def command_for(root, req, expected, handoff_digest):
    records, unit, cpu = req["records"], req["unit"], req["cpu"]
    quota = B["controller_quota"](cpu, True)
    properties = ["Restart=no", "UMask=0077", "ExitType=cgroup", "KillMode=control-group",
                  "Delegate=no", "NoNewPrivileges=yes", "SendSIGKILL=yes", "TimeoutStopSec=1500ms",
                  "RuntimeMaxSec=360s", "Nice=10", f"CPUQuota={quota // 1000}%", "CPUQuotaPeriodSec=100ms",
                  f"CPUAffinity={cpu}", f"MemoryMax={B['MEMORY']}", "MemorySwapMax=0",
                  f"TasksMax={B['TASKS']}"]
    command = [records["systemd_run"]["path"], "--user", "--pipe", "--wait", "--collect", "--quiet",
               "--expand-environment=no", "--no-ask-password", "--service-type=exec",
               f"--unit={unit}", f"--working-directory={root}", *["--property=" + p for p in properties],
               records["python"]["path"], "-IBS", records["launch"]["path"],
               "--controller", str(root), expected]
    command.insert(1, "--setenv=WATT_HANDOFF_SHA256=" + handoff_digest)
    return command


def launch(root, inputs):
    check_approval(inputs)
    held = locks()
    root.mkdir(mode=0o700)
    rid = directory(root, True)
    config_sha = save(root / "inputs.json", inputs)
    records, _ = snapshot(root, inputs)
    check(records["inputs"]["sha256"] == config_sha, "changed approved inputs")
    unit = f"watt-generation-1-{uuid.uuid4().hex}.service"
    req = dict(cpu=inputs["cpu"], floor=inputs["floor"], storage="trusted-cooperative",
               approval_sha256=inputs["approval_sha256"], records=records, unit=unit,
               free=B["capacity"](root, inputs["floor"]), root=rid, locks=held, outer=view(root, records))
    expected = save(root / "request.json", req)
    with (root / "launch.json").open("xb") as file:
        # The file now exists. Filling it doesn't create another directory entry.
        stamp = handoff(root)
        command = command_for(root, req, expected, sha(json.dumps(stamp, sort_keys=True).encode()))
        file.write((json.dumps(command, sort_keys=True)+"\n").encode())
        file.flush()
        os.fsync(file.fileno())
    check(handoff(root) == stamp and view(root, records) == req["outer"], "handoff changed")
    # A wrapper interruption invalidates the trial. Keep the two locks while
    # waiting for actual completion and disappearance, including on failure.
    interrupted = []

    def cancel(signum, frame):
        interrupted.append(signum)

    old = {sig: signal.signal(sig, cancel) for sig in (signal.SIGINT, signal.SIGHUP, signal.SIGTERM)}
    try:
        start = time.monotonic_ns()
        check(not interrupted, "interrupted before dispatch")
        rc = dispatch(command, records["systemd_run"])
        stop = time.monotonic_ns()
        try:
            save(root / "launch-status.json", dict(rc=rc, start_ns=start, stop_ns=stop))
        finally:
            state = retired(root, unit, req["outer"])
            check(locks() == held and directory(root) == rid, "changed locks or proof root")
            save(root / "retired.json", dict(unit=state["unit"], identity=state["identity"],
                 invocation=state["invocation"], gone_ns=time.monotonic_ns(), rc=rc,
                 interrupted=interrupted))
    finally:
        for sig, previous in old.items():
            signal.signal(sig, previous)
    check(not interrupted, "operator interrupted trial")
    if rc:
        raise subprocess.CalledProcessError(rc, command)
    check_approval(inputs)
    final, _ = snapshot(root, req)
    check(final == records and view(root, final) == req["outer"] and
          load(root / "launch.json") == command and load(root / "preflight.json")["root"] == stamp,
          "launcher snapshot changed")
    comparison = load(root / "compared.json")
    state.pop("free")
    check(comparison["controller"] == state and comparison["request_sha256"] == expected
          and read(root / "request.json")[0]["sha256"] == expected
          and set(comparison["results"]) == {n for n, _, _ in CASES}, "wrong completion")
    for n, tool, extra in CASES:
        case = comparison["results"][n]
        check(case["tool"] == tool and case["extra"] is extra
              and case["verified_sha256"] == read(root / n / "verified.json")[0]["sha256"],
              "changed receipt")
    summary = dict(event="verified", unit=unit, invocation=state["invocation"], gone=True,
                   request_sha256=expected, compared_sha256=read(root / "compared.json")[0]["sha256"],
                   elapsed_ns=stop - start)
    save(root / "verified.json", summary)
    return summary


if __name__ == "__main__":
    os.umask(0o077)
    check(sys.flags.isolated and sys.flags.no_site and sys.flags.dont_write_bytecode,
          "use python3 -IBS")
    if len(sys.argv) == 4 and sys.argv[1] == "--controller":
        controller(Path(sys.argv[2]), sys.argv[3])
    else:
        sys.exit("internal self-gate controller only")
