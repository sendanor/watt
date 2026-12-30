"""Fresh service proofs on the registered ordinary unit, with seven credited producers."""
from contextlib import contextmanager
from copy import deepcopy
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import signal
import stat
import time
import sys

HERE = Path(__file__).resolve().parent
GATE = runpy.run_path(str(HERE / "coverage-selfgate.py"))
BROKER, TOOLS = GATE["BROKER"], GATE["TOOLS"]
DISPATCH = runpy.run_path(str(TOOLS / "dispatch-proof.py"))
PROOF, SHARDS = BROKER["PROOF"], BROKER["SHARDS"]
require, digest, decode = BROKER["require"], BROKER["digest"], BROKER["decode"]
read, save, inventory = GATE["read"], PROOF["save"], GATE["inventory"]
CASE = BROKER["CASE"]
LOSS = "withdraw-loss-recover"
DISPATCH_GRANT = "operator-sealed-cli"
FLOOR = 1 << 30
BUILD = ("writer", "reader")
SAVED = ("saved-writer", "saved-reader")
CREDIT = ("provision", "withdraw", "recover", *BUILD, *SAVED)
AUXILIARY = {"list": ("d", "list"), "aux": ("d", "provision"),
             "saved-list": ("s", "list"), "saved-aux": ("s", "provision")}


def approval(work):
    raw, plan, pins = GATE["approval"](work)
    require(plan["service_cases"] == BROKER["SERVICE_CASES"] and plan["free_floor_bytes"] == FLOOR
            and not any(k in os.environ for k in ("WATT_BROKER_SERVICE_CASES", "WATT_BROKER_DISPATCH"))
            and "%" not in str(work) and len(os.fsencode(work / "service/d/socket")) <= 107,
            "wrong service approval, storage floor or socket path")
    return raw, plan, pins


def inputs(work, receipt, tree):
    base = GATE["inputs"](work, receipt, tree)
    plan = read(work / "broker-plan.json")
    pins = BROKER["validate"](plan, tree)
    unit = read(receipt / "shard-receipts.json")["watt"]
    image = Path(unit["binary"])
    require(plan["service_cases"] == BROKER["SERVICE_CASES"] and base["floor"] == FLOOR
            and unit["names"].count(CASE) == 1 and image.is_absolute()
            and unit["binary_sha256"] not in (base["instrumented_sha256"], base["normal_sha256"])
            and (work / "unit-object").read_text() == str(image) + "\n", "wrong service unit or grant")
    kept = receipt / "unit.instrumented"
    require(digest(kept if kept.exists() else image) == unit["binary_sha256"], "service unit image changed")
    return unit, dict(pins, BROKER_PROOF=str(image), BROKER_PROOF_SHA256=unit["binary_sha256"]), base


def positive(value):
    return type(value) is int and value > 0


def selector(unit):
    return [unit["binary"], "--exact", CASE, "--nocapture", "--test-threads=1"]


def passed(root, role, unit):
    output = (root / f"{role}.stdout").read_bytes()
    DISPATCH["check_case"](output, (root / f"{role}.stderr").read_bytes())
    summary = (f"test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; "
               f"{len(unit['names'])-1} filtered out;").encode()
    require(output.count(summary) == 1, "wrong service selector inventory")
    return output


