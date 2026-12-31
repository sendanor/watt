"""One reviewed continuation of the ordinary test dispatch, never a build cache.

--group-base precedes Cargo. --group-review runs after Cargo and all lease
holders exit. --group-resume SHA256 takes the independently reviewed digest
of group-review.json, under a fresh exclusive open of the *same* fd9 lease.
All three use the original shell environment, including WATT_TEST_SCRATCH.
No code from the retained directory is imported.
"""
from concurrent.futures import ThreadPoolExecutor
import ctypes
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import stat
import sys
import time

HERE = Path(__file__).resolve().parent


def require(ok, message):
    if not ok:
        raise ValueError(message)


def enabled():
    mode = os.environ.get("WATT_COVERAGE_GROUPS")
    require(mode in (None, "1"), "invalid ordinary group mode")
    return mode == "1"


def subreaper():
    # A descendant can close stdout and drop the inherited lease before
    # exiting. Linux reparents it here, even across setsid/fork boundaries.
    prctl = ctypes.CDLL(None, use_errno=True).prctl
    if prctl(36, 1, 0, 0, 0):  # PR_SET_CHILD_SUBREAPER
        raise OSError(ctypes.get_errno(), "cannot monitor coverage writers")


def drain():
    # Keep fd9 while waiting, including after the outer timeout. A held
    # writer must prevent a new review, not merely invalidate its own group.
    adopted = 0
    while True:
        try:
            os.waitpid(-1, 0)
            adopted += 1
        except ChildProcessError:
            return adopted


def writer(proof, pid, status, watchdog=None):
    require(set(proof) == {"watchdog", "adopted", "reaped", "eof", "pid", "status"}
            and type(proof["pid"]) is int and type(proof["status"]) is int
            and type(pid) is int and pid > 0 and type(status) is int and 0 <= status <= 255
            and type(proof["watchdog"]) is int and proof["watchdog"] > 0
            and proof["watchdog"] != pid and watchdog in (None, proof["watchdog"])
            and type(proof["adopted"]) is int and proof["adopted"] >= 0
            and proof["reaped"] is True and proof["eof"] is True
            and proof["pid"] == pid and proof["status"] == status,
            "incomplete writer exit, reap or EOF")


def encode(value):
    return (json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False) + "\n").encode()


def pin(data):
    return hashlib.sha256(data).hexdigest()


def read(path):
    meta = path.lstat()
    require(stat.S_ISREG(meta.st_mode) and meta.st_nlink == 1 and meta.st_uid == os.getuid()
            and not meta.st_mode & 0o022 and path.resolve(strict=True) == path, "invalid group receipt")
    raw = path.read_bytes()
    value = json.loads(raw)
    require(encode(value) == raw, "noncanonical group receipt")
    return value


def write(path, value):
    data = encode(value)
    with path.open("xb") as stream:
        stream.write(data)
        stream.flush()
        os.fsync(stream.fileno())
    return pin(data)


def environment(env):
    # Store only hashes of the caller's environment. Do not retain arbitrary
    # variables or replay values supplied by the review command.
    # Shells overwrite _ with the current command. Cargo may remove it,
    # and execution_env strips it from both fresh and resumed launches.
    return {key: pin(os.fsencode(value)) for key, value in env.items() if key != "_"}


def certificates(env):
    # Nix Cargo may set both defaults after the outer launch. Do not replay
    # a replacement of an existing variable or a user-writable trust root.
    result = {}
    for key in ("SSL_CERT_DIR", "SSL_CERT_FILE"):
        if key not in env:
            continue
        path = Path(env[key])
        require(path.is_absolute(), "invalid Cargo certificate path")
        real = path.resolve(strict=True)
        meta = real.stat()
        require(meta.st_uid == 0 and not meta.st_mode & 0o022 and
                (real.is_dir() if key == "SSL_CERT_DIR" else real.is_file()), "untrusted Cargo certificate path")
        result[key] = [str(real), identity(meta)]
        if real.is_file():
            with real.open("rb") as stream:
                result[key].append(hashlib.file_digest(stream, "sha256").hexdigest())
    return result


