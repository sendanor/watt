"""Retain and replay the real CLI gate separately from the broker unit producers."""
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
import tempfile
import tomllib

HERE = Path(__file__).resolve().parent
TOOLS = HERE.parent / "tests/build-service/containment"
BROKER = runpy.run_path(str(HERE / "coverage-broker.py"))
GATE = runpy.run_path(str(TOOLS / "selfgate.py"))
PROOF, SHARDS = BROKER["PROOF"], BROKER["SHARDS"]
require, digest, decode = BROKER["require"], BROKER["digest"], BROKER["decode"]
save = PROOF["save"]
CASES = (("a", "normal", False), ("b", "instrumented", False),
         ("c", "normal", True), ("d", "instrumented", True), ("e", "instrumented", True))


def sha(data):
    return hashlib.sha256(data).hexdigest()


def read(path):
    return decode(path.read_bytes())


def inventory(root):
    require(root.resolve(strict=True) == root and root.is_dir(), "invalid selfgate root")
    rows = []
    for path in sorted(root.rglob("*")):
        mode = path.lstat().st_mode
        require(stat.S_ISDIR(mode) or stat.S_ISREG(mode) and path.stat().st_nlink == 1,
                "unexpected selfgate evidence entry")
        if stat.S_ISREG(mode) and path != root / "SHA256SUMS":
            rows.append(f"{digest(path)}  {path.relative_to(root)}\n")
    return "".join(rows).encode()


def approval(work):
    raw, plan, pins = BROKER["approval"](work)
    require(raw == (work / "broker-plan.json").read_bytes() and plan["cpu"] == 4
            and plan["free_floor_bytes"] >= 1 << 30, "unexpected selfgate approval")
    GATE["locks"]()
    GATE["read"](Path(pins["WATT_BUILD_CLI"]), "cli")
    require(all(GATE["mount"](TOOLS / name) == GATE["mount"](work)
                for name in ("selfgate.py", "broker-run.py", "selfgate-peer.py")),
            "selfgate sources outside the reserved mount")
    return raw, plan, pins


def inputs(work, receipt, tree):
    raw = (work / "broker-plan.json").read_bytes()
    plan = decode(raw)
    pins = BROKER["validate"](plan, tree)
    broker = work / "broker"
    require(raw == (broker / "approved.json").read_bytes() == (receipt / "broker/approved.json").read_bytes()
            and plan["cpu"] == 4 and plan["free_floor_bytes"] >= 1 << 30, "selfgate approval differs")
    cli = read(work / "registered-watt.json")["context"]["cli_sha256"]
    unit = read(receipt / "shard-receipts.json")["watt"]
    reference = broker / "reference/reference.wasm"
    require(cli == unit["cli_sha256"] and cli != pins["WATT_BUILD_CLI_SHA256"]
            and digest(reference) == digest(receipt / "broker/reference/reference.wasm")
            == read(broker / "verified.json")["module"], "wrong broker reference or CLI")
    return dict(cpu=plan["cpu"], floor=plan["free_floor_bytes"], approval_sha256=sha(raw),
                normal=pins["WATT_BUILD_CLI"], normal_sha256=pins["WATT_BUILD_CLI_SHA256"],
                instrumented=str(work / "selfgate-cli"), instrumented_sha256=cli,
                reference=str(reference), reference_sha256=digest(reference),
                systemd_run=pins["WATT_SYSTEMD_RUN"], systemd_run_sha256=pins["WATT_SYSTEMD_RUN_SHA256"])