def controller(root, pins, module, dispatch, saved):
    request = read(root / "request.json")
    name = request["unit"]
    helper = TOOLS / "broker-run.py"
    script = TOOLS / "dispatch-proof.py" if dispatch else helper
    extra = (dict(dispatch=DISPATCH_GRANT, storage="trusted-cooperative",
                  script=digest(TOOLS / "service-run.py"), helper=digest(helper), controller=digest(script))
             if dispatch else dict(coverage=True, service_cases=LOSS))
    prefix = "watt-service-" if dispatch else "watt-broker-"
    if saved:
        extra.update(saved=True, dispatch=DISPATCH_GRANT + "-saved")
        require(request["saved"] is True, "missing explicit saved test grant")
    require(re.fullmatch(prefix + r"[0-9a-f]{32}\.service", name)
            and request == dict(root=PROOF["identity"](root), unit=name, pins=pins,
                                cpu=4, floor=FLOOR, **extra), "different service request")
    controls = read(root / "controller.json")
    cgroup = Path(controls["unit"])
    retired = read(root.parent / (root.name + "-drain.json"))
    require(retired["parent"] == str(cgroup.parent) == str(service_slice())
            and len(retired["identity"]) == 2 and all(map(positive, retired["identity"]))
            and len(retired["locks"]) == 2 and retired["locks"][0] != retired["locks"][1]
            and all(len(pair) == 2 and all(map(positive, pair)) for pair in retired["locks"])
            and 0 < retired["start_ns"] < retired["empty_ns"]
            and retired["pending"] == retired["interrupted"] == [], "missing clean service retirement")
    memory, tasks = PROOF["MEMORY"], PROOF["TASKS"]
    props = ["Restart=no", "UMask=0077", "ExitType=cgroup", "KillMode=control-group",
             "Delegate=no", "NoNewPrivileges=yes", "SendSIGKILL=yes", "TimeoutStopSec=1500ms",
             "RuntimeMaxSec=360s", "Nice=10", "CPUQuota=100%", "CPUQuotaPeriodSec=100ms",
             "CPUAffinity=4", f"MemoryMax={memory}", "MemorySwapMax=0", f"TasksMax={tasks}"]
    command = [pins["WATT_SYSTEMD_RUN"], "--user", "--pipe", "--wait", "--collect", "--quiet",
               "--expand-environment=no", "--no-ask-password", "--service-type=exec",
               f"--unit={name}", f"--working-directory={root}", *["--property=" + p for p in props],
               str(Path("/proc/self/exe").resolve()), "-IB", str(script),
               "--controller", str(root), digest(root / "request.json")]
    require(read(root / "launch.json") == command and (root / "launch-status.json").read_bytes() == b"0\n"
            and cgroup.name == name and cgroup.is_relative_to(PROOF["CGROUP"]) and ".." not in cgroup.parts
            and controls["invocation"] != "0" * 32 and controls["cpu"] == 4
            and re.fullmatch("[0-9a-f]{32}", controls["invocation"])
            and all(len(controls[key]) == 2 and all(map(positive, controls[key]))
                    for key in ("identity", "namespace")) and positive(controls["mount"])
            and controls["values"] == {"cpu.max": "100000 100000", "memory.max": str(memory),
                                      "memory.swap.max": "0", "pids.max": str(tasks)}
            and positive(controls["free"]) and controls["free"] >= FLOOR + PROOF["DISK"], "service launch or limits differ")
    config = PROOF["configuration"](root, pins, 4, cgroup, FLOOR, coverage=True)
    require(read(root / "plan.json") == config and not os.path.lexists(root / "socket")
            and all(not any((root / key).iterdir()) for key in ("output", "scratch", "profiles")),
            "service inputs or cleanup differ")
    if saved:
        config["saved_test"] = DISPATCH["saved_pair"](root)
        config["grants"].update(build=False, test=True)
    else:
        require(digest(root / "reference/reference.wasm") == module
                and (root / "reference/accept.watt").read_bytes() == (root / "source/accept.watt").read_bytes()
                == PROOF["ACCEPT"] and (root / "source/reject.watt").read_bytes() == PROOF["REJECT"],
                "service build inputs differ")
    return config, controls


