"""One authorized broker supplement on the exact ordinary Cargo unit object."""
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import stat
import subprocess
import sys

HERE = Path(__file__).resolve().parent
SHARDS = runpy.run_path(str(HERE / "coverage-shards.py"))
PROOF = runpy.run_path(str(HERE.parent / "tests/build-service/containment/broker-run.py"))
SERVICE_CASES = "withdraw-loss-recover-dispatch-saved"
CASE = PROOF["COVERAGE_CASE"]
require, digest = SHARDS["require"], SHARDS["digest"]


def decode(data):
    return json.loads(data, object_pairs_hook=SHARDS["unique_pairs"])


def validate(plan, tree):
    require(set(plan) == {"tree", "cpu", "storage", "free_floor_bytes", "trust", "tools", "service_cases"}
            and plan["service_cases"] == SERVICE_CASES
            and plan["tree"] == tree and plan["storage"] == "trusted-cooperative"
            and plan["trust"] == "cooperative-user-manager"
            and type(plan["cpu"]) is int and plan["cpu"] >= 0
            and type(plan["free_floor_bytes"]) is int
            and 0 < plan["free_floor_bytes"] <= 2**64 - 1 - PROOF["DISK"],
            "invalid broker operator approval")
    names = {"WATT_SYSTEMCTL", "WATT_SYSTEMD_RUN", "WATT_BUILD_CLI"}
    pins = plan["tools"]
    require(set(pins) == names | {name + "_SHA256" for name in names}
            and all(isinstance(value, str) for value in pins.values())
            and all(Path(pins[name]).is_absolute() and len(pins[name + "_SHA256"]) == 64
                    and all(c in "0123456789abcdef" for c in pins[name + "_SHA256"]) for name in names),
            "invalid broker tool pins")
    return dict(pins, WATT_GATE=pins["WATT_BUILD_CLI"], WATT_GATE_SHA256=pins["WATT_BUILD_CLI_SHA256"])


def approval(work):
    require(not any(k in os.environ for k in ("WATT_BROKER_PROOF", "WATT_BROKER_COVERAGE_ROLE")),
            "do not export proof authority into the Cargo suite")
    path = Path(os.environ["WATT_COVERAGE_BROKER_PLAN"])
    require(path.is_absolute() and path.resolve(strict=True) == path and path.is_file(),
            "expected canonical broker approval file")
    data = path.read_bytes()
    require(hashlib.sha256(data).hexdigest() == os.environ["WATT_COVERAGE_BROKER_PLAN_SHA256"],
            "reviewed broker approval digest differs")
    plan = decode(data)
    tree = subprocess.check_output(["git", "rev-parse", "HEAD^{tree}"], text=True, pass_fds=(9,)).strip()
    pins = validate(plan, tree)
    require(plan["cpu"] in os.sched_getaffinity(0), "broker CPU outside existing reservation")
    require(Path(pins["WATT_BUILD_CLI"]) != Path.cwd() / "target/debug/watt",
            "keep the sealed normal CLI separate from the instrumented build")
    PROOF["capacity"](work, plan["free_floor_bytes"])
    PROOF["verify_tools"](pins, work, names=PROOF["TOOLS"][:-1])
    return data, plan, pins


def producer_records(root, unit, proof_binary):
    cases = unit["names"]
    require(cases.count(CASE) == 1, "operator case missing from ordinary discovery")
    results = {}
    for step, count in (("provision", 1), ("restart", 2), ("gate", 1)):
        record = decode((root / (step + ".json")).read_bytes())
        out = (root / (step + ".stdout")).read_bytes()
        summary = (f"test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; "
                   f"{len(cases)-1} filtered out;").encode()
        require(record["argv"] == [proof_binary, "--exact", CASE, "--nocapture", "--test-threads=1"]
                and record["status"] == 0 and not (root / (step + ".stderr")).read_bytes()
                and out.count(summary) == out.count(b"test result: ") == count
                and out.count(f"test {CASE} ...".encode()) == count,
                f"wrong operator {step} producer result")
        results[step] = record["pid"]
    output = (root / "restart.stdout").read_bytes()
    module = (root / "reference/reference.wasm").read_bytes()
    results["producer"] = PROOF["witnesses"](output, root / "service.json", module, results["restart"])
    gate = (root / "gate-request.bin").read_bytes()
    leaf = decode(gate)["leaf"]
    controller = decode((root / "controller.json").read_bytes())
    require(leaf["main_pid"] == results["gate"] and leaf["cgroup"] == controller["unit"]
            and [leaf["device"], leaf["inode"]] == controller["identity"]
            and leaf["invocation"] == controller["invocation"]
            and bytes(decode(gate)["plan"]["compiler"]).hex() ==
            decode((root / "request.json").read_bytes())["pins"]["WATT_BUILD_CLI_SHA256"],
            "gate identity differs")
    child = PROOF["gate_frame"]((root / "gate-result.bin").read_bytes(), gate, module)
    require(child not in results.values(), "reused gate worker identity")
    require(len(set(results.values())) == 4 and all(type(pid) is int and pid > 0 for pid in results.values()),
            "reused or invalid operator PID")
    return results