def cargo_delta(base, env):
    actual = environment(env)
    changed = {k: env[k] for k in actual if actual[k] != base.get(k)}
    if "PATH" in changed:
        prefix, _, suffix = changed["PATH"].rpartition(os.pathsep)
        require(prefix and pin(os.fsencode(prefix)) == base.get("PATH") and
                re.fullmatch(r"/nix/store/[0-9a-z]{32}-rustc-wrapper-[0-9]+(?:\.[0-9]+){2}/bin", suffix),
                "unexpected Cargo executable search path")
        folder = Path(suffix)
        info = folder.lstat()
        require(folder.resolve(strict=True) == folder and stat.S_ISDIR(info.st_mode)
                and info.st_uid == 0 and not info.st_mode & 0o022, "untrusted Cargo wrapper directory")
    # Cargo exports both feature-only binary paths even when neither is
    # built. Do not treat these names as execution authority or inputs.
    images = {"CARGO_BIN_EXE_" + name: name for name in
              ("watt", "watt-native-profile", "watt-thread-pair")}
    for key, name in images.items():
        if key in env:
            cli = Path(env["CARGO_TARGET_DIR"]) / "debug" / name
            require(env[key] == str(cli) and cli.resolve() == cli
                    and (name != "watt" or cli.is_file()), "unexpected Cargo CLI path")
    require(not (base.keys() & changed.keys() & {"SSL_CERT_FILE", "SSL_CERT_DIR"}),
            "changed outer certificate path")
    if "WATT_NATIVE_WORKTREE" in changed:
        require(Path(changed["WATT_NATIVE_WORKTREE"]).resolve(strict=True) == Path.cwd(),
                "unexpected Cargo checkout marker")
    approved = {"SSL_CERT_DIR", "SSL_CERT_FILE", "LD_LIBRARY_PATH", "OUT_DIR", "RUSTC_WORKSPACE_WRAPPER", "LLVM_PROFILE_FILE",
                "CARGO", "CARGO_HOME", "CARGO_MANIFEST_DIR", "CARGO_MANIFEST_PATH",
                "CARGO_CRATE_NAME", "CARGO_BIN_NAME", "CARGO_PRIMARY_PACKAGE",
                "WATT_NATIVE_WORKTREE", "CARGO_TARGET_TMPDIR", "PATH", *images}
    unknown = sorted(key for key in changed if key not in approved and not
                     re.fullmatch(r"CARGO_(?:PKG_[A-Z_]+|TARGET_[A-Z0-9_]+_RUNNER)", key))
    missing = sorted(base.keys() - env.keys())
    require(not missing and not unknown,
            f"unreviewed Cargo callback environment: missing={missing!r}, added/changed={unknown!r}")
    return changed


def source(work, shards):
    joint = runpy.run_path(str(HERE / "coverage-joint.py"))
    receipt = Path(os.environ["WATT_COVERAGE_EVIDENCE_DIR"])
    run = joint["run_identity"](work, receipt)
    identity = joint["source_identity"](Path.cwd(), receipt)
    tools = {}
    for name in ("cargo", "rustc", "llvm-cov", "llvm-profdata", "strace", "node", sys.executable):
        command = shutil.which(name)
        require(command is not None, f"missing group tool: {name}")
        path = Path(command).resolve(strict=True)
        tools[name] = [str(path), shards["digest"](path)]
    common = ("reviewed-inventory.json", "ordinary-rustc", "broker-plan.json", "cargo-targets.json")
    return dict(version=1, run=run, checkout=str(Path.cwd()), source=identity, tools=tools,
                tracked=shards["digest"](receipt / "source.sha256"), uid=os.getuid(),
                clock=shards["DISPATCH"]["clock"](), affinity=sorted(os.sched_getaffinity(0)),
                slots=shards["workers"](), inputs={k: shards["digest"](work / k) for k in common})


def identity(info):
    # Reading an executable or raw may advance atime. All identity and
    # modification fields must still match, even for byte-identical copies.
    return [info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns]