def journal_state(root, config, controls, dispatch, module, saved):
    magic, payload = (root / "journal/journal").read_bytes().split(b"\n", 1)
    require(magic == b"WATT build journal v2" and payload[:32] == hashlib.sha256(payload[32:]).digest(),
            "invalid service journal")
    journal = decode(payload[32:])
    records = journal["records"]
    binding = bytes(journal["binding"])
    count = 1 if saved else 2
    require(len(binding) == 32 and len(records) == journal["generation"] == count
            and [r["binding"]["generation"] for r in records] == list(range(1, count + 1))
            and len({r["job"] for r in records}) == count, "wrong service generations")
    store = root / "products"
    if dispatch:
        outcomes = [("WorkerTerminal", "Succeeded"), ("WorkerTerminal", "Failed")]
        require([(r["state"]["state"], r["state"]["status"]) for r in records] == outcomes[:count],
                "wrong dispatch outcomes")
    else:
        require([r["state"]["state"] for r in records] == ["WorkerCancelled", "WorkerLost"],
                "wrong withdrawal or recovery outcome")
    total = 0
    names = set()
    for index, record in enumerate(records if dispatch else []):
        name = "receipt-" + record["job"]
        state = record["state"]
        envelope = decode(bytes(state["envelope"]))
        adapter = "supervised-saved-test-v1" if saved else "supervised-build-v1"
        require(len(envelope) == 5 and envelope[2] == adapter and Path(name).name == name,
                "unexpected service manifest")
        names.add(name)
        directory = store / name
        items = envelope[1]
        expected = {"stderr"} if index else {"module.wasm", "stderr"}
        if saved:
            expected = {"stdout", "stderr"}
        require({item["name"] for item in items} == {p.name for p in directory.iterdir()} == expected
                and len(items) == len(expected), "wrong retained product set")
        for item in items:
            path = directory / item["name"]
            if saved:
                matches = path.read_bytes() == DISPATCH["SAVED_" + item["name"].upper()]
            elif item["name"] == "module.wasm":
                matches = digest(path) == module
            else:
                matches = b"type mismatch" in path.read_bytes() if index else path.read_bytes() == PROOF["DIAGNOSTIC"]
            require(matches and path.stat().st_size == item["length"] and digest(path) == item["sha256"],
                    "service product changed")
        if saved:
            # The journal records mount IDs in the controller's namespace.
            # Compare original inodes here, never those of the retained copy.
            paths = [directory, *[directory / item["name"] for item in items]]
            require([state["products"], *state["files"]] ==
                    [[*PROOF["identity"](p), controls["mount"]] for p in paths]
                    and all(stat.S_IMODE(p.stat().st_mode) == 0o400 for p in paths[1:]),
                    "saved product identity or permissions changed")
        amount = PROOF["retention_reserve"]([item["length"] for item in items])
        require(amount == state["retained_bytes"] and 0 < amount <= config["admission"]["worker"]["disk_bytes"],
                "wrong service retention charge")
        total += amount
    require(names == {p.name for p in store.iterdir()}, "unexpected retained service files")
    initial = (root / "ledger-1.tsv").read_text().split("\t")
    epoch = initial[3]
    require(re.fullmatch("[0-9a-f]{32}", epoch), "invalid service epoch")
    budget = config["admission"]["budget"]
    same = [*PROOF["identity"](root / "ledger/gate"), epoch, *controls["namespace"], controls["mount"],
            *budget["cpus"], budget["memory_bytes"], budget["disk_bytes"], budget["tasks"], budget["jobs"]]
    if saved:
        # Ticket 1 was spent. A next-ticket counter of 2 alone does not
        # connect the retired generation to this particular pool and epoch.
        ids = PROOF["identity"](root / "ledger") + PROOF["identity"](root / "ledger/gate")
        ticket = b"".join(n.to_bytes(8, "little") for n in ids) + bytes.fromhex(epoch) + (1).to_bytes(8, "little")
        require(hashlib.sha256(b"watt-admission-ticket-v1\0" + ticket).digest()
                == bytes(records[0]["binding"]["ticket"]), "wrong saved service ticket")

    def row(*fields):
        return ("\t".join(map(str, fields)) + "\n").encode()

    tail = row("store", os.fsencode(store).hex(), *PROOF["identity"](store), binding.hex(), total)
    require((root / "ledger-1.tsv").read_bytes() == row("watt-admission-v3", *same, 1)
            and (dispatch or (root / "ledger-2.tsv").read_bytes() == row("watt-admission-v4", *same, 2) + tail)
            and (root / "ledger/ledger").read_bytes() == (root / f"ledger-{count + 1}.tsv").read_bytes()
            == row("watt-admission-v5" if dispatch else "watt-admission-v4", *same, count + 1) + tail,
            "changed service ledger, charge or outstanding ticket")
    config["admission"]["epoch"] = epoch
    return records


