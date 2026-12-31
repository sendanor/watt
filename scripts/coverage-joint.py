#!/usr/bin/env python3
"""Seal the existing ordinary/JIT gate and authorize the four-mode result.
Only exact same-run evidence may be resumed. No Cargo/test invocation here.
"""
import argparse
from contextlib import redirect_stdout
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import runpy
import subprocess
import sys

HERE = Path(__file__).resolve().parent
SHARDS = runpy.run_path(str(HERE / "coverage-shards.py"))
BROKER = runpy.run_path(str(HERE / "coverage-broker.py"))
ORDINARY = runpy.run_path(str(HERE / "coverage-ordinary.py"))
LEAF = runpy.run_path(str(HERE / "coverage-rust-leaf.py"))
JIT = runpy.run_path(str(HERE / "coverage-jit.py"))
spec = importlib.util.spec_from_file_location("profile_regions", HERE / "coverage-profile-regions.py")
REGIONS = importlib.util.module_from_spec(spec)
spec.loader.exec_module(REGIONS)
extra_spec = importlib.util.spec_from_file_location("coverage_extra", HERE / "coverage-extra.py")
EXTRA = importlib.util.module_from_spec(extra_spec)
extra_spec.loader.exec_module(EXTRA)
require = REGIONS.require
digest = REGIONS.digest


def json_new(path, value):
    with path.open("x") as stream:
        json.dump(value, stream, sort_keys=True, indent=2)
        stream.write("\n")


def file_status(path):
    require(path.is_file() and not path.is_symlink() and path.read_text() == "0\n",
            f"missing successful status: {path.name}")


def directory_identity(path):
    require(path.is_absolute() and path.resolve(strict=True) == path and path.is_dir()
            and path.stat().st_uid == os.getuid() and path.stat().st_mode & 0o777 == 0o700,
            "expected private retained evidence directory")
    info = path.stat()
    return [info.st_dev, info.st_ino]


def run_identity(work, receipt):
    SHARDS["work_directory"](str(work))
    require(work != receipt and not receipt.is_relative_to(work),
            "receipt must survive scratch cleanup")
    lock = (work / ".watt-test-lock").lstat()
    return {"work": str(work), "receipt": str(receipt),
            "work_id": directory_identity(work), "receipt_id": directory_identity(receipt),
            "lease_id": [lock.st_dev, lock.st_ino]}


def manifest_tree(root):
    path = root / "SHA256SUMS"
    require(path.is_file() and not path.is_symlink(), "missing exact scope manifest")
    entries = {}
    raw = path.read_bytes()
    for line in raw.decode().splitlines():
        match = re.fullmatch(r"([a-f0-9]{64})  (.+)", line)
        require(match is not None, "malformed exact scope manifest")
        entry = root / match[2]
        require(entry.resolve(strict=True) == entry and entry.is_relative_to(root)
                and entry.is_file() and entry not in entries, "invalid manifest path")
        entries[entry] = match[1]
    inventory = list(root.rglob("*"))
    require(all(not p.is_symlink() and (p.is_dir() or p.is_file()) for p in inventory),
            "unexpected nonregular scope evidence entry")
    require(set(entries) == {p for p in inventory if p.is_file() and p != path}
            and all(digest(entry) == value for entry, value in entries.items()),
            "scope evidence hash/file inventory differs")
    require(path.read_bytes() == raw, "scope manifest changed")
    return hashlib.sha256(raw).hexdigest()


def check_source_hashes(root, receipt, tracked, lease):
    # Reproduce the capture byte for byte. Checking only the listed hashes
    # would silently accept a lost final record or a duplicated path.
    require((receipt / "source-files.nul").read_bytes() == tracked,
            "retained tracked source listing differs")
    current = subprocess.check_output(["xargs", "-0", "sha256sum", "--"],
                                      input=tracked, cwd=root, pass_fds=(lease,))
    require((receipt / "source.sha256").read_bytes() == current,
            "retained tracked source hashes differ")