def discover(folder, cli):
    folder.mkdir(mode=0o700)
    argv = [str(cli), "--version"]
    env = {"LLVM_PROFILE_FILE": str(folder / "%m-%p.profraw"), "RAYON_NUM_THREADS": "1"}
    with subprocess.Popen(argv, cwd=folder, env=env, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
        try:
            stdout, stderr = proc.communicate(timeout=30)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.communicate()
            raise
    save(folder / "stdout", stdout)
    save(folder / "stderr", stderr)
    save(folder / "exit.json", dict(pid=proc.pid, argv=argv, status=proc.returncode, sha256=digest(cli)))


def discovery(folder, pins):
    result = read(folder / "exit.json")
    version = tomllib.loads((HERE.parent / "Cargo.toml").read_text())["package"]["version"]
    require(result == dict(pid=result["pid"], argv=[pins["instrumented"], "--version"],
                           status=0, sha256=pins["instrumented_sha256"])
            and (folder / "stdout").read_bytes() == f"watt {version}\n".encode()
            and not (folder / "stderr").read_bytes(), "invalid CLI discovery")
    path, = folder.glob("*.profraw")
    profile = SHARDS["profile_record"](path)
    require(profile["pid"] == result["pid"], "wrong CLI discovery profile")
    return path, dict(profile=profile, schema_sha256=SHARDS["profile_schema"](path))


def controller(root, pins):
    req = read(root / "request.json")
    request_sha = digest(root / "request.json")
    records = req["records"]
    require(read(root / "inputs.json") == pins and req["approval_sha256"] == pins["approval_sha256"]
            and req["cpu"] == 4 and req["floor"] == pins["floor"]
            and req["storage"] == "trusted-cooperative"
            and re.fullmatch(r"watt-generation-1-[0-9a-f]{32}\.service", req["unit"]),
            "invalid selfgate request")
    names = ("normal", "instrumented", "reference", "systemd_run")
    paths = dict(inputs=root / "inputs.json", launch=TOOLS / "selfgate.py",
                 python=Path("/proc/self/exe").resolve(), broker=TOOLS / "broker-run.py",
                 peer=TOOLS / "selfgate-peer.py")
    require(set(records) == set(paths) | set(names), "selfgate input set differs")
    for name in names:
        require(records[name]["path"] == pins[name] and records[name]["sha256"] == pins[name + "_sha256"],
                "selfgate pin differs")
    for name, path in paths.items():
        require(records[name]["path"] == str(path) and records[name]["sha256"] == digest(path),
                "selfgate tool changed")
    outer = req["outer"]
    inner = read(root / "controller-mounts.json")
    lock = (root.parent / ".watt-test-lock").lstat()
    require(len(req["locks"]) == 2 and req["locks"][0] != req["locks"][1]
            and req["locks"][1] == [lock.st_dev, lock.st_ino]
            and [root.stat().st_dev, root.stat().st_ino] == req["root"][:2],
            "different selfgate run or reservation")
    require(outer["root"] == req["root"] and outer["files"] == {k: v["mount"] for k, v in records.items()}
            and inner["files"].keys() == records.keys(), "wrong selfgate outer inventory")
    current = {k: dict(v, mount=inner["files"][k]) for k, v in records.items()}
    pairs = GATE["correspondence"](outer, inner, records, current)
    state = read(root / "controller.json")
    unit = Path(state["unit"])
    need = pins["floor"] + (64 << 20)
    require(min(req["free"], state.pop("free")) >= need and unit.is_relative_to(Path("/sys/fs/cgroup"))
            and unit.name == req["unit"] and state["cpu"] == 4
            and state["mounts"] == dict(outer=outer, inner=inner, pairs=pairs)
            and state["namespace"] == inner["namespace"] and state["mount"] == inner["root"][2]
            and state["unit_mount"] == inner["cgroup"][2]
            and state["values"] == {"cpu.max": "100000 100000", "memory.max": str(1 << 30),
                                    "memory.swap.max": "0", "pids.max": "48"}
            and re.fullmatch("[0-9a-f]{32}", state["invocation"]) and int(state["invocation"], 16),
            "selfgate controller differs")
    pre = read(root / "preflight.json")
    stamp = pre["root"]
    handoff = sha(json.dumps(stamp, sort_keys=True).encode())
    require(pre["cwd"] == pre["resolved_root"] == str(root)
            and pre["member"] == "0::/" + str(unit.relative_to("/sys/fs/cgroup"))
            and pre["request_sha256"] == request_sha and pre["affinity"] == [4]
            and pre["namespace"] == state["namespace"] and pre["invocation"] == state["invocation"]
            and pre["root_mount"] == state["mount"] and pre["outer"] == outer
            and stamp["identity"][:2] == req["root"][:2] and stamp["path"] == str(root)
            and read(root / "launch.json") == GATE["command_for"](root, req, request_sha, handoff),
            "different selfgate launch")
    launch = read(root / "launch-status.json")
    retired = read(root / "retired.json")
    compared = read(root / "compared.json")
    require(launch["rc"] == retired["rc"] == 0 and not retired["interrupted"]
            and launch["start_ns"] < launch["stop_ns"] <= retired["gone_ns"]
            and all(state[k] == retired[k] for k in ("unit", "invocation", "identity"))
            and compared["controller"] == state and compared["request_sha256"] == request_sha
            and set(compared["results"]) == set("abcde")
            and read(root / "verified.json") == dict(event="verified", unit=req["unit"], gone=True,
                invocation=state["invocation"], request_sha256=request_sha,
                compared_sha256=digest(root / "compared.json"), elapsed_ns=launch["stop_ns"]-launch["start_ns"]),
            "missing launch, retirement or comparison")
    end = launch["start_ns"]
    for name, tool, extra in CASES:
        start, done = read(root / f"{name}.start.json"), read(root / f"{name}.done.json")
        require(done == compared["results"][name] and start["request_sha256"] == request_sha
                and start["tool"] == done["tool"] == tool and start["extra"] is done["extra"] is extra
                and start["directory"][2] == state["mount"] and min(start["free"], done["free"]) >= need
                and end <= start["start_ns"] == done["start_ns"] < done["stop_ns"] <= launch["stop_ns"]
                and digest(root / name / "verified.json") == done["verified_sha256"],
                "selfgate case order or identity differs")
        end = done["stop_ns"]
    return state, records, compared["results"]

def canonical_request(case, state, pid, compiler):
    # Re-encode broker-run.gate_request using the retained workspace inodes
    # and the recorded leaf identity. The controller cgroup must be gone.
    unit, invocation = Path(state["unit"]), state["invocation"]
    work, profiles = case / "gate-work", case / "gate-profiles"
    ACCEPT = PROOF["ACCEPT"]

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
                work_id=PROOF["identity"](work), profile_id=PROOF["identity"](profiles),
                output_limit=65536, host_limits={})
    binding = dict(generation=1, submission=[1] * 32, ticket=[2] * 32)
    dev, ino = state["identity"]
    leaf = dict(binding=binding, unit=unit.name, invocation=invocation, cgroup=str(unit),
                device=dev, inode=ino, mount=state["unit_mount"], gate_mount=state["unit_mount"],
                main_pid=pid,
                plan=list(hashlib.sha256(b"watt-gated-build-plan-v1\0" + encode(plan)).digest()))
    return encode(dict(leaf=leaf, plan=plan))