def loss_evidence(root, unit, module, records, config):
    require(read(root / "service.json") == config, "wrong service config")
    pids = {}
    cli = read(root / "request.json")["pins"]["WATT_BUILD_CLI"]
    for role, args, out, err in (
            ("build", [cli, "build", "./accept.watt", "--root", ".", "--no-cache", "-o", "reference.wasm"],
             b"", PROOF["DIAGNOSTIC"]), ("run", [cli, "run", "reference.wasm"], b"42\n", b"")):
        row = read(root / f"{role}.json")
        require(row["argv"] == args and row["status"] == 0 and positive(row["pid"])
                and positive(row["elapsed_ns"]) and (root / f"{role}.stdout").read_bytes() == out
                and (root / f"{role}.stderr").read_bytes() == err, "wrong normal reference")
    for role in ("provision", "withdraw", "abandon", "recover"):
        record = read(root / f"{role}.json")
        pid = record["pid"]
        expected = 76 if role == "abandon" else 0
        require(positive(pid) and positive(record["elapsed_ns"]) and type(record["status"]) is int
                and record == dict(argv=selector(unit), pid=pid, status=expected, elapsed_ns=record["elapsed_ns"]),
                f"wrong service process or exit: {role}")
        if expected:
            require(not (root / "abandon.stderr").read_bytes()
                    and b"test result:" not in (root / "abandon.stdout").read_bytes(),
                    "interrupted owner reported a verdict")
        else:
            passed(root, role, unit)
        pids[role] = pid

    def markers(role, tag):
        prefix = ("WATT_CASE_" + tag + " ").encode()
        return [decode(line[len(prefix):]) for line in (root / f"{role}.stdout").read_bytes().splitlines()
                if line.startswith(prefix)]

    cancelled, = markers("withdraw", "CANCELLED")
    recovered, = markers("recover", "RECOVERED")
    restored = markers("recover", "RESTORED")
    require(len(restored) == 2 and records[0]["state"]["evidence"]["cancelled"] is True
            and cancelled == records[0]["state"]["leaf"], "missing withdrawal")
    for i, (role, file, status) in enumerate((("withdraw", "withdraw-witness", "Cancelled"),
                                             ("abandon", "owner", "Failed"))):
        pid, identity, reference = read(root / (file + ".json"))
        row = restored[i]
        require(pids[role] == pid and module == reference and identity["generation"] == i + 1
                and identity["job"] == records[i]["job"] and row["identity"] == identity
                and row["status"] == status and row["exit_code"] is None
                and ("queued_for" in row) == (i == 0), "changed service recovery identity")
    archive = root / "loss-archive"
    seal = digest(archive / "manifest.json")
    saved = read(archive / "manifest.json")
    names = ("bound.journal", "stopped.journal", "charged.ledger", "owner.json")
    require(saved["records"] == [[name, digest(archive / name)] for name in names]
            and saved["job"] == records[1]["job"] and saved["leaf"] == records[1]["state"]["leaf"]
            and saved["accept.watt"] == digest(archive / "input/accept.watt") == digest(root / "source/accept.watt")
            and saved["result.wasm"] == digest(archive / "result.wasm") == module
            and digest(archive / "owner.json") == digest(root / "owner.json")
            and bytes(records[1]["state"]["archive"]).hex() == seal
            and recovered == dict(owner=pids["abandon"], reader=pids["recover"], leaf=saved["leaf"],
                                  archive=seal, approvals=2, grants=2), "different service archive")
    proof = read(root / "verified.json")
    require(positive(proof["free"]) and proof["free"] >= FLOOR + PROOF["DISK"]
            and proof == dict(event="service-cases", free=proof["free"], owner=pids["abandon"],
                              reader=pids["recover"], module=module, output_sha256=digest(root / "recover.stdout"),
                              archive=seal, producers=digest(root / "case-producers.json")),
            "invalid service verdict")
    return pids


def policy(config, root, pins, saved):
    config["transport"]["timeout_ms"] = config["limits"]["time_ms"]
    config["durable"] = dict(
        action="initialize", journal=str(root / "journal"), journal_bytes=131072,
        products=str(root / "products"), cpu_percent=50, control_ms=6000, stop_ms=1500,
        trust="cooperative-user-manager",
        systemctl=dict(path=pins["WATT_SYSTEMCTL"], sha256=pins["WATT_SYSTEMCTL_SHA256"]),
        systemd_run=dict(path=pins["WATT_SYSTEMD_RUN"], sha256=pins["WATT_SYSTEMD_RUN_SHA256"]))
    writer_role, reader_role = SAVED if saved else BUILD
    if saved:
        config["durable"]["shared_host_affinity"] = True
    reader = deepcopy(config)
    reader["durable"]["action"] = "open"
    reader["grants"].update(build=False, test=False, cancel=False)
    require(read(root / f"{writer_role}.json") == config and read(root / f"{reader_role}.json") == reader,
            "wrong dispatch or read-only authority")