def raw_pins(work, profiles):
    pins = {}
    for raw in profiles:
        name = raw["id"]
        require(Path(name).name == name and name not in pins, "invalid raw identity")
        info = (work / name).lstat()
        require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and info.st_uid == os.getuid()
                and info.st_size == raw["bytes"], "untrusted raw identity")
        pins[name] = identity(info)
    return pins


def check_reference(work, reference, shards):
    name = reference["directory"]
    require(re.fullmatch(r"discovery-[A-Za-z0-9_]+", name), "bad discovery name")
    directory = work / name
    raw = reference["profile"]
    writer(reference["writer"], raw["pid"], 0)
    require(directory.resolve(strict=True) == directory and directory.is_dir()
            and [p.name for p in directory.glob("*.profraw")] == [raw["id"]],
            "extra or missing discovery profile")
    path = directory / raw["id"]
    require(raw_pins(directory, [raw]) == reference["raw_pins"]
            and shards["profile_record"](path) == raw
            and shards["profile_schema"](path) == reference["schema_sha256"]
            and shards["profile_record"](path) == raw, "discovery schema or object changed")


def cli_discovery(work, cli, shards):
    directory = Path(shards["tempfile"].mkdtemp(prefix="discovery-", dir=work))
    env = shards["execution_env"](work, os.environ) | {
        "WATT_TEST_SCRATCH": str(directory), "TMPDIR": str(directory),
        "LLVM_PROFILE_FILE": str(directory / "%m-%p.profraw")}
    proof = {}
    status, output, pid = shards["run"]([cli, "--version"], env, 10, proof=proof)
    version = shards["tomllib"].loads(Path("Cargo.toml").read_text())["package"]["version"]
    require(status == 0 and output == f"watt {version}\n", "invalid ordinary CLI discovery")
    path, = directory.glob("*.profraw")
    raw = shards["profile_record"](path)
    writer(proof, raw["pid"], 0)
    return dict(directory=directory.name, writer=proof, profile=raw, raw_pins=raw_pins(directory, [raw]),
                schema_sha256=shards["profile_schema"](path))


def object_id(path, sha, shards):
    # The LLVM coverage map is embedded in the binary. Pin the entire file,
    # including unused counters and mapping data, and its original inode.
    before = path.lstat()
    require(path.resolve(strict=True) == path and stat.S_ISREG(before.st_mode)
            and before.st_uid == os.getuid() and not before.st_mode & 0o022
            and shards["digest"](path) == sha and identity(before) == identity(path.lstat()),
            "coverage object changed")
    return [*identity(before), sha]


def artifacts(work, targets, cli_sha, shards):
    target = Path(os.environ["CARGO_TARGET_DIR"]) / "debug"
    objects = {"cli-image": object_id(target / "watt", cli_sha, shards)}
    runtime = targets["watt"]["runtime_sha256"]
    slots = shards["workers"]()
    shards["verify_runtimes"](work, {k: r | {"groups": []} for k, r in targets.items()}, slots)
    for name, item in targets.items():
        path = Path(item["binary"])
        require(path.parent == target / "deps" and path.name.rsplit("-", 1)[0] == name
                and item["cli_sha256"] == cli_sha and item["runtime_sha256"] == runtime
                and (work / f"inventory-{name}").read_text() == "\n".join(item["names"]) + "\n",
                "changed target registration")
        objects[name] = object_id(path, item["binary_sha256"], shards)
    runpy.run_path(str(HERE / "coverage-ordinary.py"))["verify"](work, cli_sha)
    build = work / "build-profiles"
    require(build.resolve(strict=True) == build and build.is_dir(), "invalid build profiles")
    return dict(objects=objects, build=[shards["profile_record"](p) for p in sorted(build.glob("*.profraw"))],
                ordinary=shards["digest"](work / "ordinary-cli.json"))


def begin(work, plans, cli, shards):
    base = read(work / "group-base.json")
    targets = {kind: receipt.copy() for kind, (_, _, receipt) in plans.items()}
    plan = dict(base=pin(encode(base)), environment=pin(encode(environment(os.environ))),
                delta=cargo_delta(base["environment"], os.environ), targets=targets,
                certificates=certificates(os.environ),
                cli=cli_discovery(work, cli, shards),
                artifacts=artifacts(work, targets, targets["watt"]["cli_sha256"], shards))
    write(work / "group-plan.json", plan)
    (work / "group-records").mkdir(mode=0o700)
    return Checkpoint(work, plan, {})


