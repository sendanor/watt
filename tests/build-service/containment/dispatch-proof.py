"""Operator-only live dispatch of the existing service history trial.

Use a separately reviewed unit binary as BROKER_PROOF. Only the server
processes use the dispatch role. Clients, gates and workers are the same
sealed normal CLI. Leave the host and scratch leases with the launcher.
"""
from contextlib import contextmanager
from copy import deepcopy
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import uuid
import time

HERE = Path(__file__).resolve()
SERVICE = HERE.with_name("service-run.py")
BROKER = HERE.with_name("broker-run.py")
PINS = {
    SERVICE: "75aa71d5f78f739f15ea8beb92081d338c0ba74d43ae87f8cbe8ce524a5e8a95",
    BROKER: "1db83d30edeb745bd231eaf63f64eef4367db69eb251ed03ca49bc8bc9906e19",
}
for path, pin in PINS.items():
    if path.resolve(strict=True) != path or hashlib.sha256(path.read_bytes()).hexdigest() != pin:
        raise ValueError(f"unapproved service control {path.name}")
spec = importlib.util.spec_from_file_location("service_run", SERVICE)
service = importlib.util.module_from_spec(spec)
spec.loader.exec_module(service)
broker = service.broker
save, require, digest = broker.save, broker.require, broker.digest
SHORT = HERE.parent.parent / "scheduler/short/main.watt"
SOURCE_SHA = "981f52f53d12b2c8ad394c02d048cafcefa48f55200dfb795f5c882f98126e0f"
SUITE_SHA = "afb905dc2cbcfab04febbf2821c73e5952da6a29e710f8a3de21a8790f1e821d"
TARGET_SHA = "26d3bcd569dd2771e7164f29c4355fd0689197e73d94fa070b47343a14c8c439"
SAVED_STDOUT = b"PASS test_main (1)\nPASS test_add (1)\n"
SAVED_STDERR = b"test cache: bypass (disabled)\n"
EMIT_STDERR = b"test cache: bypass (requires an ordinary compiled suite and target)\n"


def saved_pair(root):
    # The reviewed short fixture is shared with the scheduler. Only the two
    # sealed modules enter the project. Preparation never earns test credit.
    ref, source = root / "reference", root / "source"
    hashes = {"main.watt": SOURCE_SHA, "suite.wasm": SUITE_SHA, "target.wasm": TARGET_SHA,
              "cases.json": digest(ref / "cases.json")}
    modules = {"suite.wasm", "target.wasm"}
    for folder, names in ((source, modules), (ref, {*hashes, "provenance.json"})):
        require({p.name for p in folder.iterdir()} == names, "unexpected saved input")
        for name in names:
            path = folder / name
            meta = path.lstat()
            require(stat.S_ISREG(meta.st_mode) and meta.st_nlink == 1 and meta.st_uid == os.getuid()
                    and stat.S_IMODE(meta.st_mode) == 0o400 and path.resolve(strict=True) == path
                    and (name == "provenance.json" or digest(path) == hashes[name]),
                    "changed saved input")
    compiler = json.loads((root / "request.json").read_bytes())["pins"]["WATT_BUILD_CLI_SHA256"]
    require(json.loads((ref / "provenance.json").read_bytes()) == dict(hashes, compiler_sha256=compiler),
            "saved pair provenance differs")
    report = json.loads((ref / "cases.json").read_bytes())
    expected = []
    for target, args, line, start, end, case in (
        ("main", [], 4, 117, 142, "d5c2928be0edf538918d37e396941cbbe10c7b689d27838c1bc15734d65b507f"),
        ("add", [20, 22], 7, 231, 262, "363fabbe7d207e152259be30159512af4be8236ad782b2cea2d5dcdecc625a33"),
    ):
        expected.append(dict(export="test_" + target, id="case_" + case, target=target,
                             params=["i32"] * len(args), result="i32", args=args, expect=42,
                             span=dict(line=line, column=5, start=start, end=end)))
    require(report["tests"] == expected and report["suite_sha256"] == SUITE_SHA
            and report["implementation_sha256"] == TARGET_SHA, "saved inventory differs")
    return dict(suite="suite.wasm", suite_sha256=SUITE_SHA,
                target="target.wasm", target_sha256=TARGET_SHA)