class SavedReplies:
    """Replay the same CLI and MCP checks entirely from the sealed transcripts."""
    call = DISPATCH["service"].Proof.call
    status = DISPATCH["service"].Proof.status
    mcp = DISPATCH["service"].Proof.mcp

    def __init__(self, root, cli, replies, events):
        self.root, self.cli, self.socket = root, cli, root / "socket"
        self.remaining = [row for row in replies if events[1]["ns"] <= row["start"]
                          and row["ns"] <= events[2]["ns"]]
        self.count = len(self.remaining)

    def run(self, argv, *, code=0, frames=None, **extra):
        require(self.remaining, "missing saved client response")
        row = self.remaining.pop(0)
        prefix = self.root / row["key"]
        require(row["argv"] == argv and row["status"] == code, "unexpected saved client invocation")
        if frames is not None:
            require(prefix.with_suffix(".stdin").read_bytes() == frames, "different saved MCP request")
        return prefix.with_suffix(".stdout").read_bytes(), prefix.with_suffix(".stderr").read_bytes()


def saved_evidence(root, pins, record, identity, replies, events):
    cli = pins["WATT_BUILD_CLI"]
    require(replies[2]["argv"] == [cli, "build", "main.watt", "--no-cache", "-o", "target.wasm"]
            and replies[3]["argv"] == [cli, "test", "--emit-wasm", "main.watt", "--no-cache", "-o",
                                       "suite.wasm", "--report", "cases.json"]
            and replies[3]["ns"] <= events[0]["ns"]
            and (root / "call-0003.stdout").read_bytes() == (root / "call-0004.stdout").read_bytes() == b""
            and (root / "call-0004.stderr").read_bytes() == DISPATCH["EMIT_STDERR"],
            "different saved test preparation")
    state, binding = record["state"], record["binding"]
    receipt, items, _, leaf, pid = decode(bytes(state["envelope"]))
    stop = state["evidence"]
    worker = stop["worker"]
    seal = worker["seal"]
    encoded = bytes(worker["identity"])
    require(identity["recipe"] == "Test" and identity["project"] == "restart"
            and identity["snapshot"] == DISPATCH["saved_snapshot"](root)
            and identity == decode(encoded) == receipt["identity"]
            and hashlib.sha256(b"watt-build-submission-v1\0" + encoded).digest() == bytes(binding["submission"])
            and binding == leaf["binding"] == seal["binding"] and leaf == state["leaf"]
            and seal["unit"] == leaf["unit"] and seal["plan"] == leaf["plan"]
            and seal["affinity"] == "4" and seal["limits"]["cpu_percent"] == 50
            and receipt["exit_code"] == 0 and receipt["status"] == "Succeeded"
            and positive(pid) and pid == state["child_pid"] and pid != leaf["main_pid"]
            and stop["captured"] == [pid, 0] and stop["cancelled"] is False,
            "wrong saved worker binding, limits or capture")

    # The successful submission belongs to the writer. Replay both artifact
    # histories and require an independent denial from the read-only server.
    writer = SavedReplies(root, cli, replies, events[:4])
    reader = SavedReplies(root, cli, replies, events[4:])
    require(writer.count + reader.count == len(replies) - 4, "saved client outside controller lifetime")
    DISPATCH["saved_denials"](writer)
    submit = ("submit", "--source", "suite.wasm", "--recipe", "test")
    require(writer.call(*submit)["identity"] == identity, "different saved submission")
    job = identity["job"]
    status = writer.status(job)
    while status["status"] in ("Queued", "Running"):
        status = writer.status(job)
    history = DISPATCH["saved_history"](writer, identity, status)
    reader.call(*submit, denied=True)
    reader.call("cancel", "--job", job, denied=True)
    require(history[0][2]["receipt"] == receipt and history[1][2]["artifacts"] == items
            and reader.status(job) == status and DISPATCH["saved_history"](reader, identity, status) == history
            and not writer.remaining and not reader.remaining, "saved history differs from journal or reopen")