def source_identity(root, receipt):
    actual = REGIONS.checkout(root)
    tools = REGIONS.toolchain()
    expected = [f"commit={actual['commit']}", f"tree={actual['tree']}",
                f"lock_sha256={actual['config']['Cargo.lock']}",
                "cargo_arguments_sha256=" + hashlib.sha256(b"\0").hexdigest()]
    for tool in ("rustc", "cargo", "llvm-cov", "llvm-profdata"):
        expected.extend(tools[tool].splitlines())
    require((receipt / "identity.txt").read_text().splitlines() == expected,
            "retained base source/toolchain/arguments differ")
    tracked = subprocess.check_output(["git", "ls-files", "-z"], cwd=root)
    check_source_hashes(root, receipt, tracked, 9)
    actual["toolchain"] = tools
    return actual


def cargo_targets(metadata, names):
    # A libtest callback cannot prove absence of doctests. A new library
    # or rustdoc suite requires a separate reviewed path before dispatch.
    packages = metadata["packages"]
    require(len(packages) == 1 and packages[0]["name"] == "watt"
            and metadata["workspace_members"] == [packages[0]["id"]],
            "expected one WATT package")
    targets = packages[0]["targets"]
    kinds = {"bin", "test", "custom-build"}
    rows = []
    for target in targets:
        require(target["doctest"] is False, "unreviewed rustdoc tests")
        require(len(target["kind"]) == 1 and target["kind"][0] in kinds,
                "unreviewed Cargo library or target")
        rows.append({"name": target["name"], "kind": target["kind"][0],
                     "test": target["test"], "doctest": target["doctest"],
                     "features": sorted(target.get("required-features", []))})
    ordinary = [row["name"] for row in rows if row["test"] and not row["features"]]
    require(sorted(ordinary) == sorted(names), "ordinary targets differ from Cargo metadata")
    return {"package": "watt", "library_targets": [], "doctest_targets": [],
            "ordinary": sorted(ordinary), "targets": sorted(rows, key=lambda x: (x["kind"], x["name"]))}


def capture_cargo_targets(work):
    SHARDS["preflight_cargo"]()
    reviewed = json.loads((work / "reviewed-inventory.json").read_bytes())
    raw = subprocess.check_output(["cargo", "metadata", "--locked", "--offline",
                                   "--no-deps", "--format-version", "1"], timeout=30, pass_fds=(9,))
    return cargo_targets(json.loads(raw), reviewed["targets"])


def cargo_evidence(work, records, shards):
    SHARDS["verify_runtimes"](work, records, shards)
    receipt = work / "cargo-targets.json"
    targets = capture_cargo_targets(work)
    require(receipt.is_file() and not receipt.is_symlink()
            and json.loads(receipt.read_bytes(), object_pairs_hook=SHARDS["unique_pairs"]) == targets,
            "Cargo target metadata changed after registration")
    return {"runtime_sha256": records["watt"]["runtime_sha256"], "cargo": targets}


def group_evidence(work, receipt, records):
    groups = SHARDS["GROUPS"]["verify_complete"](work, records, SHARDS, evidence=receipt)
    complete = json.loads((receipt / "group-complete.json").read_bytes())
    groups.update({"group-records/" + name: sha for name, sha in complete["records"].items()})
    if "group-resume.json" in groups:
        review = json.loads((receipt / "group-review.json").read_bytes())
        name = "tests.failed.log"
        require(all((d / name).resolve(strict=True) == d / name and digest(d / name) == review["log"]
                    for d in (work, receipt)), "initial failure log changed")
        groups[name] = review["log"]
    return groups