def label(job):
    return f"{job[0]}-{job[1]}"


def jobs_for(targets, shards, slots):
    jobs = {}
    for kind, receipt in targets.items():
        names = receipt["names"]
        count = min(slots, len(names)) if kind in shards["SHARDED"] else 1
        for index in range(count):
            jobs[kind, index] = names[index::count]
    return jobs


class Checkpoint:
    def __init__(self, work, plan, completed):
        self.work = work
        self.completed = completed
        self.plan_sha = pin(encode(plan))
        self.attempt = 2 if completed else 1
        self.seals = {}

    def save(self, job, result):
        passed, output, group = result
        name = f"{self.attempt}-{label(job)}.json"
        data = dict(plan=self.plan_sha, job=list(job), passed=passed, output=output, group=group)
        self.seals[name] = write(self.work / "group-records" / name, data)

    def finish(self, results):
        good = all(result[0] for result in results.values())
        if self.attempt == 2 and not good:
            return  # Do not turn a failed continuation into a retry loop.
        if self.attempt == 2:
            self.seals.update(read(self.work / "group-failed.json")["records"])
        status = "complete" if good else "failed"
        write(self.work / f"group-{status}.json",
              dict(plan=self.plan_sha, attempt=self.attempt, records=self.seals,
                   failed=sorted(label(k) for k, v in results.items() if not v[0]),
                   reused=sorted(label(k) for k in self.completed),
                   approval=pin(encode(read(self.work / "group-resume.json"))) if self.completed else None))


def read_attempt(work, manifest, plan, jobs, shards, *, partial):
    """Derive the exact pass set from the sealed terminal logs, not the retry list."""
    folder = work / "group-records"
    require(folder.resolve(strict=True) == folder and folder.is_dir(), "invalid checkpoint directory")
    require(manifest["plan"] == pin(encode(plan)) and type(manifest["attempt"]) is int
            and manifest["attempt"] in (1, 2),
            "different ordinary dispatch plan")
    reused = set(manifest["reused"])
    passed, failed = {}, {}
    for job, names in jobs.items():
        kind, index = job
        attempt = 1 if label(job) in reused else manifest["attempt"]
        key = f"{attempt}-{label(job)}.json"
        row = read(folder / key)
        require(manifest["records"][key] == pin(encode(row)) and row["plan"] == manifest["plan"]
                and row["job"] == list(job) and type(row["job"][1]) is int, "changed group checkpoint")
        output, group = row["output"], row["group"]
        if row["passed"] is False:
            require(partial, "unfinished group")
            if group is None:
                require(job == ("watt", 0) and output == "cancelled before exclusive group\n",
                        "missing writer proof")
            else:
                status = group["writer"]["status"]
                require(status == 101, "only a failed libtest may be reviewed")
                writer(group["writer"], group["writer"]["pid"], status)
            failed[job] = group
            continue
        target = plan["targets"][kind]
        require(row["passed"] is True and group["index"] == index and group["names"] == names
                and group["runtime_sha256"] == target["runtime_sha256"]
                and shards["group_pass"](output, names, len(target["names"]) - len(names)),
                "changed group cases or verdict")
        if shards["OWNER"]["needed"](kind, names):
            pid = group["owner"]["tracer_pid"]
        elif kind != "watt":
            pid = group["lineage"]["tracer"]
        else:
            pid = group["leader_pid"]
        writer(group["writer"], pid, 0)
        passed[job] = True, output, group
    require(manifest["failed"] == sorted(map(label, failed)), "failed group inventory changed")
    shards["DISPATCH"]["verify"]({job: result[2] for job, result in passed.items()})
    return passed, failed