def saved_snapshot(root):
    def field(name):
        return len(name).to_bytes(8, "little") + name.encode()
    value = hashlib.sha256(b"watt-source-snapshot-v1\0" + field("suite.wasm") + (2).to_bytes(8, "little"))
    for name in ("suite.wasm", "target.wasm"):
        data = (root / "source" / name).read_bytes()
        value.update(field(name) + len(data).to_bytes(8, "little") + hashlib.sha256(data).digest())
    return value.hexdigest()


def prepare_pair(proof):
    ref = proof.root / "reference"
    require(SHORT.resolve(strict=True) == SHORT and digest(SHORT) == SOURCE_SHA, "wrong short fixture")
    save(ref / "main.watt", SHORT.read_bytes())
    require(proof.run([proof.cli, "build", "main.watt", "--no-cache", "-o", "target.wasm"], cwd=ref)
            == (b"", broker.DIAGNOSTIC), "unexpected saved target build")
    require(proof.run([proof.cli, "test", "--emit-wasm", "main.watt", "--no-cache", "-o", "suite.wasm",
                       "--report", "cases.json"], cwd=ref) == (b"", EMIT_STDERR), "unexpected suite emission")
    names = ("main.watt", "target.wasm", "suite.wasm", "cases.json")
    save(ref / "provenance.json", dict({name: digest(ref / name) for name in names},
                                       compiler_sha256=digest(Path(proof.cli))))
    for name in (*names, "provenance.json"):
        (ref / name).chmod(0o400)
    for name in ("suite.wasm", "target.wasm"):
        path = proof.root / "source" / name
        save(path, (ref / name).read_bytes())
        path.chmod(0o400)
    return saved_pair(proof.root)


def inputs(root, request):
    service.check_inputs(request)
    saved = request.get("saved", False)
    grant = "operator-sealed-cli-saved" if saved else "operator-sealed-cli"
    require(type(saved) is bool and request["dispatch"] == grant and request["storage"] == "trusted-cooperative",
            "missing dispatch grant")
    pins = request["pins"]
    require(request["controller"] == digest(HERE) and request["cpu"] == 4
            and request["floor"] == 1 << 30 and os.sched_getaffinity(0) == {4}
            and broker.identity(root) == request["root"], "controller inputs changed")
    broker.verify_tools(pins, root)
    require(not Path(pins["BROKER_PROOF"]).samefile(pins["WATT_BUILD_CLI"]),
            "separate unit and sealed CLI required")
    meta = Path(pins["WATT_BUILD_CLI"]).stat()
    require(meta.st_uid == os.getuid() and meta.st_nlink == 1
            and stat.S_IMODE(meta.st_mode) == 0o500, "expected private sealed CLI")


def check_case(out, err):
    require(not err and out.count(b"running 1 test\n") == 1
            and out.count(f"test {broker.COVERAGE_CASE} ...".encode()) == 1
            and out.count(b"test result: ok. 1 passed; 0 failed; 0 ignored;") == 1
            and out.count(b"test result:") == 1, "wrong or failed unit case")