def ordinary(work, receipt, identity, inventory_sha, shards):
    file_status(receipt / "ordinary.status")
    expected = identity["scope_inventory"]["ordinary"]["mapped_sources"]
    require((work / "measured").read_text().splitlines() == expected
            and (work / "expected").read_text().splitlines() == sorted(identity["sources"]),
            "base measured source inventory differs")
    for name in ("reviewed-inventory.json", "shard-receipts.json", "build-profile-receipts.json",
                 "ordinary-cli.json"):
        require(digest(work / name) == digest(receipt / name), "copied ordinary receipt differs")
    reviewed = json.loads((receipt / "reviewed-inventory.json").read_text())
    require(digest(receipt / "reviewed-inventory.json") == inventory_sha
            and reviewed["tree"] == identity["tree"]
            and reviewed["total"] == sum(map(len, reviewed["targets"].values())),
            "reviewed ordinary inventory identity differs")
    records = json.loads((receipt / "shard-receipts.json").read_text())
    require(set(records) == set(reviewed["targets"])
            and SHARDS["SHARDED"] | {"watt", "guest_coverage"} <= set(records),
            "missing ordinary target receipts")
    context = cargo_evidence(work, records, shards)
    context["group_evidence"] = group_evidence(work, receipt, records)
    cli = digest(receipt / "watt.instrumented")
    ORDINARY["verify"](work, cli)
    unit = digest(receipt / "unit.instrumented")
    require(records["watt"]["binary_sha256"] == unit, "ordinary unit object differs")
    all_profiles = set()
    for kind, record in records.items():
        names = reviewed["targets"][kind]
        require(names and names == sorted(set(names)) and record["names"] == names
                and record["cli_sha256"] == cli, "ordinary case/object receipt differs")
        count = min(shards, len(names)) if kind in SHARDS["SHARDED"] else 1
        groups = record["groups"]
        require(len(groups) == count, "ordinary group count differs")
        discovery = record["discovery"]
        require(re.fullmatch(r"discovery-[A-Za-z0-9_]+", discovery["directory"]) is not None,
                "invalid ordinary discovery identity")
        reference = discovery["profile"]
        reference_path = work / discovery["directory"] / reference["id"]
        require(Path(reference["id"]).name == reference["id"]
                and SHARDS["profile_record"](reference_path) == reference, "ordinary discovery raw differs")
        actual = []
        for index, group in enumerate(groups):
            require(group["index"] == index and group["names"] == names[index::count],
                    "ordinary exact case partition differs")
            prefix = f"group-{kind}-{index}"
            leader = SHARDS["leader_record"](group["profiles"], group["leader_pid"], reference["module"])
            require(leader["id"] == group["leader_profile"], "ordinary group producer differs")
            if SHARDS["OWNER"]["needed"](kind, group["names"]):
                SHARDS["verify_owner"](work, record["binary"], group, leader)
            for raw in group["profiles"]:
                name = raw["id"]
                require(Path(name).name == name and name not in all_profiles
                        and SHARDS["profile_record"](work / name, prefix) == raw,
                        "ordinary raw profile identity differs")
                all_profiles.add(name)
                actual.append(name)
        require(actual == record["profiles"], "ordinary flat raw profile inventory differs")
    require(all_profiles == {p.name for p in work.glob("*.profraw")}, "missing/extra ordinary raw profiles")
    build = [SHARDS["profile_record"](p) for p in sorted((receipt / "build-profiles").glob("*.profraw"))]
    require(build == json.loads((receipt / "build-profile-receipts.json").read_text()),
            "ordinary excluded build profiles differ")
    require(digest(work / "merged") == digest(receipt / "summary.profdata")
            and digest(work / "tests.log") == digest(receipt / "tests.log"),
            "ordinary merged profiles/log differ")
    # Revalidate the exact source records and full integer totals; no
    # percentage rounding or optional-file exclusion by count alone.
    JIT["report"]((receipt / "rust.lcov").read_text(), dict.fromkeys(expected, True))
    broker = receipt / "broker"
    manifest = manifest_tree(broker)
    require(manifest_tree(work / "broker") == manifest
            and digest(work / "broker-plan.json") == digest(broker / "approved.json"),
            "broker evidence differs from the original run")
    producers = BROKER["verify"](broker, records["watt"], identity["tree"])
    require(producers == json.loads((broker / "producers.json").read_bytes()),
            "broker producer receipt differs")
    service = BROKER["verified_service"](receipt, work, identity["tree"])
    service_manifest = manifest_tree(receipt / "service")
    require(manifest_tree(work / "service") == service_manifest, "service evidence differs from original")
    gate = BROKER["verified_gate"](receipt, work, identity["tree"])
    gate_manifest = manifest_tree(receipt / "selfgate")
    require(manifest_tree(work / "selfgate") == gate_manifest, "self-gate evidence differs from original")
    LEAF["verify"](receipt / "rust-leaf", records["watt"], inventory_sha, sealed=True)
    leaf = manifest_tree(receipt / "rust-leaf")
    require(leaf == manifest_tree(work / "rust-leaf"), "Rust leaf evidence differs from original")
    return {**context, "profile_count": len(all_profiles), "inventory_sha256": inventory_sha, "shards": shards,
            "rust_leaf_manifest_sha256": leaf,
            "service_manifest_sha256": service_manifest, "service_profile_count": len(service),
            "selfgate_manifest_sha256": gate_manifest, "selfgate_profile_count": len(gate),
            "broker_manifest_sha256": manifest, "broker_profile_count": len(producers)}