def references(work, plan, shards):
    references = {}
    for kind, target in plan["targets"].items():
        discovery = target["discovery"]
        require(shards["EXACT"]["exact_names"](discovery["listing"], target["names"]),
                "changed libtest discovery")
        references[kind] = discovery
    references["cli-image"] = plan["cli"]
    for entry in references.values():
        check_reference(work, entry, shards)
    require({p.name for p in work.glob("discovery-*")} == {r["directory"] for r in references.values()}
            and len({r["directory"] for r in references.values()}) == len(references),
            "different discovery inventory")
    return references


def trace(work, job, command):
    # No file-access tracing here: this probe needs the process tree,
    # the executable selected by each PID, and the final wait status.
    attempt = 2 if (work / "group-resume.json").exists() else 1
    folder = work / f"lineage-{attempt}-{label(job)}"
    folder.mkdir(mode=0o700)
    return folder, ["strace", "-ff", "--kill-on-exit", "-s", "4096", "-e",
            "trace=execve,execveat,clone,clone3,fork,vfork",
            "-o", str(folder / "trace"), *map(str, command)]


def lineage(folder, command, tracer, records, read_trace):
    """Match closed writer PIDs to an actual, connected descendant tree."""
    require(folder.resolve(strict=True) == folder and folder.stat().st_uid == os.getuid()
            and stat.S_IMODE(folder.stat().st_mode) == 0o700, "invalid group lineage folder")
    hashes, parents, images, exited = {}, {}, {}, {}
    for path in folder.iterdir():
        require(re.fullmatch(r"trace\.[1-9][0-9]*", path.name), "unrecognized process trace")
        pid = int(path.suffix[1:])
        data = read_trace(path)
        hashes[path.name] = pin(data)
        lines = data.decode("ascii").splitlines()
        require(lines and re.fullmatch(r"\+\+\+ (exited with [0-9]+|killed by SIG[A-Z0-9]+"
                                       r"(?: \(core dumped\))?) \+\+\+", lines[-1]),
                "missing descendant exit")
        if lines[-1].startswith("+++ exited with "):
            exited[pid] = int(lines[-1].split()[3])
        images[pid] = []
        for line in lines:
            child = re.fullmatch(r"(?:clone3?|v?fork)\(.*\)\s+= ([1-9][0-9]*)", line)
            if child:
                require(int(child[1]) not in parents, "repeated traced PID")
                parents[int(child[1])] = pid
            if line.startswith(("execve(", "execveat(")) and line.endswith("= 0"):
                match = re.fullmatch(r'execve\("([^"\\]+)", (\[.*\]), .*\)\s+= 0', line)
                images[pid].append((match[1], match[2]) if match else (None, None))
    leaders = images.keys() - parents.keys()
    require(len(leaders) == 1 and parents.keys() <= images.keys() and tracer not in images,
            "disconnected trace tree")
    leader, = leaders
    argv = list(map(str, command))
    # The leader's exact argv is constructed by group_plan. Require it
    # here too. This deliberately does not enable strace -v, which would
    # emit the entire environment, including values excluded from receipts.
    require(images[leader] == [(argv[0], json.dumps(argv))] and exited.get(leader) == 0,
            "different libtest trace command or exit")
    for tid in parents:
        seen = set()
        while tid != leader:
            require(tid in parents and tid not in seen, "disconnected writer")
            seen.add(tid)
            tid = parents[tid]
    producers = {}
    for raw in records:
        pid = raw["pid"]
        require(type(pid) is int and pid in exited and pid not in producers and images[pid],
                "unknown, killed or duplicate child producer")
        producers[pid] = images[pid][-1][0]
    return leader, dict(tracer=tracer, trace=pin(encode(hashes)),
                        producers={str(pid): dict(image=image, status=exited[pid])
                                   for pid, image in producers.items()})


def verify_lineage(work, job, group, plan, shards, attempt=1):
    kind, index = job
    target = plan["targets"][kind]
    command = [target["binary"], "--show-output", "--format", "pretty"]
    if kind in shards["SHARDED"]:
        command += ["--exact", *group["names"], "--test-threads=1", "--color", "never"]
    leader, proof = lineage(work / f"lineage-{attempt}-{label(job)}", command, group["writer"]["pid"],
                            group["profiles"], shards["OWNER"]["trace_bytes"])
    require(group["lineage"] == proof and group["leader_pid"] == leader, "process lineage changed")