def dispatch_evidence(root, unit, pins, records, module, saved):
    roles = SAVED if saved else BUILD
    trial = "saved" if saved else "dispatch"
    prefix = "saved-" if saved else ""
    rows = [decode(line) for line in (root / "events.jsonl").read_bytes().splitlines()]
    require(all(a["ns"] <= b["ns"] for a, b in zip(rows, rows[1:])), "unordered dispatch events")
    jobs = [r["job"] for r in records]
    submitted = [r["identity"] for r in rows if r["event"] == "submitted"]
    entries = ["suite.wasm"] if saved else ["accept.watt", "reject.watt"]
    require([i["job"] for i in submitted] == jobs
            and [i["generation"] for i in submitted] == [r["binding"]["generation"] for r in records]
            and [i["entry"] for i in submitted] == entries
            and all(i["compiler_sha256"] == pins["WATT_BUILD_CLI_SHA256"] for i in submitted),
            "different submitted jobs")
    replies = [r for r in rows if r["event"] == "reply"]
    for n, r in enumerate(replies, 1):
        key = f"call-{n:04d}"
        require(r["key"] == key and positive(r["pid"]) and r["start"] < r["end"] <= r["ns"]
                and r["elapsed_ns"] == r["end"] - r["start"] and r["status"] in (0, 1, 2)
                and (n <= 2 or r["argv"][0] == pins["WATT_BUILD_CLI"])
                and all((root / (key + suffix)).is_file() for suffix in (".stdout", ".stderr")),
                "invalid dispatch client evidence")
    require(replies[0]["argv"] == [unit["binary"], "--list", "--format", "terse"]
            and replies[1]["argv"] == selector(unit) and all(r["status"] == 0 for r in replies[:4])
            and not (root / "call-0001.stderr").read_bytes()
            and SHARDS["EXACT"]["exact_names"]((root / "call-0001.stdout").read_text(), unit["names"])
            and (root / "call-0003.stderr").read_bytes() == PROOF["DIAGNOSTIC"],
            "dispatch discovery or reference differs")
    passed(root, "call-0002", unit)
    pids = {prefix + "list": replies[0]["pid"], prefix + "aux": replies[1]["pid"]}
    sequence = ["spawn", "listening", "supervisor-eof", "reaped"]
    events = [r for r in rows if r["event"] in sequence]
    require([r["event"] for r in events] == sequence * 2, "wrong dispatch lifecycle")
    overlaps = [r for r in rows if r["event"] == "history-during-build"]
    if saved:
        require(not overlaps, "unexpected second job in saved trial")
        saved_evidence(root, pins, records[0], submitted[0], replies, events)
    else:
        overlap, = overlaps
        require((root / "call-0004.stdout").read_bytes() == b"42\n"
                and overlap["job"] == jobs[1] and overlap["previous"] == jobs[0]
                and events[1]["ns"] < overlap["ns"] < events[2]["ns"], "missing reference or running history read")
    profiles = []
    for role, group in zip(roles, (events[:4], events[4:]), strict=True):
        spawn = group[0]
        pid = spawn["pid"]
        require(positive(pid) and all(r["pid"] == pid for r in group) and group[-1]["status"] == 0
                and spawn["argv"] == selector(unit) and spawn["policy"] == digest(root / (role + ".json")),
                "wrong dispatch PID, selector, policy or exit")
        log = passed(root, role, unit)
        require([line for line in log.splitlines() if line.startswith(b"WATT_DISPATCH_")]
                == [f"WATT_DISPATCH_{event} {pid}".encode() for event in ("START", "STOP")],
                "dispatch process did not complete")
        pids[role] = pid
        profiles.append(DISPATCH["raw"](root, role, pid))
    result = dict(event="verified", trial=trial, jobs=jobs, module=module, **{k: pids[k] for k in roles})
    proof = read(root / "verified.json")
    require(rows[-1] == dict(result, ns=rows[-1]["ns"]) and positive(proof["free"]) and proof["free"] >= FLOOR + PROOF["DISK"]
            and proof == dict(result, free=proof["free"], raw=profiles, **DISPATCH["history_seals"](root, saved)),
            "invalid dispatch verdict")
    return pids


