"""Approved Linux controller proof for the public local build CLI and stdio MCP.

Use broker-run.py's approval and pinned tools. WATT_BUILD_CLI is the gate.
Only the named provision test creates a fresh ledger. All service operations
go through the sealed executable, including the independent reader restart.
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
import time
import uuid

HERE = Path(__file__).resolve()
HELPER = HERE.with_name("broker-run.py")
spec = importlib.util.spec_from_file_location("broker_run", HELPER)
broker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(broker)
require, save, digest = broker.require, broker.save, broker.digest
now = time.monotonic_ns


def check_inputs(request):
    pins = request["pins"]
    require(request["script"] == digest(HERE) and request["helper"] == digest(HELPER),
            "changed service proof")
    for suffix in ("", "_SHA256"):
        require(pins["WATT_GATE" + suffix] == pins["WATT_BUILD_CLI" + suffix],
                "expected the sealed CLI as its own gate")


def snapshot(entry, data):
    name = entry.encode()
    field = len(name).to_bytes(8, "little") + name
    return hashlib.sha256(b"watt-source-snapshot-v1\0" + field + (1).to_bytes(8, "little")
                          + field + len(data).to_bytes(8, "little")
                          + hashlib.sha256(data).digest()).hexdigest()


class Proof:
    def __init__(self, root, pins):
        self.root = root
        self.cli = pins["WATT_BUILD_CLI"]
        self.socket = root / "socket"
        self.env = dict(HOME=str(root), TMPDIR=str(root / "tmp"), RAYON_NUM_THREADS="1")
        self.sequence = 0

    def event(self, event, **data):
        with (self.root / "events.jsonl").open("ab") as stream:
            stream.write((json.dumps(dict(event=event, ns=now(), **data)) + "\n").encode())
            stream.flush()
            os.fsync(stream.fileno())

    def run(self, argv, *, code=0, frames=None, cwd=None, **extra):
        self.sequence += 1
        key = f"call-{self.sequence:04d}"
        if frames is not None:
            save(self.root / f"{key}.stdin", frames)
        start = now()
        with subprocess.Popen(argv, cwd=cwd or self.root, env={**self.env, **extra},
                              stdin=subprocess.PIPE if frames is not None else subprocess.DEVNULL,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
            out, err = proc.communicate(frames)
        end = now()
        save(self.root / f"{key}.stdout", out)
        save(self.root / f"{key}.stderr", err)
        self.event("reply", key=key, argv=argv, pid=proc.pid, start=start, end=end,
                   elapsed_ns=end-start, status=proc.returncode)
        allowed = code if isinstance(code, tuple) else (code,)
        require(proc.returncode in allowed, f"{key} exited {proc.returncode}, expected {code}")
        if isinstance(code, tuple):
            require((proc.returncode == 0) == bool(out), "wrong history read exit status")
        return out, err

    @contextmanager
    def serving(self, name, config):
        policy = self.root / f"{name}.json"
        save(policy, config)
        require(not os.path.lexists(self.socket), "unexpected existing endpoint")
        argv = [self.cli, "build", "serve", "--config", str(policy)]
        start = now()
        with (self.root / f"{name}.stdout").open("xb") as out, \
             (self.root / f"{name}.stderr").open("xb") as err, \
             subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=out, stderr=err,
                              cwd=self.root, env=self.env) as proc:
            self.event("spawn", argv=argv, pid=proc.pid, start=start, policy=digest(policy))
            try:
                while not (self.socket.is_socket() and stat.S_IMODE(self.socket.stat().st_mode) == 0o600):
                    require(proc.poll() is None, f"{name} exited before readiness")
                    time.sleep(0.01)
                self.event("listening", pid=proc.pid, socket=broker.identity(self.socket))
                yield proc.pid
                require(proc.poll() is None, f"{name} exited before EOF")
            finally:
                self.event("supervisor-eof", pid=proc.pid)
                proc.stdin.close()
                self.event("reaped", status=proc.wait(), pid=proc.pid)
        require(proc.returncode == 0 and not os.path.lexists(self.socket)
                and Path(out.name).stat().st_size == Path(err.name).stat().st_size == 0,
                f"{name} did not shut down cleanly")
        for path in ("output", "scratch", "profiles"):
            require(not any((self.root / path).iterdir()), f"nonempty {path} after EOF")

    def call(self, *args, code=0, denied=False):
        out, err = self.run([self.cli, "build", *args, "--json"],
                            WATT_BUILD_SOCKET=str(self.socket), code=1 if denied else code)
        if denied:
            require(not out and err.startswith(b"error: build operation declined\n"),
                    "expected an explicit broker denial")
            return None
        require(not err, "unexpected CLI diagnostic")
        return json.loads(out)

    def mcp(self, checks):
        version = "2025-11-25"
        frames = [dict(id=0, method="initialize", params=dict(protocolVersion=version, capabilities={},
                       clientInfo=dict(name="watt-activation", version="1"))),
                  dict(method="notifications/initialized")]
        for number, (name, args, expected) in enumerate(checks, 1):
            params = dict(name=name, arguments=args)
            if expected is None:
                params["_meta"] = {"build": True}
            frames.append(dict(id=number, method="tools/call", params=params))
        data = b"".join(json.dumps(dict(jsonrpc="2.0", **f)).encode() + b"\n" for f in frames)
        out, err = self.run([self.cli, "build", "mcp", "--socket", str(self.socket)], frames=data)
        replies = [json.loads(line) for line in out.splitlines()]
        require(not err and out.endswith(b"\n") and len(replies) == 1 + len(checks),
                "incomplete MCP transcript")
        for number, row in enumerate(replies):
            require(row["jsonrpc"] == "2.0" and row["id"] == number and "error" not in row,
                    "invalid MCP envelope")
            result = row["result"]
            if not number:
                require(result["protocolVersion"] == version and result["capabilities"] == {"tools": {}}
                        and result["serverInfo"]["name"] == "watt-build" and result["serverInfo"]["version"],
                        "unexpected MCP handshake")
                continue
            expected = checks[number-1][2]
            if expected is None:
                require(result == dict(isError=True, content=[dict(type="text", text="Build operation failed.")]),
                        "MCP client metadata altered authority")
            else:
                text, = result["content"]
                require(result["isError"] is False and text["type"] == "text"
                        and json.loads(text["text"]) == result["structuredContent"] == expected,
                        "MCP and CLI results differ")

    def status(self, job):
        value = self.call("status", "--job", job)
        require(value["op"] == "status" and value["job"] == job
                and value["project"] == "restart" and value["worker"] == "local",
                "status does not identify this worker and job")
        return value

    def build(self, config, entry, prior=None):
        answer = self.call("submit", "--source", entry, "--recipe", "build")
        item = answer["identity"]
        job = item["job"]
        require(answer["op"] == "submit" and job and job == Path(job).name
                and item["project"] == config["project"] and item["recipe"] == "Build"
                and item["entry"] == entry and item["compiler_sha256"] == config["compiler_sha256"]
                and item["generation"] == (2 if prior else 1)
                and item["snapshot"] == snapshot(entry, (self.root / "source" / entry).read_bytes()),
                "wrong submitted identity")
        self.event("submitted", identity=item)
        witnessed = False
        while True:
            status = self.status(job)
            state = status["status"]
            if state not in ("Queued", "Running"):
                break
            if prior and not witnessed and state == "Running":
                old_job = prior["receipt"]["identity"]["job"]
                # History uses try_lock. A journal transition can briefly
                # decline this read. Never retry a mutation or transport error.
                out, err = self.run([self.cli, "build", "result", "--job", old_job, "--json"],
                                    WATT_BUILD_SOCKET=str(self.socket), code=(0, 1))
                if not out and err.startswith(b"error: build operation declined\n"):
                    self.event("history-busy", previous=old_job)
                    time.sleep(0.01)
                    continue
                require(old_job != job and not err and json.loads(out) == prior,
                        "previous result changed while running")
                require(self.status(job)["status"] == "Running",
                        "inconclusive overlap: second job already finished")
                self.event("history-during-build", job=job, previous=old_job)
                witnessed = True
            time.sleep(0.1)
        require(not prior or witnessed, "no running window for previous job lookup")
        return item, status

    def history(self, item, status, module):
        job = item["job"]
        ok = module is not None
        result = self.call("result", "--job", job, code=0 if ok else 1)
        receipt = result["receipt"]
        require(result["op"] == "result" and receipt["identity"] == item
                and receipt["status"] == status["status"] == ("Succeeded" if ok else "Failed")
                and receipt["exit_code"] == (0 if ok else 2) and receipt["error"] is None
                and receipt["queued_for"] == status["queued_for"], "unexpected build outcome")
        listing = self.call("artifact", "list", "--job", job)
        checks = [("build_result", dict(job=job), result),
                  ("build_artifact_list", dict(job=job), dict(op="list", job=job, artifacts=listing))]
        names = {"module.wasm", "stderr"} if ok else {"stderr"}
        require({a["name"] for a in listing} == names and len(listing) == len(names),
                "wrong product inventory")
        for artifact in listing:
            name, size = artifact["name"], artifact["length"]
            require(0 < size <= 65536, "invalid product length")
            data = bytearray()
            while len(data) < size:
                offset = len(data)
                chunk = self.call("artifact", "get", "--job", job, "--artifact", name,
                                  "--offset", str(offset), "--length", "23")
                require(chunk["op"] == "get" and chunk["job"] == job and chunk["artifact"] == artifact
                        and chunk["offset"] == offset and len(chunk["bytes"]) == min(23, size-offset),
                        "invalid CLI chunk")
                data.extend(chunk["bytes"])
            require(hashlib.sha256(data).hexdigest() == artifact["sha256"]
                    and data == (self.root / "products" / f"receipt-{job}" / name).read_bytes(),
                    "artifact differs from retained bytes")
            if ok:
                require(data == (module if name == "module.wasm" else broker.DIAGNOSTIC),
                        "successful product differs from independent build")
            else:
                require(b"type mismatch" in data, "expected a source type error")
            checks.append(("build_artifact_get", dict(job=job, artifact=name),
                           dict(op="get", job=job, artifact=artifact, offset=0, bytes=list(data))))
        if not ok:
            self.call("artifact", "get", "--job", job, "--artifact", "module.wasm", denied=True)
        return checks


def controller(root, request):
    check_inputs(request)
    require(broker.identity(root) == request["root"] and root == Path.cwd(), "changed proof directory")
    pins, floor, cpu = request["pins"], request["floor"], request["cpu"]
    require(os.sched_getaffinity(0) == {cpu}, "controller affinity mismatch")
    membership = Path("/proc/self/cgroup").read_text().strip()
    require(membership.startswith("0::/") and "\n" not in membership, "expected unified cgroup")
    unit = broker.CGROUP / membership[4:]
    require(unit.name == request["unit"], "wrong controller unit")
    controls = {k: (unit / k).read_text().strip() for k in
                ("cpu.max", "memory.max", "memory.swap.max", "pids.max")}
    require(controls == {"cpu.max": "50000 100000", "memory.max": str(broker.MEMORY),
                         "memory.swap.max": "0", "pids.max": str(broker.TASKS)}, "wrong live ceilings")
    save(root / "controller.json", dict(unit=str(unit), identity=broker.identity(unit), cpu=cpu,
         values=controls, free=broker.capacity(root, floor), namespace=broker.identity(Path("/proc/self/ns/mnt")),
         mount=broker.mount(root), invocation=os.environ["INVOCATION_ID"]))
    broker.verify_tools(pins, root)
    for name in ("journal", "products", "source", "scratch", "profiles", "output", "reference", "tmp"):
        (root / name).mkdir(mode=0o700)
    for name, data in [("accept.watt", broker.ACCEPT), ("reject.watt", broker.REJECT)]:
        path = root / "source" / name
        save(path, data)
        path.chmod(0o400)
    proof = Proof(root, pins)
    config = broker.configuration(root, pins, cpu, unit, floor)
    # Verify the exact provisioning case before launching it. No test
    # harness or inherited proof capabilities participate in the service.
    helper = pins["BROKER_PROOF"]
    case = broker.PROVISION
    listing, err = proof.run([helper, "--list", "--ignored", "--format", "terse"])
    require(not err and listing.splitlines().count(f"{case}: test".encode()) == 1,
            "missing or duplicate provision test")
    save(root / "plan.json", config)
    out, err = proof.run([helper, "--ignored", "--exact", case, "--nocapture", "--test-threads=1"],
                         WATT_BROKER_PROOF="1", WATT_BROKER_PLAN=str(root / "plan.json"))
    require(not err and out.count(b"test result: ok. 1 passed; 0 failed;") == 1
            and out.count(f"test {case} ...".encode()) == 1, "wrong provision inventory")
    epoch = broker.ledger(root, config, 1)
    config["admission"]["epoch"] = epoch
    config["transport"]["timeout_ms"] = config["limits"]["time_ms"]
    config["durable"] = dict(
        action="initialize", journal=str(root / "journal"), journal_bytes=131072,
        products=str(root / "products"), cpu_percent=50, control_ms=6000, stop_ms=1500,
        trust="cooperative-user-manager",
        systemctl=dict(path=pins["WATT_SYSTEMCTL"], sha256=pins["WATT_SYSTEMCTL_SHA256"]),
        systemd_run=dict(path=pins["WATT_SYSTEMD_RUN"], sha256=pins["WATT_SYSTEMD_RUN_SHA256"]))

    cli = proof.cli
    reference = root / "reference"
    save(reference / "accept.watt", broker.ACCEPT)
    out, err = proof.run([cli, "build", "./accept.watt", "--root", ".", "--no-cache",
                          "-o", "reference.wasm"], cwd=reference)
    require(not out and err == broker.DIAGNOSTIC, "unexpected reference build output")
    out, err = proof.run([cli, "run", "reference.wasm"], cwd=reference)
    require(out == b"42\n" and not err, "reference module did not return 42")
    module = (reference / "reference.wasm").read_bytes()
    out, err = proof.run([cli, "build", "status", "--job", "absent", "--json"], code=2)
    require(not out and b"set WATT_BUILD_SOCKET" in err, "unexpected implicit service")
    invalid = deepcopy(config)
    invalid["durable"]["gate"] = cli
    save(root / "foreign-gate.json", invalid)
    out, err = proof.run([cli, "build", "serve", "--config", str(root / "foreign-gate.json")],
                         frames=b"", code=2)
    require(not out and b"unknown field" in err and b"gate" in err and not proof.socket.exists()
            and not any((root / "journal").iterdir()), "unexpected gate selection")

    with proof.serving("writer", config) as writer:
        proof.call("submit", "--source", "accept.watt", "--recipe", "test", denied=True)
        accepted, success = proof.build(config, "accept.watt")
        first = proof.history(accepted, success, module)
        refused, failure = proof.build(config, "reject.watt", first[0][2])
        second = proof.history(refused, failure, None)
        proof.mcp(first + second)
    require(broker.ledger(root, config, 3) == epoch, "changed admission epoch")
    jobs = [accepted["job"], refused["job"]]
    require({d.name for d in (root / "products").iterdir()} == {f"receipt-{j}" for j in jobs},
            "unexpected retained jobs")
    journal = root / "journal" / "journal"
    seal = (broker.identity(journal), digest(journal))
    reader = deepcopy(config)
    reader["durable"]["action"] = "open"
    reader["grants"].update(build=False, cancel=False)
    with proof.serving("reader", reader) as fresh:
        require(fresh != writer, "reader must be a fresh process")
        proof.call("submit", "--source", "accept.watt", "--recipe", "build", denied=True)
        proof.call("cancel", "--job", jobs[0], denied=True)
        proof.call("artifact", "pull", "--job", jobs[0], "--artifact", "module.wasm",
                   "--destination", "refused.wasm", denied=True)
        for item, status, expected, checks in [(accepted, success, module, first),
                                               (refused, failure, None, second)]:
            require(proof.status(item["job"]) == status and proof.history(item, status, expected) == checks,
                    "changed history after restart")
        proof.mcp([("build_submit", dict(source="accept.watt", recipe="build"), None)] + first + second)
    require((broker.identity(journal), digest(journal)) == seal
            and (root / "ledger" / "ledger").read_bytes() == (root / "ledger-3.tsv").read_bytes(),
            "reader changed journal or reservations")
    check_inputs(request)
    broker.verify_tools(pins, root)
    proof.event("verified", jobs=jobs, writer=writer, reader=fresh)
    save(root / "verified.json", dict(event="verified", free=broker.capacity(root, floor),
         jobs=jobs, module=hashlib.sha256(module).hexdigest(), journal=seal[1],
         events=digest(root / "events.jsonl"), ledger=digest(root / "ledger-3.tsv")))


def launch(root):
    require(os.environ.get("WATT_BROKER_PROOF") == "1"
            and os.environ.get("WATT_BROKER_STORAGE") == "trusted-cooperative",
            "explicit cooperative worker and storage approval required")
    cpus = os.sched_getaffinity(0)
    require(len(cpus) == 1, "bind the launcher to one reserved CPU")
    cpu, = cpus
    floor = int(os.environ["WATT_BROKER_FREE_FLOOR_BYTES"])
    require(root.is_absolute() and root.resolve() == root, "expected absolute fresh directory")
    broker.capacity(root.parent, floor)
    pins = {k: os.environ[k] for tool in broker.TOOLS if tool != "WATT_GATE"
            for k in (tool, tool + "_SHA256")}
    pins.update(WATT_GATE=pins["WATT_BUILD_CLI"], WATT_GATE_SHA256=pins["WATT_BUILD_CLI_SHA256"])
    broker.verify_tools(pins, root.parent)
    root.mkdir(mode=0o700)
    unit = f"watt-service-{uuid.uuid4().hex}.service"
    request = dict(root=broker.identity(root), unit=unit, pins=pins, cpu=cpu, floor=floor,
                   script=digest(HERE), helper=digest(HELPER))
    file = root / "request.json"
    save(file, request)
    props = ["Restart=no", "UMask=0077", "ExitType=cgroup", "KillMode=control-group",
             "Delegate=no", "NoNewPrivileges=yes", "SendSIGKILL=yes", "TimeoutStopSec=1500ms",
             "RuntimeMaxSec=360s", "Nice=10", "CPUQuota=50%", "CPUQuotaPeriodSec=100ms",
             f"CPUAffinity={cpu}", f"MemoryMax={broker.MEMORY}", "MemorySwapMax=0", f"TasksMax={broker.TASKS}"]
    command = [pins["WATT_SYSTEMD_RUN"], "--user", "--pipe", "--wait", "--collect", "--quiet",
               "--expand-environment=no", "--no-ask-password", "--service-type=exec",
               f"--unit={unit}", f"--working-directory={root}", *["--property=" + p for p in props],
               str(Path("/proc/self/exe").resolve()), "-IB", str(HERE),
               "--controller", str(root), digest(file)]
    save(root / "launch.json", command)
    done = subprocess.run(command, stdin=subprocess.DEVNULL, env={"XDG_RUNTIME_DIR": f"/run/user/{os.getuid()}"})
    save(root / "launch-status.json", done.returncode)
    done.check_returncode()
    result = json.loads((root / "verified.json").read_bytes())
    check_inputs(request)
    require(result["event"] == "verified" and digest(root / "events.jsonl") == result["events"]
            and digest(root / "ledger-3.tsv") == result["ledger"]
            and digest(root / "journal" / "journal") == result["journal"],
            "missing or changed final service evidence")
    print(json.dumps(result), flush=True)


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
        sys.exit("usage: service-run.py NEW_PRIVATE_DIRECTORY")