def nested_fixture(job, group):
    # This fixture builds two new executables in private, deleted scratch.
    # Their maps cannot be verified after teardown. Never reuse that group.
    return (job[0] == "qa_regressions"
            and "shared_cargo_target_refreshes_embedded_tools_on_worktree_switch" in group["names"])


def retry_nested(passed, pending):
    for job, result in list(passed.items()):
        if nested_fixture(job, result[2]):
            pending[job] = passed.pop(job)[2]


def raw_inventory(work, plan, passed, shards, decode):
    """Prove every reused raw against this run's exact object discovery.

    Decode once per distinct byte digest during review. A continuation
    repeats the complete byte comparison under the approved review digest.
    The final LLVM merge still decodes every input with failure-mode=any.
    """
    refs = references(work, plan, shards)
    files, unique = set(), {}
    for (kind, index), (_, _, group) in passed.items():
        verify_lineage(work, (kind, index), group, plan, shards)
        require(raw_pins(work, group["profiles"]) == group["raw_pins"], "original raw identity changed")
        ref = refs[kind]["profile"]
        prefix = f"group-{kind}-{index}"
        leader = shards["leader_record"](group["profiles"], group["leader_pid"], ref["module"])
        require(leader["id"] == group["leader_profile"], "different checkpoint leader")
        for raw in group["profiles"]:
            name = raw["id"]
            require(Path(name).name == name and name not in files
                    and shards["profile_record"](work / name, prefix) == raw, "different raw group profile")
            if nested_fixture((kind, index), group):
                continue  # Exclude every original profile, including the leader.
            files.add(name)
            # Other children in an integration group run the instrumented
            # command or re-exec that test, never a borrowed target.
            roles = [role for role in (kind, "cli-image") if refs[role]["profile"]["module"] == raw["module"]]
            require(len(roles) == 1, "unknown or ambiguous child module")
            image = (plan["targets"][kind]["binary"] if roles == [kind]
                     else str(Path(os.environ["CARGO_TARGET_DIR"]) / "debug/watt"))
            require(group["lineage"]["producers"][str(raw["pid"])]["image"] == image,
                    "different executable for child profile")
            schema = refs[roles[0]]["schema_sha256"]
            previous = unique.setdefault(raw["sha256"], (schema, name, prefix, raw))
            require(previous[0] == schema, "inconsistent child schema")
        require({p.name for p in work.glob(prefix + "-*.profraw")} == {r["id"] for r in group["profiles"]},
                "additional raw group profile")
    if decode:
        def check(value):
            schema, name, prefix, raw = value
            require(shards["profile_schema"](work / name) == schema
                    and shards["profile_record"](work / name, prefix) == raw, "incompatible child counters")
        with ThreadPoolExecutor(max_workers=shards["workers"]()) as pool:
            list(pool.map(check, unique.values()))
    return files, {key: value[0] for key, value in unique.items()}


def excluded(work, kept, failed):
    # A failed watt may leave two deliberately unreadable (umask 777)
    # profiles. Never grant read permission or include these in a merge.
    # Preserve the closed directory entries and all partial logs in place
    # until the review is authorized, then rename under an excluded folder.
    names = {p.name for p in work.glob("*.profraw")} - kept
    prefixes = [f"group-{label(job)}-" for job, result in failed.items() if result is not None]
    require(all(any(name.startswith(prefix) for prefix in prefixes) for name in names),
            "raw data outside a dispatched group")
    for name in ("owner-trace", "owner-collection.json", "rust-leaf"):
        if os.path.lexists(work / name):
            require(failed.get(("watt", 0)) is not None, "unexpected failed unit evidence")
            names.add(name)
    return quarantine_inventory(work, names)


