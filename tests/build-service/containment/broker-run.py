"""One private, explicitly approved cooperative broker restart proof on Linux."""
import hashlib
import json
import os
from pathlib import Path
import re
import socket
import stat
import struct
import subprocess
import sys
import time
import uuid

TOOLS = ("WATT_SYSTEMCTL", "WATT_SYSTEMD_RUN", "WATT_BUILD_CLI", "WATT_GATE", "BROKER_PROOF")
COVERAGE_CASE = "build_jobs::server::broker_fixture::broker_coverage_needs_separate_operator_approval"
PROVISION = "supervised_build_provision_new_ledger"
RESTART = "supervised_build_restart_on_verified_volume"
PRODUCE = "supervised_build_producer_on_verified_volume"
ACCEPT = b'(module (func (export "main") (result i32) i32.const 42))'
REJECT = b'(module (func (result i32) f32.const 0))'
DIAGNOSTIC = b"build cache: bypass (disabled)\n"
MIB = 1 << 20
DISK = 64 * MIB
MEMORY = 1024 * MIB
TASKS = 48
CGROUP = Path("/sys/fs/cgroup")


def require(ok, message):
    if not ok:
        raise ValueError(message)


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def identity(path):
    meta = path.stat()
    return [meta.st_dev, meta.st_ino]


def mount(path):
    fd = os.open(path, os.O_PATH | os.O_NOFOLLOW)
    try:
        info = Path(f"/proc/self/fdinfo/{fd}").read_text()
        return int(re.search(r"^mnt_id:\s+(\d+)$", info, re.M)[1])
    finally:
        os.close(fd)


def save(path, data):
    if not isinstance(data, bytes):
        data = (json.dumps(data, sort_keys=True) + "\n").encode()
    with path.open("xb") as stream:
        stream.write(data)
        stream.flush()
        os.fsync(stream.fileno())


def verify_tools(pins, root, names=TOOLS):
    for name in names:
        path = Path(pins[name])
        meta = path.stat()
        require(path.resolve(strict=True) == path and stat.S_ISREG(meta.st_mode)
                and meta.st_uid in (0, os.getuid()) and meta.st_mode & 0o111
                and not meta.st_mode & 0o6022, f"invalid tool {name}")
        require(digest(path) == pins[name + "_SHA256"], f"changed tool {name}")
        if name in ("WATT_BUILD_CLI", "WATT_GATE", "BROKER_PROOF"):
            require(mount(path) == mount(root), f"{name} outside controller mount")
    require(not Path(pins["WATT_BUILD_CLI"]).stat().st_mode & 0o222, "CLI must be sealed")


def capacity(root, floor):
    usage = os.statvfs(root)
    free = usage.f_bavail * usage.f_frsize
    require(0 < floor and floor + DISK <= free, "missing aggregate disk headroom")
    return free


def controller_quota(cpu, coverage):
    # The instrumented gate runs inside the controller on reserved CPU4.
    # Separate worker services retain their own 50% ceiling.
    return 100000 if coverage is True and cpu == 4 else 50000


def configuration(root, pins, cpu, unit, floor, *, coverage=False):
    return {
        "project": "restart", "compiler_sha256": pins["WATT_BUILD_CLI_SHA256"],
        **{name: str(root / name) for name in ("source", "scratch", "profiles", "output", "socket")},
        "immutable_source": True,
        "grants": dict(build=True, test=False, read=True, cancel=True, pull=False),
        "limits": dict(files=4, input_bytes=4096, output_bytes=65536, time_ms=120000, jobs=3),
        "transport": dict(message_bytes=262144, clients=2, timeout_ms=5000),
        "admission": {
            "ledger": str(root / "ledger"), "epoch": "0" * 32,
            "budget": dict(cpus=[cpu], memory_bytes=MEMORY + 512 * MIB, tasks=TASKS + 12,
                           disk_bytes=DISK, jobs=3),
            "worker": dict(cpus=[cpu], memory_bytes=512 * MIB, disk_bytes=16 * MIB),
            "host": {
                "cgroup_root": str(CGROUP), "memory_floor": 128 * MIB,
                "pid_floor": 8, "pid_headroom": 32, "tasks": 12,
                "scratch_available_bytes": DISK, "pressure": dict(cpu=9500, memory=1000, io=5000),
                "service_unit": dict(path=str(unit), cpu_quota_us=controller_quota(cpu, coverage),
                                     cpu_period_us=100000,
                                     memory_bytes=MEMORY, swap_bytes=0, tasks=TASKS,
                                     storage="trusted-cooperative", free_floor_bytes=floor),
            },
        },
    }