def jit(work, receipt):
    file_status(receipt / "jit.status")
    require((receipt / "jit.measured").read_text() == JIT["GUARD"] + "\n"
            and (work / "jit.measured").read_bytes() == (receipt / "jit.measured").read_bytes(),
            "private JIT measured guard differs")
    stage = receipt / "jit"
    manifest = manifest_tree(stage)
    before, objects = json.loads((stage / "inputs.json").read_text())
    for name in ("identity.txt", "source.sha256", "watt.instrumented", "unit.instrumented", "rust.lcov"):
        require(before[name] == digest(receipt / name), "JIT base object/source identity differs")
    for name in ("cli", "unit", "environment"):
        require(objects[name] == digest(stage / name), "JIT exact feature object differs")
    require(len(set(objects.values())) == 3, "JIT aliased objects")
    pair = json.loads((stage / "pair.json").read_text())
    file_status(stage / "pair.status")
    require(pair["cases"] == list(JIT["CASES"])
            and JIT["pair_inventory"](stage, pair["suite_pid"]) == pair["profiles"]
            and len(list(stage.glob("*.profraw"))) == 128, "JIT actual raw/case inventory differs")
    require({p.name for p in stage.glob("cli-*.profraw")} == {f"cli-{i}.profraw" for i in range(1, 17)}
            and {p.name for p in stage.glob("unit-*.profraw")} ==
            {"unit-off.profraw", "unit-17.profraw", "unit-outside.profraw", "unit-inside.profraw"},
            "JIT strict/unit raw profile inventory differs")
    return {"profile_count": 128, "manifest_sha256": manifest, "ordinary_cli_sha256": before["watt"]}


def item(role, features, obj, profile):
    return {"role": role, "features": features, "object": str(obj), "profdata": str(profile),
            "object_sha256": digest(obj), "profdata_sha256": digest(profile)}


def base_spec(identity, receipt):
    result = dict(identity)
    result["modes"] = {
        "ordinary": [item("watt-cli", [], receipt / "watt.instrumented", receipt / "summary.profdata"),
                     item("watt-unit", [], receipt / "unit.instrumented", receipt / "summary.profdata")],
        "jit": [item("watt-cli", ["test-jit-cache"], receipt / "jit" / "cli", receipt / "jit-cli-joint.profdata"),
                item("watt-unit", ["test-jit-cache"], receipt / "jit" / "unit", receipt / "jit" / "unit.profdata")],
    }
    return result