def profiles(root, discovery, pids):
    module = discovery["profile"]["module"]
    require(set(pids) == {*CREDIT, "abandon", *AUXILIARY}
            and all(map(positive, pids.values())) and len(set(pids.values())) == len(pids),
            "missing or reused service producer")
    # The interrupted owner never earns credit, even when LLVM flushed its
    # counters on exit. Auxiliary discovery and provisioning are separate.
    excluded = {root / folder / "aux-raw" / f"{label}-{pids[key]}.profraw"
                for key, (folder, label) in AUXILIARY.items()}
    interrupted = root / "loss/interrupted-raw" / f"{module}-{pids['abandon']}.profraw"
    if interrupted.exists():
        excluded.add(interrupted)
    result, credited = {}, {}
    for role in CREDIT:
        pid = pids[role]
        dispatch = role in BUILD or role in SAVED
        prefix = role if dispatch else ""
        name = (prefix + "-" if prefix else "") + f"{module}-{pid}.profraw"
        folder = "s" if role in SAVED else "d"
        path = root / (folder + "/controller-raw" if dispatch else "loss/raw") / name
        raw = SHARDS["profile_record"](path, prefix)
        require(stat.S_IMODE(path.stat().st_mode) == 0o600 and raw["module"] == module and raw["pid"] == pid
                and SHARDS["profile_schema"](path) == discovery["schema_sha256"]
                and SHARDS["profile_record"](path, prefix) == raw, "service raw object or identity changed")
        if not dispatch:
            credited[name] = dict(role=role, pid=pid, sha256=raw["sha256"])
        result[role] = dict(path=str(path.relative_to(root)), profile=raw)
    expected = excluded | {root / row["path"] for row in result.values()}
    require(set(root.rglob("*.profraw")) == expected
            and all({p for p in expected if p.parent == root / folder} == set((root / folder).iterdir())
                    for folder in ("loss/raw", "loss/interrupted-raw", "d/controller-raw", "d/aux-raw",
                                   "s/controller-raw", "s/aux-raw"))
            and read(root / "loss/case-producers.json") == credited, "wrong service profile inventory")
    return result


def producers(root, unit, pins, base):
    pids = {}
    for label in ("loss", "d", "s"):
        folder = root / label
        dispatch, saved = label != "loss", label == "s"
        module = DISPATCH["TARGET_SHA"] if saved else base["reference_sha256"]
        config, controls = controller(folder, pins, module, dispatch, saved)
        records = journal_state(folder, config, controls, dispatch, module, saved)
        if dispatch:
            policy(config, folder, pins, saved)
            pids.update(dispatch_evidence(folder, unit, pins, records, module, saved))
        else:
            pids.update(loss_evidence(folder, unit, module, records, config))
    return dict(approval_sha256=base["approval_sha256"], binary_sha256=unit["binary_sha256"],
                schema_sha256=unit["discovery"]["schema_sha256"], selector=CASE,
                pids=pids, roles=profiles(root, unit["discovery"], pids))


def verify(receipt, work, tree):
    unit, pins, base = inputs(work, receipt, tree)
    root, kept = work / "service", receipt / "service"
    manifest = (root / "SHA256SUMS").read_bytes()
    require(inventory(root) == manifest == (kept / "SHA256SUMS").read_bytes() == inventory(kept),
            "different service evidence")
    record = producers(root, unit, pins, base)
    require(record == read(kept / "producers.json"), "service producer receipt differs")
    selected = []
    for role in CREDIT:
        row = record["roles"][role]
        path = kept / row["path"]
        prefix = role if role in BUILD or role in SAVED else ""
        require(SHARDS["profile_record"](path, prefix) == row["profile"], "different service profile copy")
        selected.append(path)
    return selected


def service_slice():
    uid = os.getuid()
    return PROOF["CGROUP"] / "user.slice" / f"user-{uid}.slice" / f"user@{uid}.service" / "app.slice"


def pending(parent, identity):
    require(parent.resolve(strict=True) == parent and PROOF["identity"](parent) == identity,
            "changed service slice")
    with os.scandir(parent) as entries:
        return sorted((entry.name, entry.inode()) for entry in entries
                      if entry.name.startswith(("watt-generation-", "watt-broker-", "watt-service-"))
                      and entry.name.endswith(".service"))