def product_reserve(length):
    require(type(length) is int and 0 <= length < 2**64, "invalid retained length")
    return 4096 * (1 + max(1, (length + 4095) // 4096))


def retention_reserve(lengths):
    total = 4096 + sum(product_reserve(length) for length in lengths)
    require(total < 2**64, "retained reservation overflow")
    return total


def ledger(root, plan, ticket, *, loss=False):
    # No pending or active jobs. Enrollment replaces the v3 header and
    # leaves exactly the authenticated store and its retained charge.
    path = root / "ledger"
    data = (path / "ledger").read_bytes()
    save(root / f"ledger-{ticket}.tsv", data)
    fields = data.decode().splitlines()[0].split("\t")
    require(len(fields) == 13 and re.fullmatch("[0-9a-f]{32}", fields[3]), "invalid ledger")
    budget = plan["admission"]["budget"]
    version = 3 if ticket == 1 else 4
    expected = [f"watt-admission-v{version}", *identity(path / "gate"), fields[3],
                *identity(Path("/proc/self/ns/mnt")), mount(root), *budget["cpus"],
                budget["memory_bytes"], budget["disk_bytes"], budget["tasks"], budget["jobs"], ticket]
    rows = [expected]
    if version == 4:
        raw = (root / "journal" / "journal").read_bytes()
        header, payload = raw.split(b"\n", 1)
        require(header == b"WATT build journal v2" and payload[:32] == hashlib.sha256(payload[32:]).digest(),
                "invalid retained journal")
        journal = json.loads(payload[32:])
        store = root / "products"
        names = set()
        total = 0
        for record in journal["records"]:
            state = record["state"]
            if loss and state["state"] == "WorkerLost":
                require(journal["generation"] == 2 and ticket == 3 and bytes(state["archive"]).hex() ==
                        digest(root / "loss-archive" / "manifest.json"), "wrong loss archive")
                continue
            if state["state"] in ("Terminal", "WorkerCancelled"):
                continue
            require(state["state"] == "WorkerTerminal", "uncertain retirement")
            directory = store / ("receipt-" + record["job"])
            names.add(directory.name)
            require([*identity(directory), mount(directory)] == state["products"],
                    "different retained directory")
            require(directory.stat().st_blocks * 512 <= 4096, "retained directory over reservation")
            manifest = json.loads(bytes(state["envelope"]))[1]
            require(set(d.name for d in directory.iterdir()) == {item["name"] for item in manifest},
                    "different retained product inventory")
            for item, pin in zip(manifest, state["files"], strict=True):
                artifact = directory / item["name"]
                metadata = artifact.lstat()
                require(stat.S_ISREG(metadata.st_mode) and metadata.st_nlink == 1
                        and [*identity(artifact), mount(artifact)] == pin,
                        "different retained file identity")
                require(metadata.st_size == item["length"]
                        and metadata.st_blocks * 512 <= product_reserve(item["length"])
                        and stat.S_IMODE(metadata.st_mode) == 0o400
                        and hashlib.sha256(artifact.read_bytes()).hexdigest() == item["sha256"],
                        "retained artifact differs or exceeds reservation")
            amount = retention_reserve([item["length"] for item in manifest])
            require(amount <= plan["admission"]["worker"]["disk_bytes"], "retention exceeds job grant")
            require(amount == state["retained_bytes"], "different retained charge")
            total += amount
        require(names == {d.name for d in store.iterdir()}, "unaccounted retained directory")
        if total:
            expected[0] = "watt-admission-v5"
        rows.append(["store", os.fsencode(store).hex(), *identity(store),
                     bytes(journal["binding"]).hex(), total])
    require(data == "".join("\t".join(map(str, row)) + "\n" for row in rows).encode(),
            "unexpected ledger state")
    return fields[3]


def witnesses(output, config, module, pid):
    rows = [line.split(" ", 1) for line in output.decode().splitlines()
            if line.startswith("WATT_BROKER_")]
    require([row[0] for row in rows] == ["WATT_BROKER_WITNESS", "WATT_BROKER_REAP",
                                         "WATT_BROKER_RESTART"], "missing or unordered witnesses")
    live, reap, recovered = [json.loads(row[1]) for row in rows]
    require(live == recovered and rows[0][1] == rows[2][1], "reopened bytes changed")
    require(reap == dict(producer=live["producer"], reader=pid, exit=0)
            and pid != live["producer"], "producer was not reaped by the reader")
    require(bytes(live["config"]).hex() == digest(config), "operator policy changed")
    jobs = live["jobs"]
    require(len(jobs) == len({row["job"] for row in jobs}) == 3, "unexpected job set")
    expected = [("Cancelled", None, set()), ("Succeeded", 0, {"module.wasm", "stderr"}),
                ("Failed", 2, {"stderr"})]
    for row, (status, code, names) in zip(jobs, expected, strict=True):
        receipt = json.loads(bytes(row["receipt"]))
        require(receipt["identity"]["job"] == row["job"] and receipt["status"] == status
                and receipt["exit_code"] == code, "receipt mismatch")
        manifest = json.loads(bytes(row["manifest"]))
        products = row["products"]
        require(set(products) == {a["name"] for a in manifest} == names
                and len(manifest) == len(names), "artifact list mismatch")
        for item in manifest:
            data = bytes(products[item["name"]])
            require(0 < len(data) == item["length"]
                    and hashlib.sha256(data).hexdigest() == item["sha256"], "product mismatch")
    require(bytes(jobs[1]["products"]["module.wasm"]) == module
            and bytes(jobs[1]["products"]["stderr"]) == DIAGNOSTIC, "unexpected accepted output")
    return live["producer"]


def gate_request(unit, invocation, pid, work, profiles, compiler):
    # Independent canonical encoding of the fixed one-file wire fixture.
    # This fixture has no broker claim and never issues a retirement.
    def encode(obj):
        return json.dumps(obj, ensure_ascii=False, separators=(",", ":")).encode()

    def field(data):
        return len(data).to_bytes(8, "little") + data

    name = b"accept.watt"
    snapshot = hashlib.sha256(b"watt-source-snapshot-v1\0" + field(name) + (1).to_bytes(8, "little")
                              + field(name) + len(ACCEPT).to_bytes(8, "little")
                              + hashlib.sha256(ACCEPT).digest()).hexdigest()
    plan = dict(compiler=list(bytes.fromhex(compiler)), snapshot=snapshot, files=1,
                input_limit=4096, entry=name.decode(), work=str(work), profiles=str(profiles),
                work_id=identity(work), profile_id=identity(profiles), output_limit=65536, host_limits={})
    binding = dict(generation=1, submission=[1] * 32, ticket=[2] * 32)
    dev, ino = identity(unit)
    leaf = dict(binding=binding, unit=unit.name, invocation=invocation, cgroup=str(unit),
                device=dev, inode=ino, mount=mount(unit), gate_mount=mount(unit), main_pid=pid,
                plan=list(hashlib.sha256(b"watt-gated-build-plan-v1\0" + encode(plan)).digest()))
    return encode(dict(leaf=leaf, plan=plan))


def gate_frame(frame, request, module):
    require(len(frame) >= 5 and frame[0] == 2, "missing build receipt")
    end = 5 + int.from_bytes(frame[1:5], "little")
    header = json.loads(frame[5:end])
    streams = [b"", DIAGNOSTIC, module]
    seal = hashlib.sha256(b"watt-gated-build-v1\0" + request).digest()
    require(type(header["child_pid"]) is int and header["child_pid"] > 0
            and header == dict(request=list(seal), child_pid=header["child_pid"], exit_code=0,
                               streams=list(map(len, streams)),
                               hashes=[list(hashlib.sha256(data).digest()) for data in streams])
            and frame[end:] == b"".join(streams), "gate result differs")
    return header["child_pid"]


def exercise_gate(root, unit, pins, env, module, run):
    # A separate, sequential peer of the real gate inside this service.
    # It never talks to a live manager worker or installs a job result.
    work, profiles = root / "gate-work", root / "gate-profiles"
    work.mkdir(mode=0o700)
    profiles.mkdir(mode=0o700)
    (work / "input").mkdir(mode=0o700)
    save(work / "input/accept.watt", ACCEPT)
    invocation = os.environ["INVOCATION_ID"]
    env.update(WATT_BROKER_COVERAGE_ROLE="gate", LLVM_PROFILE_FILE=str(root / "raw" / "%m-%p.profraw"),
               INVOCATION_ID=invocation, WATT_GENERATION_PARENT=str(os.getpid()),
               WATT_GENERATION_UNIT=unit.name)

    def exact(channel, count):
        data = bytearray()
        while len(data) < count:
            chunk = channel.recv(count - len(data))
            require(chunk, "truncated gate handshake")
            data.extend(chunk)
        return bytes(data)

    def connected(proc):
        channel, _ = listener.accept()
        channel.settimeout(12)
        peer = channel.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("3i"))
        require(struct.unpack("3i", peer)[:2] == (proc.pid, os.getuid()), "unexpected gate peer")
        require(exact(channel, 32) == invocation.encode(), "wrong gate invocation")
        return channel

    def exchange(proc):
        for permit in (b"\x01", b"\x00"):
            with connected(proc) as channel:
                channel.sendall(permit)
                require(not channel.recv(1), "operator gate sent unexpected data")
        with connected(proc) as channel:
            channel.sendall(b"\0")
            expected = b"gated build read plan: missing build plan"
            with channel.makefile("rb") as source:
                require(source.read(1024) == b"\0" + struct.pack("<H", len(expected)) + expected,
                        "malformed plan did not produce the expected refusal")
        with connected(proc) as channel:
            request = gate_request(unit, invocation, proc.pid, work, profiles, pins["WATT_BUILD_CLI_SHA256"])
            save(root / "gate-request.bin", request)
            channel.sendall(b"\x03" + struct.pack("<I", len(request)) + request)
            seal = hashlib.sha256(b"watt-gated-build-v1\0" + request).digest()
            require(exact(channel, 33) == b"\x01" + seal, "wrong gate readiness")
            channel.sendall(struct.pack("<Q", 10_000_000_000) + b"\x01")
            with channel.makefile("rb") as source:
                frame = source.read(131072)
            save(root / "gate-result.bin", frame)
            child = gate_frame(frame, request, module)
            require(child != proc.pid and not Path(f"/proc/{child}").exists(),
                    "compiler child not reaped by the gate")

    with socket.socket(socket.AF_UNIX) as listener:
        listener.bind("\0" + unit.name)
        listener.listen()
        listener.settimeout(20)
        args = [pins["BROKER_PROOF"], "--exact", COVERAGE_CASE, "--nocapture", "--test-threads=1"]
        out, err, _ = run("gate", args, work, exchange)
    require(not err and out.count(b"test result: ok. 1 passed; 0 failed;") == 1
            and not any(profiles.iterdir()) and (work / "result.wasm").read_bytes() == module,
            "incomplete normal-exit gate control")


def controller(root, request):
    require(identity(root) == request["root"] and root == Path.cwd(), "changed proof directory")
    pins, floor, cpu = request["pins"], request["floor"], request["cpu"]
    require(os.sched_getaffinity(0) == {cpu}, "controller affinity mismatch")
    membership = Path("/proc/self/cgroup").read_text().strip()
    require(membership.startswith("0::/") and "\n" not in membership, "expected unified cgroup")
    unit = CGROUP / membership[4:]
    require(unit.name == request["unit"], "wrong controller unit")
    controls = {k: (unit / k).read_text().strip() for k in
                ("cpu.max", "memory.max", "memory.swap.max", "pids.max")}
    targeted = request.get("service_cases") == "withdraw-loss-recover"
    if targeted:
        require(cpu == 4, "service case reservation must be CPU4")
    coverage = request.get("coverage", False)
    quota_us = controller_quota(cpu, coverage)
    require(controls == {"cpu.max": f"{quota_us} 100000", "memory.max": str(MEMORY),
                         "memory.swap.max": "0", "pids.max": str(TASKS)}, "wrong live ceilings")
    save(root / "controller.json", dict(unit=str(unit), identity=identity(unit), cpu=cpu,
         values=controls, free=capacity(root, floor), namespace=identity(Path("/proc/self/ns/mnt")),
         mount=mount(root), invocation=os.environ["INVOCATION_ID"]))
    verify_tools(pins, root)
    for name in ("journal", "products", "source", "scratch", "profiles", "output", "reference", "tmp"):
        (root / name).mkdir(mode=0o700)
    for name, data in [("accept.watt", ACCEPT), ("reject.watt", REJECT)]:
        path = root / "source" / name
        save(path, data)
        path.chmod(0o400)
    env = dict(pins, HOME=str(root), TMPDIR=str(root / "tmp"), RAYON_NUM_THREADS="1",
               WATT_BROKER_PROOF="1", WATT_BROKER_JOURNAL=str(root / "journal"),
               WATT_BROKER_PRODUCTS=str(root / "products"))

    if targeted:
        require(request.get("coverage") is True and pins["WATT_GATE"] == pins["WATT_BUILD_CLI"],
                "expected dedicated unit and sealed CLI")
        env.update(WATT_BROKER_SERVICE_CASES=request["service_cases"], WATT_BROKER_PARENT=str(os.getpid()))
        (root / "interrupted-raw").mkdir(mode=0o700)

    def run(label, argv, cwd=root, exchange=None):
        start = time.monotonic_ns()
        with subprocess.Popen(argv, cwd=cwd, env=env, stdin=subprocess.DEVNULL,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
            try:
                if exchange:
                    exchange(proc)
            finally:
                out, err = proc.communicate()
                save(root / f"{label}.stdout", out)
                save(root / f"{label}.stderr", err)
                save(root / f"{label}.json", dict(pid=proc.pid, argv=argv, status=proc.returncode,
                                                 elapsed_ns=time.monotonic_ns() - start))
        if label == "restart":
            sys.stdout.buffer.write(out)
            sys.stdout.flush()
        expected = 76 if targeted and label == "abandon" else 0
        require(proc.returncode == expected, f"{label} exited {proc.returncode}, see retained logs")
        return out, err, proc.pid

    proof = pins["BROKER_PROOF"]
    if coverage:
        require(pins["WATT_GATE"] == pins["WATT_BUILD_CLI"], "expected sealed CLI gate")
        (root / "raw").mkdir(mode=0o700)
    else:
        listing, err, _ = run("inventory", [proof, "--list", "--ignored", "--format", "terse"])
        for case in (PROVISION, RESTART, PRODUCE):
            require(not err and listing.splitlines().count(f"{case}: test".encode()) == 1,
                    f"missing or duplicate test {case}")

    def execute(label, cases):
        if coverage:
            # Only the instrumented unit processes receive this profile
            # destination. The ordinary CLI and both worker leaves stay sealed.
            env.update(WATT_BROKER_COVERAGE_ROLE=label,
                       LLVM_PROFILE_FILE=str(root / "raw" / "%m-%p.profraw"))
            command = [proof, "--exact", COVERAGE_CASE]
        else:
            command = [proof, "--ignored", "--exact", cases[0]]
        out, err, pid = run(label, [*command, "--nocapture", "--test-threads=1"])
        if coverage:
            del env["LLVM_PROFILE_FILE"], env["WATT_BROKER_COVERAGE_ROLE"]
            require(out.count(f"test {COVERAGE_CASE} ...".encode()) == len(cases),
                    f"{label} joint selector differs")
        else:
            require(all(out.count(f"test {name} ...".encode()) == 1 for name in cases),
                    f"{label} operator selector differs")
        require(not err and out.count(b"test result: ok. 1 passed; 0 failed;") == len(cases),
                f"{label} test inventory differs")
        return out, pid

    config = configuration(root, pins, cpu, unit, floor, coverage=coverage)
    save(root / "plan.json", config)
    env["WATT_BROKER_PLAN"] = str(root / "plan.json")
    execute("provision", [PROVISION])
    del env["WATT_BROKER_PLAN"]
    config["admission"]["epoch"] = ledger(root, config, 1)
    policy = root / "service.json"
    save(policy, config)
    reference = root / "reference"
    save(reference / "accept.watt", ACCEPT)
    cli = pins["WATT_BUILD_CLI"]
    out, err, _ = run("build", [cli, "build", "./accept.watt", "--root", ".", "--no-cache",
                               "-o", "reference.wasm"], reference)
    require(not out and err == DIAGNOSTIC, "unexpected reference build output")
    out, err, _ = run("run", [cli, "run", "reference.wasm"], reference)
    require(out == b"42\n" and not err, "reference module did not return 42")
    module = (reference / "reference.wasm").read_bytes()
    env.update(WATT_BROKER_CONFIG=str(policy), WATT_BROKER_MODULE_SHA256=hashlib.sha256(module).hexdigest())
    if targeted:
        require(module.startswith(b"\x00asm\x01\x00\x00\x00"), "invalid normal reference")
        out, first = execute("withdraw", [COVERAGE_CASE])
        require(out.count(b"WATT_CASE_CANCELLED ") == 1, "missing active withdrawal")
        require(ledger(root, config, 2) == config["admission"]["epoch"], "withdrawal changed epoch")
        witness = json.loads((root / "withdraw-witness.json").read_bytes())
        require(witness[0] == first and witness[1]["generation"] == 1
                and witness[2] == hashlib.sha256(module).hexdigest(),
                "invalid cancellation witness")
        capacity(root, floor)
        env.update(WATT_BROKER_COVERAGE_ROLE="abandon",
                   LLVM_PROFILE_FILE=str(root / "interrupted-raw" / "%m-%p.profraw"))
        # This deliberately lost child never earns profile or test credit.
        out, err, owner = run("abandon", [proof, "--exact", COVERAGE_CASE, "--nocapture", "--test-threads=1"])
        lost = json.loads((root / "owner.json").read_bytes())
        require(not err and b"test result:" not in out and lost[0] == owner and lost[2] == witness[2]
                and lost[1]["generation"] == 2
                and lost[1]["job"] != witness[1]["job"] and not Path(f"/proc/{owner}").exists(),
                "missing separate, reaped loss owner")
        env.update(WATT_BROKER_LOSS_PID=str(owner))
        out, recovered = execute("recover", [COVERAGE_CASE])
        require(len({first, owner, recovered}) == 3 and out.count(b"WATT_CASE_RECOVERED ") == 1
                and out.count(b"WATT_CASE_RESTORED ") == 2, "wrong generation readback")
        terminal = [json.loads(row.split(" ", 1)[1]) for row in out.decode().splitlines()
                    if row.startswith("WATT_CASE_RESTORED ")]
        require(len(terminal) == 2 and terminal[0]["identity"] == witness[1] and terminal[1]["identity"] == lost[1]
                and terminal[0]["status"] == "Cancelled" and "queued_for" in terminal[0]
                and terminal[1]["status"] == "Failed" and "queued_for" not in terminal[1]
                and all(row["exit_code"] is None for row in terminal), "wrong restored command or timing")
        require(ledger(root, config, 3, loss=True) == config["admission"]["epoch"], "wrong final ledger")
        for name in ("output", "scratch", "profiles", "products"):
            require(not any((root / name).iterdir()), f"nonempty {name} after loss")
        verify_tools(pins, root)
        credited = {}
        for role in ("provision", "withdraw", "recover"):
            record = json.loads((root / f"{role}.json").read_bytes())
            pid = record["pid"]
            matches = list((root / "raw").glob(f"*-{pid}.profraw"))
            require(len(matches) == 1 and not matches[0].is_symlink() and matches[0].stat().st_size > 0
                    and record["status"] == 0 and not Path(f"/proc/{pid}").exists(),
                    "wrong targeted producer")
            credited[matches[0].name] = dict(role=role, pid=pid, sha256=digest(matches[0]))
        require(len(credited) == 3 and set(credited) == {x.name for x in (root / "raw").iterdir()},
                "unattributed profile")
        save(root / "case-producers.json", credited)
        save(root / "verified.json", dict(event="service-cases", free=capacity(root, floor),
             owner=owner, reader=recovered, module=witness[2], output_sha256=hashlib.sha256(out).hexdigest(),
             archive=digest(root / "loss-archive/manifest.json"), producers=digest(root / "case-producers.json")))
        return
    out, pid = execute("restart", [RESTART, PRODUCE])
    require(ledger(root, config, 4) == config["admission"]["epoch"], "changed epoch")
    witnesses(out, policy, module, pid)
    for name in ("output", "scratch", "profiles"):
        require(not any((root / name).iterdir()), f"nonempty {name} after proof")
    if coverage:
        capacity(root, floor)
        exercise_gate(root, unit, pins, env, module, run)
    verify_tools(pins, root)
    save(root / "verified.json", dict(event="verified", free=capacity(root, floor),
         module=env["WATT_BROKER_MODULE_SHA256"], output_sha256=hashlib.sha256(out).hexdigest()))


def launch(root, *, coverage=False, service_cases=False):
    require(os.environ.get("WATT_BROKER_PROOF") == "1"
            and os.environ.get("WATT_BROKER_STORAGE") == "trusted-cooperative",
            "explicit cooperative worker and storage approval required")
    cpus = os.sched_getaffinity(0)
    require(len(cpus) == 1, "bind the launcher to one reserved CPU")
    cpu, = cpus
    floor = int(os.environ["WATT_BROKER_FREE_FLOOR_BYTES"])
    require(root.is_absolute() and root.resolve() == root, "expected absolute fresh directory")
    capacity(root.parent, floor)
    pins = {k: os.environ[k] for tool in TOOLS for k in (tool, tool + "_SHA256")}
    verify_tools(pins, root.parent)
    root.mkdir(mode=0o700)
    unit = f"watt-broker-{uuid.uuid4().hex}.service"
    request = dict(root=identity(root), unit=unit, pins=pins, cpu=cpu, floor=floor)
    if coverage:
        request["coverage"] = True
    if service_cases:
        require(cpu == 4 and coverage and os.environ.get("WATT_BROKER_SERVICE_CASES") == "withdraw-loss-recover",
                "missing explicit disposable service case approval")
        request["service_cases"] = os.environ["WATT_BROKER_SERVICE_CASES"]
    file = root / "request.json"
    save(file, request)
    props = ["Restart=no", "UMask=0077", "ExitType=cgroup", "KillMode=control-group",
             "Delegate=no", "NoNewPrivileges=yes", "SendSIGKILL=yes", "TimeoutStopSec=1500ms",
             "RuntimeMaxSec=360s", "Nice=10", f"CPUQuota={controller_quota(cpu, coverage) // 1000}%",
             "CPUQuotaPeriodSec=100ms",
             f"CPUAffinity={cpu}", f"MemoryMax={MEMORY}", "MemorySwapMax=0", f"TasksMax={TASKS}"]
    command = [pins["WATT_SYSTEMD_RUN"], "--user", "--pipe", "--wait", "--collect", "--quiet",
               "--expand-environment=no", "--no-ask-password", "--service-type=exec",
               f"--unit={unit}", f"--working-directory={root}", *["--property=" + p for p in props],
               str(Path("/proc/self/exe").resolve()), "-IB", str(Path(__file__).resolve()),
               "--controller", str(root), digest(file)]
    save(root / "launch.json", command)
    done = subprocess.run(command, stdin=subprocess.DEVNULL, pass_fds=(9,) if coverage or service_cases else (),
                          env={"XDG_RUNTIME_DIR": f"/run/user/{os.getuid()}"})
    save(root / "launch-status.json", done.returncode)
    done.check_returncode()
    result = json.loads((root / "verified.json").read_bytes())
    if service_cases:
        require((root / "ledger-3.tsv").is_file() and result["event"] == "service-cases"
                and digest(root / "recover.stdout") == result["output_sha256"]
                and digest(root / "loss-archive/manifest.json") == result["archive"]
                and digest(root / "case-producers.json") == result["producers"],
                "incomplete service case evidence")
        print(json.dumps(result), flush=True)
        return
    require((root / "ledger-4.tsv").is_file() and result["event"] == "verified"
            and digest(root / "restart.stdout") == result["output_sha256"],
            "missing or changed final broker evidence")
    print(json.dumps(result), flush=True)


if __name__ == "__main__":
    os.umask(0o077)
    if len(sys.argv) == 4 and sys.argv[1] == "--controller":
        folder = Path(sys.argv[2])
        payload = (folder / "request.json").read_bytes()
        require(hashlib.sha256(payload).hexdigest() == sys.argv[3], "changed proof request")
        controller(folder, json.loads(payload))
    elif len(sys.argv) == 3 and sys.argv[1] == "--service-cases":
        launch(Path(sys.argv[2]), coverage=True, service_cases=True)
    elif len(sys.argv) == 2:
        launch(Path(sys.argv[1]))
    else:
        sys.exit("usage: broker-run.py NEW_PRIVATE_DIRECTORY")