class Pilot(service.Proof):
    def __init__(self, root, pins, grant):
        super().__init__(root, pins)
        self.dispatch_grant = grant
        self.unit = pins["BROKER_PROOF"]
        self.args = [self.unit, "--exact", broker.COVERAGE_CASE, "--nocapture", "--test-threads=1"]
        self.grants = dict(pins, WATT_BROKER_PROOF="1", WATT_BROKER_STORAGE="trusted-cooperative",
                           WATT_BROKER_PARENT=str(os.getpid()))

    def provision(self, config):
        # The discovery and provisioning profiles cannot earn dispatch credit.
        def aux(label, args, **extra):
            return self.run(args, LLVM_PROFILE_FILE=str(self.root / "aux-raw" / (label + "-%p.profraw")),
                            **extra)
        listing, err = aux("list", [self.unit, "--list", "--format", "terse"])
        require(not err and listing.splitlines().count(f"{broker.COVERAGE_CASE}: test".encode()) == 1,
                "missing or duplicate coverage selector")
        save(self.root / "plan.json", config)
        check_case(*aux("provision", self.args, **self.grants, WATT_BROKER_COVERAGE_ROLE="provision",
                        WATT_BROKER_PLAN=str(self.root / "plan.json")))
        return broker.ledger(self.root, config, 1)

    @contextmanager
    def serving(self, name, config):
        policy = self.root / f"{name}.json"
        save(policy, config)
        seal = digest(policy)
        require(not os.path.lexists(self.socket), "unexpected existing endpoint")
        env = dict(self.env, **self.grants, WATT_BROKER_DISPATCH=self.dispatch_grant,
                   WATT_BROKER_COVERAGE_ROLE="dispatch", WATT_BROKER_CONFIG=str(policy),
                   LLVM_PROFILE_FILE=str(self.root / "controller-raw" / f"{name}-%m-%p.profraw"))
        start = service.now()
        stdout, stderr = self.root / f"{name}.stdout", self.root / f"{name}.stderr"
        with stdout.open("xb") as out, stderr.open("xb") as err, subprocess.Popen(
                self.args, stdin=subprocess.PIPE, stdout=out, stderr=err, cwd=self.root, env=env) as proc:
            self.event("spawn", argv=self.args, pid=proc.pid, start=start, policy=seal)
            try:
                while not (self.socket.is_socket() and stat.S_IMODE(self.socket.stat().st_mode) == 0o600):
                    require(proc.poll() is None, f"{name} exited before readiness")
                    time.sleep(0.01)
                exe = Path(f"/proc/{proc.pid}/exe")
                require(broker.identity(exe) == broker.identity(Path(self.unit))
                        and digest(exe) == self.grants["BROKER_PROOF_SHA256"]
                        and os.sched_getaffinity(proc.pid) == {4}
                        and Path(f"/proc/{proc.pid}/cgroup").read_bytes() == Path("/proc/self/cgroup").read_bytes(),
                        "wrong controller image or placement")
                self.event("listening", pid=proc.pid, socket=broker.identity(self.socket))
                yield proc.pid
                require(proc.poll() is None, f"{name} exited before EOF")
            finally:
                closing = service.now()
                proc.stdin.close()
                self.event("supervisor-eof", pid=proc.pid, start=closing)
                self.event("reaped", status=proc.wait(), pid=proc.pid)
        require(proc.returncode == 0 and not os.path.lexists(self.socket)
                and digest(policy) == seal, f"{name} failed shutdown or changed policy")
        log = stdout.read_bytes()
        check_case(log, stderr.read_bytes())
        markers = [row for row in log.splitlines() if row.startswith(b"WATT_DISPATCH_")]
        require(markers == [f"WATT_DISPATCH_{event} {proc.pid}".encode() for event in ("START", "STOP")],
                "missing dispatch entry or clean return")
        for path in ("output", "scratch", "profiles"):
            require(not any((self.root / path).iterdir()), f"nonempty {path} after EOF")


def raw(root, name, pid):
    matches = list((root / "controller-raw").glob(f"{name}-*-{pid}.profraw"))
    require(len(matches) == 1, "expected exactly one controller module for this PID")
    path = matches[0]
    meta = path.lstat()
    require(stat.S_ISREG(meta.st_mode) and meta.st_uid == os.getuid() and meta.st_nlink == 1
            and stat.S_IMODE(meta.st_mode) == 0o600 and meta.st_size > 64,
            "missing or unsafe controller profile")
    with path.open("rb") as stream:
        require(stream.read(8) == bytes.fromhex("8172666f72706cff"), "wrong LLVM raw profile magic")
    return dict(name=path.name, pid=pid, sha256=digest(path), size=meta.st_size,
                dev=meta.st_dev, ino=meta.st_ino)