def seal(root, work, receipt, sha, shards):
    require(not (receipt / "base-seal.json").exists(), "base already sealed")
    actual = source_identity(root, receipt)
    identity = run_identity(work, receipt)
    ordinary_receipt = ordinary(work, receipt, actual, sha, shards)
    jit_receipt = jit(work, receipt)
    # Both original indices are from the same exact JIT CLI object. Keep
    # original strict/pair proofs separate and add only their same-object
    # union for feature mapping comparison.
    subprocess.run(["llvm-profdata", "merge", "-failure-mode=any", "-sparse",
                    receipt / "jit" / "cli.profdata", receipt / "jit" / "pair-cli.profdata",
                    "-o", receipt / "jit-cli-joint.profdata"], check=True, pass_fds=(9,))
    base = base_spec(actual, receipt)
    json_new(receipt / "base-spec.json", base)
    files = ("identity.txt", "source-files.nul", "source.sha256", "ordinary.status", "jit.status",
             "jit.measured", "watt.instrumented", "unit.instrumented", "summary.profdata", "rust.lcov",
             "rust.txt", "tests.log", "reviewed-inventory.json", "shard-receipts.json",
             "ordinary-cli.json", "build-profile-receipts.json", "jit-cli-joint.profdata", "base-spec.json")
    json_new(receipt / "base-seal.json", {"run": identity, "ordinary": ordinary_receipt, "jit": jit_receipt,
        "files": {name: digest(receipt / name) for name in files}})
    print("Ordinary/JIT same-run base sealed; extra profile tests may begin.")


def verify_base(root, work, receipt, raw_seal=None):
    if raw_seal is None:
        raw_seal = (receipt / "base-seal.json").read_bytes()
    record = json.loads(raw_seal)
    require(record["run"] == run_identity(work, receipt), "different same-run coverage lease")
    files = {"identity.txt", "source-files.nul", "source.sha256", "ordinary.status", "jit.status",
             "jit.measured", "watt.instrumented", "unit.instrumented", "summary.profdata", "rust.lcov",
             "rust.txt", "tests.log", "reviewed-inventory.json", "shard-receipts.json",
             "ordinary-cli.json", "build-profile-receipts.json", "jit-cli-joint.profdata", "base-spec.json"}
    require(set(record["files"]) == files and all(digest(receipt / name) == sha
            for name, sha in record["files"].items()), "sealed base evidence changed")
    actual = source_identity(root, receipt)
    base = json.loads((receipt / "base-spec.json").read_text())
    require(base == base_spec(actual, receipt), "sealed base source/object/profile specification differs")
    require(ordinary(work, receipt, actual, record["ordinary"]["inventory_sha256"],
                     record["ordinary"]["shards"]) == record["ordinary"], "sealed ordinary raw evidence differs")
    require(jit(work, receipt) == record["jit"], "sealed JIT evidence differs")
    return base


def reviewed_mapping(spec, status, output, reviewed):
    # The classifier already exported actual mappings once using the
    # sealed exact objects. Recompute its reviewed digest and verify the
    # original actual verdict; no repeated LLVM export or test is needed.
    rows = output.splitlines()
    require(len(rows) == 2, "invalid exact classifier output")
    data = [row for row in rows if row.startswith("{")]
    require(len(data) == 1, "invalid exact classifier JSON finding")
    message = next(row for row in rows if row != data[0])
    value = json.loads(data[0])
    require(set(value) == {"delta_sha256", "delta", "uncovered"}, "invalid classifier finding")
    modes = set(REGIONS.MODES) - {"ordinary"}
    kinds = {"lines", "functions", "regions"}
    require(set(value["delta"]) == set(value["uncovered"]) == modes
            and all(set(value["delta"][mode]) == set(value["uncovered"][mode]) == kinds
                    for mode in modes)
            and all(not value["uncovered"][mode][kind] for mode in modes for kind in kinds),
            "uncovered additional line/function/region")
    binding = {key: spec[key] for key in ("commit", "tree", "sources", "config",
                                         "scope_inventory", "toolchain")}
    binding["delta"] = value["delta"]
    require(hashlib.sha256(REGIONS.canonical(binding)).hexdigest() == value["delta_sha256"] == reviewed,
            "reviewed exact mapping differs")
    require((status, message) in (
        (0, "Verified independently mapped additional feature source coverage."),
        (2, "Coverage profile supplement: exact feature mapping review required")),
        "classifier failed for a reason other than pending exact mapping review")