def check_case(case, state, records, timing, tool, extra, reference):
    reply, status = read(case / "verified.json"), read(case / "exit.json")
    ident = read(case / "identity.json")
    pid, child = reply["gate_pid"], reply["child_pid"]
    cli = records[tool]
    instrumented = tool == "instrumented"
    rogue = "worker-raw/extra" if case.name == "d" else "gate-profiles/extra"
    image = cli["identity"]
    require(status == dict(pid=pid, status=2 if extra else 0, expired=False)
            and ident["parent"] == state["controller_pid"] and ident["controls"] == state["values"]
            and ident["mount"] == state["unit_mount"] and ident["runtime_ms"] == 10_000
            and all(ident[k] == state[k] for k in ("unit", "identity", "namespace", "invocation"))
            and ident["instrumented"] is instrumented and ident["extra"] is extra
            and ident["extra_path"] == (rogue if extra else None)
            and ident["reference_sha256"] == sha(reference)
            and ident["argv"] == [cli["path"], "--watt-generation-gate"]
            and ident["image"] == image[:4] + [1] + image[4:]
            and ident["sha256"] == reply["sha256"] == cli["sha256"]
            and reply["event"] == ("refused" if extra else "verified")
            and not (case / "gate.stdout").read_bytes(), "invalid selfgate identity, exit or command")
    work = case / "gate-work"
    roots = ident["roots"]
    request = (case / "gate-request.bin").read_bytes()
    dirs = (work, work / "input", case / "gate-profiles", case / "raw", case / "worker-raw")
    require(request == canonical_request(case, state, pid, cli["sha256"])
            and roots == {str(d): PROOF["identity"](d) for d in dirs}
            and (work / "input/accept.watt").read_bytes() == PROOF["ACCEPT"]
            and set((work / "input").iterdir()) == {work / "input/accept.watt"},
            "selfgate request, source or leaf differs")
    log = [decode(line) for line in (case / "events.jsonl").read_bytes().splitlines()]
    steps = ["before_popen", "popen", "peer", "sent", "reply"]
    steps += ["frame_eof", "refused"] if extra else ["ready_checked", "GO", "frame_eof", "receipt"]
    steps.append("reaped_output_eof")
    events = {line["event"]: line for line in log}
    times = [line["ns"] for line in log]
    require([line["event"] for line in log] == steps and sorted(times) == times
            and timing["start_ns"] <= times[0] <= times[-1] <= timing["stop_ns"]
            and events["popen"]["pid"] == pid and events["peer"]["credentials"] == [pid, os.getuid(), os.getgid()]
            and events["peer"]["invocation"] == state["invocation"]
            and events["sent"]["request_sha256"] == sha(request)
            and events["reply"]["tag"] == ("00" if extra else "01")
            and all(events["reaped_output_eof"][k] == v for k, v in status.items()),
            "selfgate handshake, EOF or reap differs")
    result = work / "result.wasm"
    err = (case / "gate.stderr").read_bytes()
    require(set(work.iterdir()) == ({work / "input"} if extra else {work / "input", result}),
            "unexpected selfgate output")
    if extra:
        reason = (b"gated build verify worker and materialized sources: unexpected gate coverage producer"
                  if case.name == "d" else b"gated build validate plan: unexpected producer in uninstrumented build")
        body = len(reason).to_bytes(2, "little") + reason
        require(child is None and reply["module_sha256"] is None
                and (case / "refusal.bin").read_bytes() == b"\0" + body
                and events["refused"]["reason"] == reason.decode()
                and err == b"error: " + reason.split(b": ", 1)[1] + b"\n"
                and (case / rogue).read_bytes() == b"unexpected file\n"
                and not (case / "ready.bin").exists() and not (case / "gate-result.bin").exists(),
                "invalid producer rejection")
    else:
        body = (case / "gate-result.bin").read_bytes()
        seal = hashlib.sha256(b"watt-gated-build-v1\0" + request).digest()
        require(not err and not (case / "refusal.bin").exists()
                and (case / "ready.bin").read_bytes() == b"\x01" + seal
                and events["ready_checked"]["seal"] == seal.hex()
                and events["GO"]["grant_ns"] == 10_000_000_000
                and PROOF["gate_frame"](body, request, reference) == child == events["receipt"]["child_pid"]
                and events["receipt"]["child_exit"] == 0 and result.read_bytes() == reference
                and reply["module_sha256"] == sha(reference) == events["receipt"]["module_sha256"],
                "invalid gated build receipt")
    require(events["frame_eof"]["sha256"] == sha(body) and events["frame_eof"]["size"] == len(body),
            "selfgate frame differs at EOF")
    raw = read(case / "raw.json")
    expected = {"gate": pid} if instrumented else {}
    if instrumented and not extra:
        expected["worker"] = child
    require(raw.keys() == expected.keys(), "wrong selfgate producer roles")
    files = {case / rogue} if extra else set()
    for role, folder in (("gate", "raw"), ("worker", "worker-raw")):
        row = raw.get(role, {})
        require(reply[role + "_raw"] == row.get("path") and reply[role + "_raw_sha256"] == row.get("sha256"),
                "wrong selfgate producer receipt")
        if role in expected:
            path = case / row["path"]
            info = path.lstat()
            require(path.parent == case / folder and row["pid"] == expected[role]
                    and row["metadata"] == [info.st_dev, info.st_ino, info.st_mode, info.st_uid, info.st_nlink,
                                            info.st_size, info.st_mtime_ns, info.st_ctime_ns],
                    "changed original selfgate producer")
            files.add(path)
    require({p for name in ("gate-profiles", "raw", "worker-raw") for p in (case / name).iterdir()} == files,
            "unexpected profile directory contents")
    return [pid] if extra else [pid, child]