def saved_history(proof, identity, status):
    job = identity["job"]
    result = proof.call("result", "--job", job)
    receipt = result["receipt"]
    require(result["op"] == "result" and receipt["identity"] == identity
            and receipt["status"] == status["status"] == "Succeeded"
            and receipt["exit_code"] == 0 and receipt["error"] is None
            and receipt["queued_for"] == status["queued_for"], "unexpected saved test outcome")
    listing = proof.call("artifact", "list", "--job", job)
    expected = {"stdout": SAVED_STDOUT, "stderr": SAVED_STDERR}
    require(len(listing) == len(expected) and {a["name"] for a in listing} == set(expected),
            "wrong saved product inventory")
    checks = [("build_result", dict(job=job), result),
              ("build_artifact_list", dict(job=job), dict(op="list", job=job, artifacts=listing))]
    for artifact in listing:
        name = artifact["name"]
        data = expected[name]
        command = dict(job=job, artifact=name, offset=0, length=len(data))
        value = proof.call("artifact", "get", "--job", job, "--artifact", name,
                           "--offset", "0", "--length", str(len(data)))
        require(value == dict(op="get", job=job, artifact=artifact, offset=0, bytes=list(data))
                and artifact["media_type"] == "application/octet-stream"
                and len(data) == artifact["length"] and hashlib.sha256(data).hexdigest() == artifact["sha256"]
                and data == (proof.root / "products" / f"receipt-{job}" / name).read_bytes(),
                "saved report does not match the two reviewed cases")
        checks.append(("build_artifact_get", command, value))
    proof.call("artifact", "get", "--job", job, "--artifact", "module.wasm", denied=True)
    proof.mcp(checks)
    return checks


def saved_denials(proof):
    for recipe in ("build", "test"):
        proof.call("submit", "--source", "main.watt", "--recipe", recipe, denied=True)
    # These invalid combinations are rejected by the CLI before transport.
    for entry, recipe, reason in (
            ("suite.wasm", "build", b"suite.wasm requires the test recipe"),
            ("target.wasm", "test", b"expected a relative .watt or .wat source")):
        out, err = proof.run([proof.cli, "build", "submit", "--source", entry, "--recipe", recipe, "--json"],
                             WATT_BUILD_SOCKET=str(proof.socket), code=2)
        require(not out and err.startswith(b"error: " + reason + b". "), "wrong saved recipe rejection")


def saved_trial(proof, config, epoch):
    root = proof.root
    config["durable"]["shared_host_affinity"] = True
    config["saved_test"] = prepare_pair(proof)
    config["grants"].update(build=False, test=True)
    snapshot = saved_snapshot(root)
    with proof.serving("saved-writer", config) as writer:
        saved_denials(proof)
        answer = proof.call("submit", "--source", "suite.wasm", "--recipe", "test")
        identity = answer["identity"]
        job = identity["job"]
        require(answer["op"] == "submit" and job and job == Path(job).name
                and identity["project"] == config["project"] and identity["recipe"] == "Test"
                and identity["entry"] == "suite.wasm" and identity["generation"] == 1
                and identity["compiler_sha256"] == config["compiler_sha256"]
                and identity["snapshot"] == snapshot, "wrong saved submission")
        proof.event("submitted", identity=identity)
        status = proof.status(job)
        while status["status"] in ("Queued", "Running"):
            time.sleep(0.1)
            status = proof.status(job)
        checks = saved_history(proof, identity, status)
    require(broker.ledger(root, config, 2) == epoch, "changed saved admission epoch")
    journal = root / "journal/journal"
    seal = (broker.identity(journal), digest(journal))
    reader = deepcopy(config)
    reader["durable"]["action"] = "open"
    reader["grants"].update(test=False, cancel=False)
    with proof.serving("saved-reader", reader) as fresh:
        require(writer != fresh, "saved reader must be a separate process")
        proof.call("submit", "--source", "suite.wasm", "--recipe", "test", denied=True)
        proof.call("cancel", "--job", job, denied=True)
        require(proof.status(job) == status and saved_history(proof, identity, status) == checks,
                "saved history changed on reopen")
    require((broker.identity(journal), digest(journal)) == seal
            and saved_pair(root) == config["saved_test"] and saved_snapshot(root) == snapshot,
            "saved history or inputs changed")
    return {"saved-writer": writer, "saved-reader": fresh, "jobs": [job], "module": TARGET_SHA}