def check_supervisor_traces(directory, kept):
    # Keep the actual supervisor stop and reap evidence after finalization
    # collects the original trace directory.
    original = {p.name: digest(p) for p in directory.glob("trace.*")}
    require(original and original == {p.name: digest(p) for p in kept.glob("trace.*")},
            "retained thread supervisor traces differ")


def check_harness(attempt, processes, objects, kind, names):
    # The tracer and the actual libtest harness must both succeed. Child
    # CLIs may legitimately fail while exercising rejection paths.
    command = EXTRA.harness_command(objects, kind, names)
    require(type(attempt["status"]) is int and attempt["status"] == 0
            and type(attempt["tracer_pid"]) is int and attempt["tracer_pid"] > 0
            and attempt["command"] == command, "scope test attempt differs")
    role = "watt-unit" if kind == "unit" else "integration"
    harnesses = [p for p in processes.values() if p["role"] in ("watt-unit", "integration")]
    require(len(harnesses) == 1 and harnesses[0]["role"] == role
            and harnesses[0]["path"] == command[0] and harnesses[0]["exit"] == "exited with 0",
            "missing or failed scope test harness")


def classifier_result(receipt):
    # Runs with identical mappings can have different uncovered regions.
    # Read and verify the exact classifier input and output for this status.
    status = json.loads((receipt / "four-profile-status.json").read_bytes())
    spec = (receipt / "four-profile-spec.json").read_bytes()
    output = (receipt / "four-profile-review.log").read_bytes()
    require(set(status) == {"status", "spec_sha256", "review_log_sha256"}
            and type(status["status"]) is int
            and status["spec_sha256"] == hashlib.sha256(spec).hexdigest()
            and status["review_log_sha256"] == hashlib.sha256(output).hexdigest(),
            "classifier status, spec or review log differs")
    return json.loads(spec), status, output.decode("utf-8")


def record_assessment(receipt, result):
    # A previous attempt may have completed verification but failed to
    # reacquire the lease. Recompute everything before allowing a retry.
    final = receipt / "four-profile-final.json"
    if final.exists():
        require(final.is_file() and not final.is_symlink()
                and final.read_text() == json.dumps(result, sort_keys=True, indent=2) + "\n",
                "existing final assessment differs")
    else:
        json_new(final, result)