def profiles(root, discovery, producers):
    raw = root / "raw"
    require(raw.resolve() == raw and raw.is_dir(), "missing operator profiles")
    paths = sorted(raw.iterdir())
    require(len(paths) == len(producers) and set(root.rglob("*.profraw")) == set(paths),
            "missing or extra broker profile")
    records = [SHARDS["profile_record"](path) for path in paths]
    result = {}
    for role, pid in producers.items():
        record = SHARDS["leader_record"](records, pid, discovery["profile"]["module"])
        path = raw / record["id"]
        require(SHARDS["profile_schema"](path) == discovery["schema_sha256"]
                and SHARDS["profile_record"](path) == record, "broker profile schema or identity differs")
        result[role] = record
    return result


def verify_ledger(root, original, config, controller):
    # The retained copy gets new inodes. Replay the header against the
    # controller's namespace and the original identities, not this checkout.
    initial = (root / "ledger-1.tsv").read_bytes()
    final = (root / "ledger-4.tsv").read_bytes()
    service = decode((root / "service.json").read_bytes())
    epoch = service["admission"]["epoch"]
    config["admission"]["epoch"] = epoch
    require(re.fullmatch("[0-9a-f]{32}", epoch) and service == config,
            "broker epoch or policy differs")
    values = initial.decode().strip().split("\t")
    require(len(values) == 13 and all(v.isdecimal() and int(v) > 0 for v in values[1:3]),
            "invalid ledger gate")
    budget = config["admission"]["budget"]
    same = [*values[1:3], epoch, *controller["namespace"], controller["mount"],
            *budget["cpus"], budget["memory_bytes"], budget["disk_bytes"], budget["tasks"], budget["jobs"]]

    def row(*fields):
        return ("\t".join(map(str, fields)) + "\n").encode()

    require(initial == row("watt-admission-v3", *same, 1)
            and final == (root / "ledger/ledger").read_bytes(),
            "broker ledger snapshot differs")
    magic, payload = (root / "journal/journal").read_bytes().split(b"\n", 1)
    require(magic == b"WATT build journal v2" and payload[:32] == hashlib.sha256(payload[32:]).digest(),
            "invalid broker journal digest")
    journal = decode(payload[32:])
    binding = bytes(journal["binding"])
    states = [record["state"] for record in journal["records"]]
    require(len(binding) == 32 and [(s["state"], s["status"]) for s in states] ==
            [("Terminal", "Cancelled"), ("WorkerTerminal", "Succeeded"), ("WorkerTerminal", "Failed")],
            "incomplete broker retirement")
    # Bind each reserve to the live manifest. The retained copy's physical
    # allocation cannot recover the original filesystem's block counts.
    prefix = b"WATT_BROKER_WITNESS "
    witness, = [decode(line[len(prefix):]) for line in (root / "restart.stdout").read_bytes().splitlines()
                if line.startswith(prefix)]
    total = 0
    for record, job in zip(journal["records"][1:], witness["jobs"][1:], strict=True):
        state = record["state"]
        envelope = decode(bytes(state["envelope"]))
        require(len(envelope) == 5 and envelope[2] == "supervised-build-v1"
                and record["job"] == job["job"] and envelope[1] == decode(bytes(job["manifest"])),
                "retained manifest differs from live broker")
        reserve = PROOF["retention_reserve"]([item["length"] for item in envelope[1]])
        require(type(state["retained_bytes"]) is int and state["retained_bytes"] == reserve
                and 0 < reserve <= config["admission"]["worker"]["disk_bytes"],
                "invalid retained storage reserve")
        total += reserve
    rows = final.decode().splitlines()
    require(len(rows) == 2, "unexpected surviving ticket")
    store = rows[1].split("\t")
    require(len(store) == 6 and all(v.isdecimal() and int(v) > 0 for v in store[2:4])
            and final == row("watt-admission-v5", *same, 4)
            + row("store", os.fsencode(original / "products").hex(), *store[2:4], binding.hex(), total),
            "broker retained ledger differs")


