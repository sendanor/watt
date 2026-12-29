"""Operator-only controller coverage. Never send an admissible build request.

Follow BROKER.md for the host lock, tool pins and private root. This
separate test requires a reviewed instrumented CLI and an exclusive
CPU 4 reservation. Keep the system manager and all inputs trusted and
immutable for the entire run. Review both helper hashes after any change.

With WATT_BROKER_PROOF=1, WATT_BROKER_STORAGE=trusted-cooperative,
WATT_BROKER_FREE_FLOOR_BYTES=1073741824 and WATT_CONTROLLER_PROOF=1,
run taskset -c 4 python3 -IB controller-proof.py NEW_PRIVATE_DIRECTORY.
Only the two reaped service processes supply controller profiles.
Keep auxiliary profiles separate. The empty journal proves no job
was admitted. This test grants no worker or joint coverage credit.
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
    pins = request["pins"]
    require(request["controller"] == digest(HERE) and request["cpu"] == 4
            and request["floor"] == 1 << 30 and os.sched_getaffinity(0) == {4}
            and broker.identity(root) == request["root"], "controller inputs changed")
    broker.verify_tools(pins, root)
    meta = Path(pins["WATT_BUILD_CLI"]).stat()
    require(meta.st_uid == os.getuid() and meta.st_nlink == 1
            and stat.S_IMODE(meta.st_mode) == 0o500, "expected private sealed CLI")


class Pilot(service.Proof):
    def run(self, *args, **kwargs):
        # All CLI/MCP calls and provisioner processes are auxiliary.
        return super().run(*args, LLVM_PROFILE_FILE=str(self.root / "aux-raw" / "%p.profraw"), **kwargs)

    @contextmanager
    def serving(self, name, config):
        self.env["LLVM_PROFILE_FILE"] = str(self.root / "controller-raw" / f"{name}-%p.profraw")
        with super().serving(name, config) as pid:
            exe = Path(f"/proc/{pid}/exe")
            require(broker.identity(exe) == broker.identity(Path(self.cli))
                    and digest(exe) == config["compiler_sha256"]
                    and os.sched_getaffinity(pid) == {4}
                    and Path(f"/proc/{pid}/cgroup").read_bytes() == Path("/proc/self/cgroup").read_bytes(),
                    "wrong controller image or placement")
            yield pid
        del self.env["LLVM_PROFILE_FILE"]


def raw(root, name, pid):
    path = root / "controller-raw" / f"{name}-{pid}.profraw"
    meta = path.lstat()
    require(stat.S_ISREG(meta.st_mode) and meta.st_uid == os.getuid() and meta.st_nlink == 1
            and stat.S_IMODE(meta.st_mode) == 0o600 and meta.st_size > 64,
            "missing or unsafe controller profile")
    with path.open("rb") as stream:
        require(stream.read(8) == bytes.fromhex("8172666f72706cff"), "wrong LLVM raw profile magic")
    return dict(name=path.name, pid=pid, sha256=digest(path), size=meta.st_size,
                dev=meta.st_dev, ino=meta.st_ino)


def sealed(root):
    journal = root / "journal" / "journal"
    header, body = journal.read_bytes().split(b"\n", 1)
    require(header == b"WATT build journal v2" and hashlib.sha256(body[32:]).digest() == body[:32],
            "journal checksum mismatch")
    state = json.loads(body[32:])
    require(state["records"] == [] and state["generation"] == 0, "unexpected generation")
    store = root / "products"
    original = (root / "ledger-1.tsv").read_bytes()
    expected = original.replace(b"watt-admission-v3\t", b"watt-admission-v4\t", 1)
    row = ["store", os.fsencode(store).hex(), *broker.identity(store), bytes(state["binding"]).hex(), 0]
    expected += ("\t".join(map(str, row)) + "\n").encode()
    ledger = root / "ledger" / "ledger"
    require(ledger.read_bytes() == expected and not os.path.lexists(root / "socket")
            and all(not any((root / name).iterdir()) for name in
                    ("output", "scratch", "profiles", "source", "products")),
            "unexpected ticket, worker data, source or product")
    return dict(journal=digest(journal), identity=broker.identity(journal), ledger=digest(ledger))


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
    for name in ("journal", "products", "source", "scratch", "profiles", "output", "tmp",
                 "controller-raw", "aux-raw"):
        (root / name).mkdir(mode=0o700)
    proof = Pilot(root, pins)
    config = broker.configuration(root, pins, 4, unit, request["floor"])
    config["admission"]["host"]["service_unit"]["cpu_quota_us"] = 100000
    helper, case = pins["BROKER_PROOF"], broker.PROVISION
    listing, err = proof.run([helper, "--list", "--ignored", "--format", "terse"])
    require(not err and listing.splitlines().count(f"{case}: test".encode()) == 1,
            "missing or duplicate provision test")
    save(root / "plan.json", config)
    out, err = proof.run([helper, "--ignored", "--exact", case, "--nocapture", "--test-threads=1"],
                         WATT_BROKER_PROOF="1", WATT_BROKER_PLAN=str(root / "plan.json"))
    require(not err and out.count(b"test result: ok. 1 passed; 0 failed;") == 1
            and out.count(f"test {case} ...".encode()) == 1, "wrong provision inventory")
    config["admission"]["epoch"] = broker.ledger(root, config, 1)
    config["transport"]["timeout_ms"] = config["limits"]["time_ms"]
    config["durable"] = dict(
        action="initialize", journal=str(root / "journal"), journal_bytes=131072,
        products=str(root / "products"), cpu_percent=50, control_ms=6000, stop_ms=1500,
        trust="cooperative-user-manager",
        systemctl=dict(path=pins["WATT_SYSTEMCTL"], sha256=pins["WATT_SYSTEMCTL_SHA256"]),
        systemd_run=dict(path=pins["WATT_SYSTEMD_RUN"], sha256=pins["WATT_SYSTEMD_RUN_SHA256"]))
    with proof.serving("writer", config) as writer:
        proof.call("submit", "--source", "absent.watt", "--recipe", "test", denied=True)
        proof.call("status", "--job", "absent", denied=True)
        proof.mcp([("build_status", dict(job="absent"), None)])
    before = sealed(root)
    reader_config = deepcopy(config)
    reader_config["durable"]["action"] = "open"
    reader_config["grants"].update(build=False, cancel=False)
    with proof.serving("reader", reader_config) as reader:
        require(reader != writer, "expected distinct reader")
        proof.call("submit", "--source", "absent.watt", "--recipe", "build", denied=True)
        proof.call("cancel", "--job", "absent", denied=True)
        proof.mcp([("build_submit", dict(source="absent.watt", recipe="build"), None)])
    require(before == sealed(root), "reader changed the empty history")
    inputs(root, request)
    proof.event("verified", writer=writer, reader=reader)
    save(root / "verified.json", dict(event="verified", writer=writer, reader=reader,
         controller=digest(root / "controller.json"), events=digest(root / "events.jsonl"),
         raw=[raw(root, "writer", writer), raw(root, "reader", reader)], **before))


def launch(root):
    require(os.environ.get("WATT_CONTROLLER_PROOF") == "1"
            and os.environ.get("WATT_BROKER_PROOF") == "1"
            and os.environ.get("WATT_BROKER_STORAGE") == "trusted-cooperative",
            "explicit cooperative controller proof approval required")
    require(root.is_absolute() and root.resolve() == root and "%" not in str(root),
            "expected canonical fresh profile root")
    floor = int(os.environ["WATT_BROKER_FREE_FLOOR_BYTES"])
    broker.capacity(root.parent, floor)
    pins = {k: os.environ[k] for tool in broker.TOOLS if tool != "WATT_GATE"
            for k in (tool, tool + "_SHA256")}
    pins.update(WATT_GATE=pins["WATT_BUILD_CLI"], WATT_GATE_SHA256=pins["WATT_BUILD_CLI_SHA256"])
    root.mkdir(mode=0o700)
    unit = f"watt-service-{uuid.uuid4().hex}.service"
    request = dict(root=broker.identity(root), unit=unit, pins=pins, cpu=4, floor=floor,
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
    inputs(root, request)
    report = json.loads((root / "verified.json").read_bytes())
    profiles = [raw(root, name, report[name]) for name in ("writer", "reader")]
    require(digest(file) == seal and report["event"] == "verified"
            and digest(root / "controller.json") == report["controller"]
            and digest(root / "events.jsonl") == report["events"]
            and all(report[key] == value for key, value in sealed(root).items())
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
        sys.exit("usage: controller-proof.py NEW_PRIVATE_DIRECTORY")
