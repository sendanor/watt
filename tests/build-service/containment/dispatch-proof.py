"""Operator-only live dispatch of the existing service history trial.

Use a separately reviewed unit binary as BROKER_PROOF. Only the server
processes use the dispatch role. Clients, gates and workers are the same
sealed normal CLI. Leave the host and scratch leases with the launcher.
"""
from contextlib import contextmanager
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


def inputs(root, request):
    service.check_inputs(request)
    require(request["dispatch"] == "operator-sealed-cli" and request["storage"] == "trusted-cooperative",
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
    def __init__(self, root, pins):
        super().__init__(root, pins)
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
        env = dict(self.env, **self.grants, WATT_BROKER_DISPATCH="operator-sealed-cli",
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


def history_seals(root):
    ledger = root / "ledger-3.tsv"
    module = root / "reference" / "reference.wasm"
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
    proof = Pilot(root, pins)
    config = broker.configuration(root, pins, 4, unit, request["floor"])
    config["admission"]["host"]["service_unit"]["cpu_quota_us"] = 100000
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
    result = service.history_trial(proof, config, epoch)
    inputs(root, request)
    proof.event("verified", trial="dispatch", **result)
    profiles = [raw(root, role, result[role]) for role in ("writer", "reader")]
    save(root / "verified.json", dict(event="verified", trial="dispatch", **result, raw=profiles,
         free=broker.capacity(root, request["floor"]), **history_seals(root)))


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


def launch(root, *, coverage=False):
    require(os.environ.get("WATT_BROKER_DISPATCH") == "operator-sealed-cli"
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
                   dispatch="operator-sealed-cli", storage="trusted-cooperative",
                   script=digest(SERVICE), helper=digest(BROKER), controller=digest(HERE))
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
    profiles = [raw(root, name, report[name]) for name in ("writer", "reader")]
    require(digest(file) == seal and report["event"] == "verified"
            and digest(root / "controller.json") == report["controller"]
            and digest(root / "events.jsonl") == report["events"]
            and report["trial"] == "dispatch" and report["reference"] == report["module"]
            and all(report[key] == value for key, value in history_seals(root).items())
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
