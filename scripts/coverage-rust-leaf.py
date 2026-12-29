"""Verify the named Rust broker adjunct. Its raw files never enter the ordinary merge."""
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import stat
import sys

SHARDS = runpy.run_path(str(Path(__file__).with_name("coverage-shards.py")))
require, digest = SHARDS["require"], SHARDS["digest"]
OWNER = "build_jobs::broker::tests::reserved_rust_profiles_verify_both_child_products"
NAMES = ["build_jobs::compiler_features::tests::" + name for name in
         ("deterministic_selection_and_all_phases", "invalid_registry_and_unsafe_ids_rejected")]
DISK = 1 << 29


def decode(raw):
    return json.loads(raw, object_pairs_hook=SHARDS["unique_pairs"])


def encode(value):
    return json.dumps(value, separators=(",", ":"), ensure_ascii=False).encode()


def pin(data):
    return list(hashlib.sha256(data).digest())


def plan(unit, inventory, identity, *, isolated=False):
    # Reconstruct the job and both slots without consulting the child roster.
    names = unit["names"]
    require(all(names.count(case) == 1 for case in [OWNER, *NAMES]), "missing reviewed Rust leaf cases")
    group, = unit["groups"]
    ticket, device, inode, submission = identity
    require(group["names"] == ([OWNER] if isolated else names) and len(ticket) == 32
            and all(type(b) is int and 0 <= b < 256 for b in ticket)
            and all(type(n) is int and n > 0 for n in (device, inode)), "invalid Rust leaf admission")
    cli = list(bytes.fromhex(unit["cli_sha256"]))
    build = list(bytes.fromhex(unit["binary_sha256"]))
    source = list(bytes.fromhex(inventory))
    adapter = pin(b"watt-rust-libtest-pretty-leaf-llvm-v1")
    entry = "rust-llvm:rust-only@1"
    snapshot = [entry, "watt", names, "rust", unit["binary_sha256"], inventory, cli, adapter, NAMES]
    require(submission["version"] == 1 and submission["project"] == "rust"
            and submission["generation"] == 1 and submission["recipe"] == "Test"
            and submission["entry"] == entry and submission["compiler_sha256"] == unit["cli_sha256"]
            and re.fullmatch(str(group["leader_pid"]) + r"-[1-9][0-9]*-0", submission["job"])
            and submission["snapshot"] == hashlib.sha256(
                b"watt-rust-feature-snapshot-v1\0" + encode(snapshot)).hexdigest(),
            "Rust leaf submission or registered inventory differs")
    worker = pin(b"watt-rust-worker-v1\0" + bytes(ticket) + encode([device, inode, 1 << 30, DISK, 3]))
    job = dict(project="rust", job=submission["job"], generation=1, submission=pin(encode(submission)),
               worker=worker, snapshot=source, build=build, toolchain=cli, adapter=adapter,
               instrumentation=pin(b"watt-rust-instrument-coverage-v1\0" + bytes(source + build)))
    slots = []
    for role in ("Discovery", "Execution"):
        process = pin(b"watt-rust-leaf-process-v1\0" + encode([job, role]))
        slot = pin(b"watt-rust-leaf-slot-v1\0" + bytes(process))
        cases = [] if role == "Discovery" else [dict(phase="Rust", target="watt", name=n) for n in NAMES]
        slots.append(dict(id=slot, process=process, object=build, role=role,
                          format="LlvmRaw", expected_exit=0, cases=cases))
    return job, sorted(slots, key=lambda p: p["id"])


def files(root):
    require(root.resolve(strict=True) == root and root.is_dir(), "invalid Rust leaf proof root")
    records = {}
    for path in root.iterdir():
        meta = path.lstat()
        require(stat.S_ISREG(meta.st_mode) and meta.st_nlink == 1 and meta.st_uid == os.getuid()
                and meta.st_size > 0 and not meta.st_mode & 0o022, "invalid Rust leaf evidence file")
        records[path.name] = digest(path)
    return records