def verify_receipts(root, request):
    result = decode((root / "verified.json").read_bytes())
    need = request["floor"] + PROOF["DISK"]
    require(result.get("event") == "verified" and type(result.get("free")) is int
            and result["free"] >= need and result.get("module") == digest(root / "reference/reference.wasm")
            and result.get("output_sha256") == digest(root / "restart.stdout"),
            "broker final event, headroom, module or output differs")
    launch = decode((root / "launch.json").read_bytes())
    quota = PROOF["controller_quota"](request["cpu"], True)
    require((root / "launch-status.json").read_bytes() == b"0\n"
            and launch[0] == request["pins"]["WATT_SYSTEMD_RUN"] and launch[-3] == "--controller"
            and launch[-1] == digest(root / "request.json")
            and [arg for arg in launch if arg.startswith("--property=CPUAffinity=")] ==
            [f'--property=CPUAffinity={request["cpu"]}']
            and [arg for arg in launch if arg.startswith("--property=CPUQuota")] ==
            [f"--property=CPUQuota={quota // 1000}%", "--property=CPUQuotaPeriodSec=100ms"]
            and f'--unit={request["unit"]}' in launch, "broker launcher did not confirm these results")
    original = Path(launch[-2])
    controller = decode((root / "controller.json").read_bytes())
    unit = Path(controller["unit"])
    require(original.is_absolute() and unit.is_relative_to(PROOF["CGROUP"])
            and unit.name == request["unit"] and controller["cpu"] == request["cpu"]
            and re.fullmatch("[0-9a-f]{32}", controller["invocation"])
            and controller["invocation"] != "0" * 32
            and type(controller["free"]) is int and controller["free"] >= need
            and len(controller["namespace"]) == 2
            and all(type(v) is int and v > 0 for v in [*controller["namespace"], controller["mount"]])
            and controller["values"] == {"cpu.max": f"{quota} 100000", "memory.max": str(PROOF["MEMORY"]),
                                         "memory.swap.max": "0", "pids.max": str(PROOF["TASKS"])},
            "broker controller identity, headroom or limits differ")
    config = PROOF["configuration"](original, request["pins"], request["cpu"], unit, request["floor"], coverage=True)
    require(config == decode((root / "plan.json").read_bytes()), "broker initial policy differs")
    verify_ledger(root, original, config, controller)


def verify(root, unit, tree):
    plan = decode((root / "approved.json").read_bytes())
    pins = validate(plan, tree)
    request = decode((root / "request.json").read_bytes())
    actual = request["pins"]
    require(request["coverage"] is True and request["cpu"] == plan["cpu"]
            and request["floor"] == plan["free_floor_bytes"]
            and actual == dict(pins, BROKER_PROOF=unit["binary"], BROKER_PROOF_SHA256=unit["binary_sha256"])
            and actual["WATT_BUILD_CLI_SHA256"] not in (unit["binary_sha256"], unit["cli_sha256"]),
            "broker request not bound to approved normal CLI and ordinary unit")
    verify_receipts(root, request)
    pids = producer_records(root, unit, actual["BROKER_PROOF"])
    return profiles(root, unit["discovery"], pids)


def verified_gate(receipt, work, tree):
    # Load lazily: the self-gate also uses this module's approval checks.
    gate = runpy.run_path(str(HERE / "coverage-selfgate.py"))
    paths = gate["verify"](receipt, work, tree)
    require(len(paths) == len(set(paths)) == 4 and all(
        path.resolve(strict=True) == path and path.is_file() and path.suffix == ".profraw"
        and path.is_relative_to(receipt / "selfgate") for path in paths),
        "unexpected self-gate merge inputs")
    return {path: digest(path) for path in paths}



def verified_service(receipt, work, tree):
    service = runpy.run_path(str(HERE / "coverage-service.py"))
    paths = service["verify"](receipt, work, tree)
    require(len(paths) == len(set(paths)) == 7 and all(
        path.resolve(strict=True) == path and path.is_file() and path.suffix == ".profraw"
        and path.is_relative_to(receipt / "service") for path in paths),
        "unexpected service merge inputs")
    return {path: digest(path) for path in paths}