@contextmanager
def drain(root, label):
    # The manager owns the workers independently of the waiting client.
    # Keep both leases until the controller AND sibling generations vanish,
    # including when the controller could not write even its first receipt.
    parent = service_slice()
    identity = PROOF["identity"](parent)
    locks = GATE["GATE"]["locks"]
    held = locks()
    require(not pending(parent, identity), "service slice already active")
    require(signal.getitimer(signal.ITIMER_REAL) == (0, 0), "unexpected existing launch timer")
    interrupted = set()

    def cancel(signum, frame):
        interrupted.add(signum)

    def timeout(signum, frame):
        raise TimeoutError("service launcher exceeded the controller wait budget")

    handlers = {sig: signal.signal(sig, cancel) for sig in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM)}
    handlers[signal.SIGALRM] = signal.signal(signal.SIGALRM, timeout)
    start = time.monotonic_ns()
    try:
        try:
            require(not interrupted, "interrupted before service launch")
            # Leave the 360 s controller limit and worker deadlines intact.
            # subprocess.run reaps its own local --wait client on timeout.
            signal.setitimer(signal.ITIMER_REAL, 390)
            yield
        finally:
            signal.setitimer(signal.ITIMER_REAL, 0)
            while pending(parent, identity):
                time.sleep(0.25)
            require(locks() == held, "service leases changed")
            save(root / f"{label}-drain.json", dict(parent=str(parent), identity=identity, locks=held,
                 start_ns=start, empty_ns=time.monotonic_ns(), pending=[], interrupted=sorted(interrupted)))
    finally:
        for sig, old in handlers.items():
            signal.signal(sig, old)
    require(not interrupted, "interrupted during service launch or drain")


@contextmanager
def authority(pins, grant):
    # This dedicated launcher has a single thread. Keep extra permissions
    # local to one launch and never put them into Cargo's environment.
    values = dict(pins, WATT_BROKER_PROOF="1", WATT_BROKER_STORAGE="trusted-cooperative",
                  WATT_BROKER_FREE_FLOOR_BYTES=str(FLOOR), **grant)
    original = {key: os.environ.get(key) for key in values}
    try:
        os.environ.update(values)
        yield
    finally:
        for key, value in original.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value


def run(work, receipt):
    raw, plan, _ = approval(work)
    unit, pins, base = inputs(work, receipt, plan["tree"])
    root = work / "service"
    root.mkdir(mode=0o700)
    cpus = os.sched_getaffinity(0)
    try:
        os.sched_setaffinity(0, {4})
        PROOF["verify_tools"](pins, work)
        SHARDS["phase"]("service-withdrawal")
        with drain(root, "loss"), authority(pins, dict(WATT_BROKER_SERVICE_CASES=LOSS)):
            PROOF["launch"](root / "loss", coverage=True, service_cases=True)
        require(approval(work)[0] == raw, "changed dispatch authorization")
        SHARDS["phase"]("service-dispatch")
        with drain(root, "d"), authority(pins, dict(WATT_BROKER_DISPATCH=DISPATCH_GRANT)):
            DISPATCH["launch"](root / "d", coverage=True)
        require(approval(work)[0] == raw, "changed saved dispatch authorization")
        SHARDS["phase"]("service-saved")
        with drain(root, "s"), authority(pins, dict(WATT_BROKER_DISPATCH=DISPATCH_GRANT + "-saved")):
            DISPATCH["launch"](root / "s", coverage=True, saved=True)
        SHARDS["phase"]("service-verify")
        PROOF["verify_tools"](pins, work)
        save(root / "producers.json", producers(root, unit, pins, base))
        require(approval(work)[0] == raw, "changed service authorization")
        save(root / "SHA256SUMS", inventory(root))
        shutil.copytree(root, receipt / "service", symlinks=True)
    finally:
        os.sched_setaffinity(0, cpus)
    print("Verified withdrawal, loss, recovery, build and saved dispatch on seven ordinary unit producers.")


if __name__ == "__main__":
    os.umask(0o077)
    action, scratch, evidence = sys.argv[1:]
    work, receipt = SHARDS["work_directory"](scratch), Path(evidence)
    if action == "preflight":
        approval(work)
    elif action == "run":
        run(work, receipt)
    elif action == "verify":
        print(json.dumps([str(p) for p in verify(receipt, work, approval(work)[1]["tree"])]))
    else:
        sys.exit("expected service preflight, run or verify")