def finalize(root, work, receipt, reviewed):
    require(not (receipt / "COMPLETE").exists() and not (receipt / "COMPLETE").is_symlink(),
            "coverage receipt already finalized")
    raw_seal = (receipt / "base-seal.json").read_bytes()
    base_sha = hashlib.sha256(raw_seal).hexdigest()
    base = verify_base(root, work, receipt, raw_seal)
    combined, status, output = classifier_result(receipt)
    require(set(combined["modes"]) == set(REGIONS.MODES), "joint profile spec differs")
    require(all(combined[key] == value for key, value in base.items() if key != "modes")
            and all(combined["modes"][mode] == entries for mode, entries in base["modes"].items()),
            "joint base profile identity differs")
    approved = receipt / "approved-extra-plan.json"
    approved_bytes = approved.read_bytes()
    approved_sha = hashlib.sha256(approved_bytes).hexdigest()
    require((receipt / "approved-extra-plan.sha256").read_bytes() == (approved_sha + "\n").encode(),
            "approved extra plan changed")
    reviewed_plan = json.loads(approved_bytes)
    plans = EXTRA.validated_plan(reviewed_plan, base)
    manifests = {}
    for mode in ("operator", "threads"):
        stage = receipt / ("extra-" + mode)
        manifests[mode] = manifest_tree(stage)
        items = EXTRA.completed_scope(work, receipt, mode, plans[mode], root, base)
        require(items == combined["modes"][mode], "extra feature scope failed or differs")
        run = work / ("extra-" + mode)
        if "prepared_sha256" in reviewed_plan:
            require(digest(run / "prepared.json") == reviewed_plan["prepared_sha256"][mode],
                    "approved prepared scope changed")
        objects, prepared = EXTRA.verify_prepared(work, mode, root, base)
        for kind in ("unit", "integration"):
            directory = run / ("run-" + kind)
            kept = stage / ("run-" + kind)
            for name in ("output.log", "producers.json", "profiles.json", "attempt.json"):
                require(digest(directory / name) == digest(kept / name), "copied scope group receipt differs")
            selection = plans[mode][kind]
            require(SHARDS["group_pass"]((kept / "output.log").read_text(),
                    selection["run"], len(selection["all"]) - len(selection["run"])),
                    "scope exact test result differs")
            if mode == "threads" and kind == "integration":
                check_supervisor_traces(directory, kept)
            processes = EXTRA.trace_processes(directory, objects)
            check_harness(json.loads((kept / "attempt.json").read_text()), processes,
                          objects, kind, selection["run"])
            require({str(key): value for key, value in processes.items()} ==
                    json.loads((kept / "producers.json").read_text()), "scope process inventory changed")
            grouped = EXTRA.bind_raw(directory, processes, prepared["references"],
                                     mode == "threads" and kind == "integration")
            require(grouped == json.loads((kept / "profiles.json").read_text()),
                    "scope raw producer inventory changed")
            for raw in (entry for records in grouped.values() for entry in records):
                require(SHARDS["profile_record"](kept / raw["id"]) == raw,
                        "retained scope raw profile differs")
    reviewed_mapping(combined, status["status"], output, reviewed)
    require(digest(receipt / "base-seal.json") == base_sha
            and digest(receipt / "four-profile-spec.json") == status["spec_sha256"]
            and digest(receipt / "four-profile-review.log") == status["review_log_sha256"]
            and json.loads((receipt / "four-profile-status.json").read_bytes()) == status,
            "classifier evidence changed during finalization")
    result = {
        "status": 0, "reviewed_delta_sha256": reviewed, "spec_sha256": status["spec_sha256"],
        "review_log_sha256": status["review_log_sha256"],
        "classifier_status": status["status"], "approved_plan_sha256": approved_sha,
        "base_seal_sha256": base_sha, "extra_manifests": manifests}
    record_assessment(receipt, result)
    # Pass a digest of the in-memory decision directly to the publishing
    # shell. A replacement file cannot authorize its own publication.
    return hashlib.sha256((json.dumps(result, sort_keys=True, indent=2) + "\n").encode()).hexdigest()