def quarantine_inventory(root, names):
    # Rename changes ctime. Bind the stable inode, mode, size, mtime and
    # every readable byte both before and after the exclusive move.
    require(root.resolve(strict=True) == root and root.stat().st_uid == os.getuid()
            and stat.S_IMODE(root.stat().st_mode) == 0o700, "invalid exclusion root")

    def entry(path, directory):
        info = path.lstat()
        require(info.st_uid == os.getuid() and (stat.S_ISDIR(info.st_mode) if directory
                else stat.S_ISREG(info.st_mode) and info.st_nlink == 1), "invalid excluded evidence")
        if directory:
            value = pin(encode({p.name: entry(p, False) for p in path.iterdir()}))
        elif info.st_mode & stat.S_IRUSR:
            with path.open("rb") as stream:
                value = hashlib.file_digest(stream, "sha256").hexdigest()
        else:
            require(path.name.startswith("group-watt-0-") and path.suffix == ".profraw"
                    and stat.S_IMODE(info.st_mode) == 0, "unexpected unreadable exclusion")
            value = None
        after = path.lstat()
        require(os.path.samestat(info, after) and info.st_ctime_ns == after.st_ctime_ns,
                "changed exclusion")
        return [info.st_dev, info.st_ino, info.st_mode, info.st_size, info.st_mtime_ns, value]

    return {name: entry(root / name, name in ("owner-trace", "rust-leaf")) for name in sorted(names)}


def review(work, base, shards, *, decode):
    plan = read(work / "group-plan.json")
    failed = read(work / "group-failed.json")
    require(plan["base"] == pin(encode(base)) and failed["attempt"] == 1
            and not failed["reused"] and failed["approval"] is None
            and not list(work.glob("receipt-*.json")) and not (work / "unit-object").exists()
            and not (work / "group-complete.json").exists(), "not a failed ordinary group invocation")
    targets = plan["targets"]
    inventory = shards["inventory"]((work / "reviewed-inventory.json").read_bytes())
    require(inventory == {k: v["names"] for k, v in targets.items()}, "different group inventory")
    jobs = jobs_for(targets, shards, base["source"]["slots"])
    require({f"1-{label(job)}.json" for job in jobs} == failed["records"].keys()
            == {p.name for p in (work / "group-records").iterdir()}, "different checkpoint inventory")
    completed, pending = read_attempt(work, failed, plan, jobs, shards, partial=True)
    require(completed and pending and ("watt", 0) in pending, "nothing eligible for continuation")
    parent = dict(os.environ) | plan["delta"]
    require(cargo_delta(base["environment"], parent) == plan["delta"]
            and certificates(parent) == plan["certificates"]
            and pin(encode(environment(parent))) == plan["environment"]
            and shards["runtime_sha256"](parent) == targets["watt"]["runtime_sha256"],
            "different Cargo environment")
    require(artifacts(work, targets, targets["watt"]["cli_sha256"], shards) == plan["artifacts"],
            "changed original object, map or build profile")
    kept, decoded = raw_inventory(work, plan, completed, shards, decode)
    retry_nested(completed, pending)
    require(completed, "no groups reusable after nested fixture exclusion")
    assessment = dict(plan=pin(encode(plan)), failed=pin(encode(failed)), log=shards["digest"](work / "tests.log"),
                      reuse={label(k): jobs[k] for k in completed}, rerun={label(k): jobs[k] for k in pending},
                      excluded=excluded(work, kept, pending), schemas=decoded)
    return assessment, parent, completed, plan


def control(work, args, shards):
    require(enabled(), "ordinary group mode is required")
    shards["phase"](args[0][2:])
    shards["preflight_cargo"]()
    base = dict(source=source(work, shards), environment=environment(os.environ))
    if args == ["--group-base"]:
        write(work / "group-base.json", base)
        return
    require(base == read(work / "group-base.json"), "original run, source, tool or environment changed")
    reviewing = args == ["--group-review"]
    if not reviewing:
        approved = read(work / "group-review.json")
        require(args == ["--group-resume", pin(encode(approved))], "independent group approval differs")
    assessment, parent, completed, plan = review(work, base, shards, decode=reviewing)
    require(shards["work_directory"]() == work and not shards["STOP"].is_set(), "lost group lease")
    if reviewing:
        sha = write(work / "group-review.json", assessment)
        print(f"Review ordinary groups: {len(completed)} eligible; sha256={sha}")
        return
    require(assessment == approved, "group review inputs changed")
    write(work / "group-resume.json", {"approved": args[1]})
    quarantine = work / "excluded-attempt"
    quarantine.mkdir(mode=0o700)
    for name in assessment["excluded"]:
        (work / name).rename(quarantine / name)
    slots = shards["workers"]()
    plans = {k: shards["group_plan"](work, k, row, slots, parent) for k, row in plan["targets"].items()}
    cli = Path(os.environ["CARGO_TARGET_DIR"]) / "debug/watt"
    shards["phase"]("ordinary-continue")
    with ThreadPoolExecutor(max_workers=slots) as pool:
        shards["dispatch"](pool, work, plans, cli, plan["targets"]["watt"]["cli_sha256"], slots,
                           Checkpoint(work, plan, completed))
    shards["phase"]("ordinary-continued")