def verify(root, unit, inventory, *, sealed=False, isolated=False):
    hashes = files(root)
    require({"identity.json", "manifest.json"} <= hashes.keys(), "missing Rust leaf proof")
    job, slots = plan(unit, inventory, decode((root / "identity.json").read_bytes()), isolated=isolated)
    expected = pin(b"watt-coverage-plan-v1\0" + encode([job, slots, DISK]))
    raw = (root / "manifest.json").read_bytes()
    manifest = decode(raw)
    records, identities, total = [], set(), 0
    wanted = {"identity.json", "manifest.json"}
    if sealed:
        wanted.add("SHA256SUMS")
    for slot, actual in zip(slots, manifest["producers"], strict=True):
        name = "raw-" + bytes(slot["id"]).hex() + ".profraw"
        wanted.add(name)
        require(name in hashes, "missing Rust worker slot")
        path = root / name
        size = path.stat().st_size
        total += size
        original = actual["file"]
        pair = (original["device"], original["inode"])
        require(all(type(v) is int and v > 0 for v in pair) and pair not in identities
                and total <= DISK and size >= 64, "invalid original Rust profile identity or size")
        identities.add(pair)
        results = [dict(case=case, outcome="Passed") for case in slot["cases"]]
        records.append(dict(job=job, producer=slot["id"], process=slot["process"], object=job["build"],
                            role=slot["role"], format="LlvmRaw",
                            completion={"Exited": dict(code=0, reaped=True, output_closed=True)},
                            file=dict(device=pair[0], inode=pair[1]), length=size,
                            sha256=list(bytes.fromhex(hashes[name])), results=results))
    require(wanted == hashes.keys() and raw == encode(dict(version=1, expected_sha256=expected, job=job,
            producers=records, profile_bytes=total)), "Rust leaf raw or exact manifest differs")
    for name in sorted(n for n in wanted if n.endswith(".profraw")):
        with (root / name).open("rb") as stream:
            require(stream.read(8) == SHARDS["RAW_MAGIC"], "invalid Rust raw magic")
        require(SHARDS["profile_schema"](root / name) == unit["discovery"]["schema_sha256"],
                "Rust leaf profile schema differs from ordinary unit")
    require(files(root) == hashes, "Rust leaf evidence changed during verification")
    return hashes


def collect(work, receipt):
    unit = decode((work / "shard-receipts.json").read_bytes())["watt"]
    inventory = digest(work / "reviewed-inventory.json")
    require(inventory == os.environ["WATT_COVERAGE_INVENTORY_SHA256"], "changed reviewed inventory")
    proof = work / "rust-leaf"
    hashes = verify(proof, unit, inventory)
    with (proof / "SHA256SUMS").open("x") as stream:
        for name, value in sorted(hashes.items()):
            stream.write(f"{value}  {name}\n")
    hashes["SHA256SUMS"] = digest(proof / "SHA256SUMS")
    kept = receipt / "rust-leaf"
    shutil.copytree(proof, kept, symlinks=True)
    require(files(kept) == files(proof) == hashes, "changed Rust leaf evidence during copy")
    print("Verified named Rust leaf discovery and execution. Both profiles retained outside merge.")


def isolated(work, binary, cli, owner_pid, discovery_pid):
    # A targeted check can use the same verifier without ever creating a
    # Cargo group, adding counters or writing joint acceptance evidence.
    inventory = work / "reviewed-inventory.json"
    require(digest(inventory) == os.environ["WATT_COVERAGE_INVENTORY_SHA256"]
            and all(re.fullmatch("[0-9a-f]{64}", s) for s in (binary, cli)),
            "invalid isolated pins")
    names = decode(inventory.read_bytes())["targets"]["watt"]
    for phase in ("list", "owner"):
        require((work / (phase + ".status")).read_bytes() == b"0\n"
                and not (work / (phase + ".stderr")).read_bytes(), "isolated process failed")
    require(names == sorted(set(names)) and SHARDS["EXACT"]["exact_names"]((work / "list.log").read_text(), names)
            and SHARDS["group_pass"]((work / "owner.log").read_text(), [OWNER], len(names)-1),
            "isolated discovery or exact owner verdict differs")
    path, = (work / "discovery").iterdir()
    reference = SHARDS["profile_record"](path)
    schema = SHARDS["profile_schema"](path)
    require(reference["pid"] == int(discovery_pid) and int(discovery_pid) != int(owner_pid)
            and reference == SHARDS["profile_record"](path), "isolated discovery raw differs")
    owner, = (work / "owner").iterdir()
    leader = SHARDS["profile_record"](owner)
    SHARDS["leader_record"]([leader], int(owner_pid), reference["module"])
    require(SHARDS["profile_schema"](owner) == schema and leader == SHARDS["profile_record"](owner),
            "isolated owner raw differs")
    unit = dict(names=names, binary_sha256=binary, cli_sha256=cli,
                groups=[dict(names=[OWNER], leader_pid=int(owner_pid))], discovery=dict(schema_sha256=schema))
    hashes = verify(work / "rust-leaf", unit, digest(inventory), isolated=True)
    print("Isolated named Rust proof only:", json.dumps(hashes, sort_keys=True))


if __name__ == "__main__":
    if sys.argv[1:2] == ["--isolated"]:
        isolated(Path(sys.argv[2]), *sys.argv[3:])
    else:
        collect(SHARDS["work_directory"](sys.argv[1]), Path(sys.argv[2]))