def verify_publication(work, receipt, assessment_sha):
    final = (receipt / "four-profile-final.json").read_bytes()
    require(hashlib.sha256(final).hexdigest() == assessment_sha, "final assessment changed")
    result = json.loads(final)
    require(result["status"] == 0, "failed final assessment")
    seal = (receipt / "base-seal.json").read_bytes()
    require(hashlib.sha256(seal).hexdigest() == result["base_seal_sha256"], "base seal changed")
    base = json.loads(seal)
    require(base["run"] == run_identity(work, receipt), "different publication lease")
    # Rebuild the expected checksum set from the verified assessment, not
    # from the files observed by sha256sum after the lease handoff.
    approved = result["approved_plan_sha256"]
    expected = dict(base["files"])
    expected.update(base["ordinary"]["group_evidence"])
    expected.update({
        "base-seal.json": result["base_seal_sha256"],
        "outcome.txt": hashlib.sha256(b"coverage_gate_exit=0\n").hexdigest(),
        "approved-extra-plan.json": approved,
        "approved-extra-plan.sha256": hashlib.sha256((approved + "\n").encode()).hexdigest(),
        "four-profile-final.json": assessment_sha,
        "four-profile-spec.json": result["spec_sha256"],
        "four-profile-review.log": result["review_log_sha256"],
    })
    manifests = {"jit": base["jit"]["manifest_sha256"],
                 "broker": base["ordinary"]["broker_manifest_sha256"],
                 "service": base["ordinary"]["service_manifest_sha256"],
                 "selfgate": base["ordinary"]["selfgate_manifest_sha256"],
                 "rust-leaf": base["ordinary"]["rust_leaf_manifest_sha256"],
                 "extra-operator": result["extra_manifests"]["operator"],
                 "extra-threads": result["extra_manifests"]["threads"]}
    for name, sha in manifests.items():
        require(manifest_tree(receipt / name) == sha, "scope manifest differs from assessment")
        expected[name + "/SHA256SUMS"] = sha
    profiles = [SHARDS["profile_record"](path) for path in sorted((receipt / "build-profiles").glob("*.profraw"))]
    require(profiles == json.loads((receipt / "build-profile-receipts.json").read_bytes()),
            "excluded build profile evidence changed")
    expected.update({"build-profiles/" + item["id"]: item["sha256"] for item in profiles})
    spec, status, output = classifier_result(receipt)
    require(status == {"status": result["classifier_status"], "spec_sha256": result["spec_sha256"],
                       "review_log_sha256": result["review_log_sha256"]}, "classifier binding changed")
    reviewed_mapping(spec, status["status"], output, result["reviewed_delta_sha256"])
    expected["four-profile-status.json"] = hashlib.sha256(
        (json.dumps(status, sort_keys=True, indent=2) + "\n").encode()).hexdigest()
    for name, sha in expected.items():
        path = receipt / name
        require(path.is_file() and path.resolve() == path and digest(path) == sha,
                f"changed publication input: {name}")
    manifest = (receipt / "SHA256SUMS").read_bytes().splitlines(keepends=True)
    require(sorted(manifest) == sorted(f"{sha}  {name}\n".encode() for name, sha in expected.items()),
            "joint manifest differs from assessment")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("cargo-targets", "seal", "verify", "finalize", "verify-publication"))
    parser.add_argument("work", type=Path)
    parser.add_argument("receipt", type=Path)
    parser.add_argument("--inventory-sha")
    parser.add_argument("--shards", type=int)
    parser.add_argument("--reviewed-delta-sha256")
    parser.add_argument("--assessment-sha256")
    args = parser.parse_args()
    root = Path.cwd().resolve()
    if args.action == "cargo-targets":
        targets = capture_cargo_targets(args.work)
        json_new(args.work / "cargo-targets.json", targets)
        print(f"Cargo metadata: {len(targets['targets'])} targets, "
              f"{len(targets['ordinary'])} ordinary, 0 libraries, 0 doctest targets")
    elif args.action == "seal":
        require(args.inventory_sha is not None and args.shards is not None and args.shards > 0,
                "missing reviewed ordinary inventory/admission")
        seal(root, args.work, args.receipt, args.inventory_sha, args.shards)
    elif args.action == "verify":
        verify_base(root, args.work, args.receipt)
    elif args.action == "verify-publication":
        verify_publication(args.work, args.receipt, args.assessment_sha256)
    else:
        require(args.reviewed_delta_sha256 is not None, "missing independent mapping review")
        with redirect_stdout(sys.stderr):
            assessed = finalize(root, args.work, args.receipt, args.reviewed_delta_sha256)
        print(assessed)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, TypeError, OSError, subprocess.SubprocessError) as error:
        print(f"Joint coverage refused: {error}", file=sys.stderr)
        sys.exit(2)