def producers(root, pins, live=False):
    state, records, results = controller(root, pins)
    discovery_path, discovered = discovery(root / "discovery", pins)
    reference = Path(pins["reference"]).read_bytes()
    pids = [state["controller_pid"], discovered["profile"]["pid"]]
    profiles = {}
    paths = {discovery_path}
    for name, tool, extra in CASES:
        case = root / name
        pids.extend(check_case(case, state, records, results[name], tool, extra, reference))
        for role, row in read(case / "raw.json").items():
            path = case / row["path"]
            profile = SHARDS["profile_record"](path)
            require(profile["module"] == discovered["profile"]["module"] == row["module"]
                    and profile["pid"] == row["pid"] and profile["sha256"] == row["sha256"]
                    and SHARDS["profile_schema"](path) == discovered["schema_sha256"]
                    and SHARDS["profile_record"](path) == profile, "different CLI producer or schema")
            profiles[name + "-" + role] = dict(path=str(path.relative_to(root)), profile=profile)
            paths.add(path)
    require(len(pids) == len(set(pids)) == 9 and all(type(pid) is int and pid > 0 for pid in pids)
            and (not live or all(not Path(f"/proc/{pid}").exists() for pid in pids))
            and set(profiles) == {"b-gate", "b-worker", "d-gate", "e-gate"}
            and paths == set(root.rglob("*.profraw"))
            and len({(p.stat().st_dev, p.stat().st_ino) for p in paths}) == 5,
            "selfgate PID, lifetime or profile inventory differs")
    return dict(discovery=discovered, roles=profiles)