def collect(work, receipt):
    raw, plan, pins = approval(work)
    require((work / "broker-plan.json").read_bytes() == raw, "changed broker plan after preflight")
    unit = decode((receipt / "shard-receipts.json").read_bytes())["watt"]
    binary = Path(unit["binary"])
    require(binary.resolve(strict=True) == binary
            and (work / "unit-object").read_text() == str(binary) + "\n"
            and digest(binary) == unit["binary_sha256"]
            and CASE in unit["names"] and pins["WATT_BUILD_CLI_SHA256"] != unit["cli_sha256"],
            "unexpected broker coverage inputs")
    # Only this child controller gets the private authority. Preserve the
    # existing host reservation while narrowing this launcher to one CPU.
    os.sched_setaffinity(0, {plan["cpu"]})
    launch_env = os.environ.copy()
    os.environ.update(pins, BROKER_PROOF=str(binary), BROKER_PROOF_SHA256=unit["binary_sha256"],
                      WATT_BROKER_PROOF="1", WATT_BROKER_STORAGE=plan["storage"],
                      WATT_BROKER_FREE_FLOOR_BYTES=str(plan["free_floor_bytes"]))
    root = work / "broker"
    SHARDS["phase"]("broker-launch")
    PROOF["launch"](root, coverage=True)
    SHARDS["phase"]("broker-verify")
    require(digest(binary) == unit["binary_sha256"], "broker test object changed")
    PROOF["save"](root / "approved.json", raw)
    records = verify(root, unit, plan["tree"])
    PROOF["save"](root / "producers.json", records)
    kept = receipt / "broker"
    # Retain exactly the byte witnesses, storage and producer evidence.
    inventory = []
    for path in sorted(root.rglob("*")):
        mode = path.lstat().st_mode
        require(stat.S_ISREG(mode) or stat.S_ISDIR(mode), "unexpected broker proof file")
        if stat.S_ISREG(mode):
            inventory.append(f"{digest(path)}  {path.relative_to(root)}\n")
    PROOF["save"](root / "SHA256SUMS", "".join(inventory).encode())
    shutil.copytree(root, kept, symlinks=True)
    require(verify(kept, unit, plan["tree"]) == records, "copied broker profiles differ")
    # These are fresh unit processes. Never collect the deliberately
    # interrupted controller or the provision helpers by globbing raw files.
    subprocess.run([sys.executable, "-IB", HERE / "coverage-service.py", "run", work, receipt],
                   check=True, env=launch_env, pass_fds=(7, 9))
    service = verified_service(receipt, work, plan["tree"])
    # The CLI proof inherits the original operator approval and both
    # leases, without broker unit-test authority or a coverage role.
    subprocess.run([sys.executable, "-IB", HERE / "coverage-selfgate.py", "run", work, receipt],
                   check=True, env=launch_env, pass_fds=(7, 9))
    gate = verified_gate(receipt, work, plan["tree"])
    return unit, records, service, gate, plan["tree"]


def run(work, receipt):
    unit, records, service, gate, tree = collect(work, receipt)
    kept = receipt / "broker"
    binary = Path(unit["binary"])
    # Keep separate producer inventories. Pass LLVM exactly the approved
    # profiles, never an ambient recursive wildcard over worker scratch.
    shards = decode((receipt / "shard-receipts.json").read_bytes())
    ordinary = [work / name for shard in shards.values() for name in shard["profiles"]]
    require(set(ordinary) == set(work.glob("*.profraw")) and len(ordinary) == len(set(ordinary)),
            "changed sharded inventory before broker merge")
    selected = [kept / "raw" / record["id"] for record in records.values()]
    inputs = [*ordinary, *selected, *service, *gate]
    require(len({(p.stat().st_dev, p.stat().st_ino) for p in inputs}) == len(inputs),
            "aliased profile in ordinary merge")
    SHARDS["phase"]("ordinary-merge")
    subprocess.run(["llvm-profdata", "merge", "-failure-mode=any", "-sparse", *inputs,
                    "-o", work / "merged"], check=True, pass_fds=(7, 9))
    SHARDS["phase"]("ordinary-merged")
    require(verified_service(receipt, work, tree) == service,
            "changed service profiles during merge")
    require(all(digest(path) == sha for path, sha in gate.items()),
            "changed self-gate profiles during merge")
    require(profiles(kept, unit["discovery"], producer_records(kept, unit, str(binary))) == records,
            "changed broker profiles during merge")

    print("Verified operator broker restart on four ordinary unit producers.")


if __name__ == "__main__":
    action, scratch, evidence = sys.argv[1:]
    work = SHARDS["work_directory"](scratch)
    if action == "preflight":
        PROOF["save"](work / "broker-plan.json", approval(work)[0])
    elif action == "run":
        run(work, Path(evidence))
    else:
        sys.exit("expected broker preflight or run")