def verify_complete(work, records, shards, *, evidence=None):
    """Rebuild the final membership after the ordinary CLI has been restored."""
    complete = read(work / "group-complete.json")
    plan = read(work / "group-plan.json")
    base = read(work / "group-base.json")
    expected = {"group-base.json", "group-plan.json", "group-complete.json"}
    targets = plan["targets"]
    require(plan["base"] == pin(encode(base))
            and targets == {name: {k: v for k, v in row.items() if k not in ("groups", "profiles")}
                            for name, row in records.items()}, "different checkpoint inputs")
    jobs = jobs_for(targets, shards, base["source"]["slots"])
    files = {f"1-{label(job)}.json" for job in jobs}
    if complete["attempt"] == 2:
        expected.update(("group-resume.json", "group-review.json", "group-failed.json"))
        approval = read(work / "group-resume.json")
        assessment = read(work / "group-review.json")
        failed = read(work / "group-failed.json")
        require(complete["approval"] == pin(encode(approval))
                and approval == {"approved": pin(encode(assessment))}
                and assessment["failed"] == pin(encode(failed))
                and assessment["plan"] == complete["plan"]
                and failed["attempt"] == 1 and not failed["reused"]
                and failed["records"].keys() == files
                and all(complete["records"][k] == v for k, v in failed["records"].items()),
                "different continuation authority")
        quarantine = work / "excluded-attempt"
        require(quarantine_inventory(quarantine, {p.name for p in quarantine.iterdir()})
                == assessment["excluded"], "missing or altered excluded profiles")
        previous, rerun = read_attempt(work, failed, plan, jobs, shards, partial=True)
        for job, result in previous.items():
            verify_lineage(work, job, result[2], plan, shards)
        retry_nested(previous, rerun)
        require(previous and rerun and complete["reused"] == sorted(map(label, previous))
                and assessment["reuse"] == {label(k): jobs[k] for k in previous}
                and assessment["rerun"] == {label(k): jobs[k] for k in rerun}, "different continuation set")
        files.update(f"2-{label(job)}.json" for job in rerun)
    else:
        require(not complete["reused"] and complete["approval"] is None, "unexpected group reuse")
    final, _ = read_attempt(work, complete, plan, jobs, shards, partial=False)
    for job, result in final.items():
        require(raw_pins(work, result[2]["profiles"]) == result[2]["raw_pins"],
                "final raw identity changed")
        if job[0] != "watt" and label(job) not in complete["reused"]:
            verify_lineage(work, job, result[2], plan, shards, complete["attempt"])
    require(all(records[k]["groups"][index] == result[2] for (k, index), result in final.items())
            and complete["records"].keys() == files, "different group result inventory")
    hashes = {}
    for root in (work,) if evidence is None else (work, evidence):
        folder = root / "group-records"
        require({p.name for p in root.glob("group-*.json")} == expected
                and folder.resolve(strict=True) == folder and {p.name for p in folder.iterdir()} == files,
                "different checkpoint files")
        for name in expected:
            sha = pin(encode(read(root / name)))
            require(hashes.setdefault(name, sha) == sha, "changed group evidence copy")
        for name in files:
            require(pin(encode(read(folder / name))) == complete["records"][name], "changed group log copy")
    return hashes