def inspect_roles(root, roles, cli=None):
    # This is separate from the joint merge. Check the actual branch with each
    # positive role in isolation: the self gate returns here, the compiler cannot.
    main = HERE.parent / "src/main.rs"
    source = main.read_text().splitlines()
    line, = [i + 2 for i, text in enumerate(source) if text.strip().endswith("::serve_self()?;")]
    require(source[line - 1].strip() == "return Ok(0);", "CLI gate marker changed")
    for role, expected in (("b-gate", b"1"), ("b-worker", b"0")):
        path = root / roles[role]["path"]
        report = root / (role + ".show")
        if cli is not None:
            with tempfile.TemporaryDirectory(dir=root.parent) as temp:
                data = Path(temp) / "role.profdata"
                for cmd in (["llvm-profdata", "merge", "-failure-mode=any", "-sparse", path, "-o", data],
                            ["llvm-cov", "show", cli, "-instr-profile=" + str(data), main]):
                    result = subprocess.run(cmd, check=True, capture_output=True, timeout=60, pass_fds=(7, 9))
                    require(not result.stderr, "LLVM reported selfgate profile mismatch")
            save(report, result.stdout)
        show = report.read_bytes()
        marker = rb"^\s*%d\|\s*([0-9]+)\|\s*return Ok\(0\);" % line
        require(re.findall(marker, show, re.M) == [expected], "wrong CLI gate/worker counter")


def cargo_cli():
    return Path(os.environ["CARGO_TARGET_DIR"]).resolve(strict=True) / "debug/watt"


def verify(receipt, work, tree):
    root, kept = work / "selfgate", receipt / "selfgate"
    pins = inputs(work, receipt, tree)
    binary = receipt / "watt.instrumented"
    if not binary.exists():
        binary = cargo_cli()
    require(digest(binary) == digest(Path(pins["instrumented"])) == pins["instrumented_sha256"],
            "selfgate CLI differs from linked ordinary object")
    manifest = (root / "SHA256SUMS").read_bytes()
    require(inventory(root) == manifest == (kept / "SHA256SUMS").read_bytes() == inventory(kept),
            "selfgate receipt inventory differs")
    # Replay inode evidence in the retained original. The copy must have
    # identical bytes but distinct inodes and is the sole merge input.
    record = producers(root, pins)
    require(record == read(kept / "producers.json"), "selfgate producer list differs")
    inspect_roles(kept, record["roles"])
    selected = []
    for key in ("b-gate", "b-worker", "d-gate", "e-gate"):
        row = record["roles"][key]
        path = kept / row["path"]
        require(SHARDS["profile_record"](path) == row["profile"], "selfgate profile copy differs")
        selected.append(path)
    return selected


def run(work, receipt):
    raw, plan, _ = approval(work)
    os.sched_setaffinity(0, {plan["cpu"]})
    pins = inputs(work, receipt, plan["tree"])
    original, cli = cargo_cli(), Path(pins["instrumented"])
    require(digest(original) == pins["instrumented_sha256"] and raw == (work / "broker-plan.json").read_bytes(),
            "selfgate Cargo object or approval changed")
    SHARDS["phase"]("selfgate-discovery")
    with original.open("rb") as source, cli.open("xb") as target:
        shutil.copyfileobj(source, target)
        target.flush()
        os.fchmod(target.fileno(), 0o500)
        os.fsync(target.fileno())
    require(digest(cli) == pins["instrumented_sha256"], "wrong private selfgate executable")
    folder = work / "selfgate-discovery"
    discover(folder, cli)
    discovery(folder, pins)
    root = work / "selfgate"
    SHARDS["phase"]("selfgate-launch")
    GATE["launch"](root, pins)
    SHARDS["phase"]("selfgate-verify")
    folder.rename(root / "discovery")
    record = producers(root, pins, live=True)
    save(root / "producers.json", record)
    inspect_roles(root, record["roles"], cli)
    require(approval(work)[0] == raw and digest(original) == pins["instrumented_sha256"],
            "selfgate authorization or binary changed")
    save(root / "SHA256SUMS", inventory(root))
    shutil.copytree(root, receipt / "selfgate", symlinks=True)
    print("Verified five selfgate controls and four CLI producers. Discovery excluded.")


if __name__ == "__main__":
    os.umask(0o077)
    action, scratch, evidence = sys.argv[1:]
    work = SHARDS["work_directory"](scratch)
    receipt = Path(evidence)
    if action == "preflight":
        approval(work)
    elif action == "run":
        run(work, receipt)
    elif action == "verify":
        print(json.dumps([str(p) for p in verify(receipt, work, approval(work)[1]["tree"])]))
    else:
        sys.exit("expected selfgate preflight, run or verify")