def history_seals(root, saved=False):
    ledger = root / ("ledger-2.tsv" if saved else "ledger-3.tsv")
    module = root / "reference" / ("target.wasm" if saved else "reference.wasm")
    require(ledger.read_bytes() == (root / "ledger" / "ledger").read_bytes()
            and not os.path.lexists(root / "socket")
            and all(not any((root / key).iterdir()) for key in ("output", "scratch", "profiles")),
            "changed ledger or unexpected worker data")
    return dict(journal=digest(root / "journal" / "journal"), ledger=digest(ledger),
                reference=digest(module), controller=digest(root / "controller.json"),
                events=digest(root / "events.jsonl"))


def controller(root, request):
    inputs(root, request)
    pins = request["pins"]
    membership = Path("/proc/self/cgroup").read_text().strip()
    require(root == Path.cwd() and membership.startswith("0::/") and "\n" not in membership,
            "wrong controller workspace or cgroup")
    unit = broker.CGROUP / membership[4:]
    controls = {k: (unit / k).read_text().strip() for k in
                ("cpu.max", "memory.max", "memory.swap.max", "pids.max")}
    require(unit.name == request["unit"] and controls == {
        "cpu.max": "100000 100000", "memory.max": str(broker.MEMORY),
        "memory.swap.max": "0", "pids.max": str(broker.TASKS)}, "wrong live ceilings")
    save(root / "controller.json", dict(unit=str(unit), identity=broker.identity(unit), cpu=4,
         values=controls, free=broker.capacity(root, request["floor"]), invocation=os.environ["INVOCATION_ID"],
         namespace=broker.identity(Path("/proc/self/ns/mnt")), mount=broker.mount(root)))
    for name in ("journal", "products", "source", "scratch", "profiles", "output", "reference", "tmp",
                 "controller-raw", "aux-raw"):
        (root / name).mkdir(mode=0o700)
    proof = Pilot(root, pins, request["dispatch"])
    config = broker.configuration(root, pins, 4, unit, request["floor"])
    config["admission"]["host"]["service_unit"]["cpu_quota_us"] = 100000
    saved = request.get("saved", False)
    if not saved:
        for name, data in [("accept.watt", broker.ACCEPT), ("reject.watt", broker.REJECT)]:
            path = root / "source" / name
            save(path, data)
            path.chmod(0o400)
    epoch = proof.provision(config)
    config["admission"]["epoch"] = epoch
    config["transport"]["timeout_ms"] = config["limits"]["time_ms"]
    config["durable"] = dict(
        action="initialize", journal=str(root / "journal"), journal_bytes=131072,
        products=str(root / "products"), cpu_percent=50, control_ms=6000, stop_ms=1500,
        trust="cooperative-user-manager",
        systemctl=dict(path=pins["WATT_SYSTEMCTL"], sha256=pins["WATT_SYSTEMCTL_SHA256"]),
        systemd_run=dict(path=pins["WATT_SYSTEMD_RUN"], sha256=pins["WATT_SYSTEMD_RUN_SHA256"]))
    trial = "saved" if saved else "dispatch"
    result = saved_trial(proof, config, epoch) if saved else service.history_trial(proof, config, epoch)
    inputs(root, request)
    proof.event("verified", trial=trial, **result)
    roles = ("saved-writer", "saved-reader") if saved else ("writer", "reader")
    profiles = [raw(root, role, result[role]) for role in roles]
    save(root / "verified.json", dict(event="verified", trial=trial, **result, raw=profiles,
         free=broker.capacity(root, request["floor"]), **history_seals(root, saved)))


def check_lease(root, coverage):
    # The outer launcher retains the exclusive scratch lease even while
    # the system manager owns the service. No descriptor enters the worker.
    lease = root.parent.parent / ".watt-test-lock" if coverage else root.parent / "lease"
    lock = os.fstat(9)
    require(stat.S_ISREG(lock.st_mode) and lock.st_uid == os.getuid() and lock.st_nlink == 1
            and os.path.samestat(lock, lease.lstat())
            and any(row.startswith("lock:") and "FLOCK" in row.split() and "WRITE" in row.split()
                    for row in Path("/proc/self/fdinfo/9").read_text().splitlines()),
            "expected original private FD9 lease")


def launch(root, *, coverage=False, saved=False):
    grant = "operator-sealed-cli-saved" if saved else "operator-sealed-cli"
    require(os.environ.get("WATT_BROKER_DISPATCH") == grant
            and os.environ.get("WATT_BROKER_PROOF") == "1"
            and os.environ.get("WATT_BROKER_STORAGE") == "trusted-cooperative",
            "explicit cooperative controller proof approval required")
    require(root.is_absolute() and root.resolve() == root and "%" not in str(root),
            "expected canonical fresh profile root")
    check_lease(root, coverage)
    floor = int(os.environ["WATT_BROKER_FREE_FLOOR_BYTES"])
    broker.capacity(root.parent, floor)
    pins = {k: os.environ[k] for tool in broker.TOOLS if tool != "WATT_GATE"
            for k in (tool, tool + "_SHA256")}
    pins.update(WATT_GATE=os.environ["WATT_GATE"], WATT_GATE_SHA256=os.environ["WATT_GATE_SHA256"])
    root.mkdir(mode=0o700)
    unit = f"watt-service-{uuid.uuid4().hex}.service"
    request = dict(root=broker.identity(root), unit=unit, pins=pins, cpu=4, floor=floor,
                   dispatch=grant, storage="trusted-cooperative",
                   script=digest(SERVICE), helper=digest(BROKER), controller=digest(HERE))
    if saved:
        request["saved"] = True
    inputs(root, request)
    file = root / "request.json"
    save(file, request)
    seal = digest(file)
    props = ["Restart=no", "UMask=0077", "ExitType=cgroup", "KillMode=control-group",
             "Delegate=no", "NoNewPrivileges=yes", "SendSIGKILL=yes", "TimeoutStopSec=1500ms",
             "RuntimeMaxSec=360s", "Nice=10", "CPUQuota=100%", "CPUQuotaPeriodSec=100ms",
             "CPUAffinity=4", f"MemoryMax={broker.MEMORY}", "MemorySwapMax=0", f"TasksMax={broker.TASKS}"]
    command = [pins["WATT_SYSTEMD_RUN"], "--user", "--pipe", "--wait", "--collect", "--quiet",
               "--expand-environment=no", "--no-ask-password", "--service-type=exec",
               f"--unit={unit}", f"--working-directory={root}", *["--property=" + p for p in props],
               str(Path("/proc/self/exe").resolve()), "-IB", str(HERE),
               "--controller", str(root), seal]
    save(root / "launch.json", command)
    done = subprocess.run(command, stdin=subprocess.DEVNULL, env={"XDG_RUNTIME_DIR": f"/run/user/{os.getuid()}"})
    save(root / "launch-status.json", done.returncode)
    done.check_returncode()
    check_lease(root, coverage)
    inputs(root, request)
    report = json.loads((root / "verified.json").read_bytes())
    roles = ("saved-writer", "saved-reader") if saved else ("writer", "reader")
    profiles = [raw(root, name, report[name]) for name in roles]
    if saved:
        saved_pair(root)
    require(digest(file) == seal and report["event"] == "verified"
            and digest(root / "controller.json") == report["controller"]
            and digest(root / "events.jsonl") == report["events"]
            and report["trial"] == ("saved" if saved else "dispatch") and report["reference"] == report["module"]
            and all(report[key] == value for key, value in history_seals(root, saved).items())
            and report["raw"] == profiles and len({p["ino"] for p in profiles}) == 2
            and {p.name for p in (root / "controller-raw").iterdir()} == {p["name"] for p in profiles},
            "controller proof failed final comparison")
    print(json.dumps(report), flush=True)


if __name__ == "__main__":
    os.umask(0o077)
    if len(sys.argv) == 4 and sys.argv[1] == "--controller":
        folder = Path(sys.argv[2])
        payload = (folder / "request.json").read_bytes()
        require(hashlib.sha256(payload).hexdigest() == sys.argv[3], "changed proof request")
        controller(folder, json.loads(payload))
    elif len(sys.argv) == 2:
        launch(Path(sys.argv[1]))
    else:
        sys.exit("usage: dispatch-proof.py NEW_PRIVATE_DIRECTORY")
