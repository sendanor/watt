#!/usr/bin/env python3
"""Compare independently exported coverage mappings of optional native profiles.

This is a supplement verifier, not a test runner or a substitute for the ordinary
and JIT gates. Each export comes from one matching instrumented object/profdata
pair. No counters are merged between feature modes.
"""
import argparse
import hashlib
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tomllib

JIT = runpy.run_path(str(Path(__file__).with_name("coverage-jit.py")))
INCLUDE = "src/native_profile_main.rs"
INCLUDE_SHA = "68e99b666f8e7c6fdcf1c29d90e2c41a480c3efdac88c56b729028a023fc51f0"
SPECIAL = {"jit": {"src/host/test_jit_cache.rs"},
           "operator": {"src/native_operator.rs"},
           "threads": {"src/thread_pair/main.rs", "src/thread_pair/engine.rs"}}
MODES = ("ordinary", "jit", "operator", "threads")
FEATURES = {"ordinary": [], "jit": ["test-jit-cache"],
            "operator": ["native-operator-profiles"], "threads": ["native-threads"]}
ROLES = {"ordinary": {"watt-cli", "watt-unit"}, "jit": {"watt-cli", "watt-unit"},
         "operator": {"watt-cli", "watt-unit", "watt-native-profile"},
         "threads": {"watt-cli", "watt-unit", "watt-thread-pair"}}
CONFIG = ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml")
EXPECTED_TARGETS = {
    ("bin", "watt-native-profile"): ("src/native_profile_main.rs", "native-operator-profiles"),
    ("test", "native-operator-profile"): ("tests/native_operator_profile.rs", "native-operator-profiles"),
    ("bin", "watt-thread-pair"): ("src/thread_pair/main.rs", "native-threads"),
    ("test", "native-thread-pair"): ("tests/native-thread-pair/verify.rs", "native-threads"),
}


def require(ok, message):
    if not ok:
        raise ValueError(message)


def digest(path):
    with path.open("rb") as stream:
        result = hashlib.sha256()
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            result.update(block)
    return result.hexdigest()


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True).encode()


def source_path(root, filename, tracked):
    path = (root / filename).resolve(strict=True)
    require(path.is_relative_to(root), f"foreign mapped source: {filename}")
    name = path.relative_to(root).as_posix()
    require(name in tracked and path == root / name, f"untracked source: {filename}")
    return name


def hit(mapping, key, count):
    require(type(count) is int and count >= 0, f"invalid count for {key}")
    mapping[key] = mapping.get(key, False) or count > 0


def parse_lcov(root, tracked, text):
    require(text.endswith("end_of_record\n"), "truncated LCOV")
    lines, files, totals = {}, set(), {}
    for part in text.split("end_of_record\n")[:-1]:
        rows = part.splitlines()
        require(rows and rows[0].startswith("SF:"), "missing LCOV source")
        name = source_path(root, rows[0][3:], tracked)
        require(name not in files, f"duplicate LCOV source {name}")
        files.add(name)
        counters, seen = {}, set()
        for row in rows[1:]:
            tag, sep, body = row.partition(":")
            require(sep, "invalid LCOV row")
            if tag in ("LF", "LH", "FNF", "FNH"):
                require(tag not in counters, "duplicate LCOV total")
                counters[tag] = int(body)
            elif tag == "DA":
                line, count, *_ = body.split(",")
                line = int(line)
                require(line > 0 and line not in seen, "duplicate/invalid LCOV line")
                seen.add(line)
                hit(lines, (name, line), int(count))
        covered = sum(lines[(name, line)] for line in seen)
        # LLVM's LCOV file summary counts some lines that the DA exporter
        # does not emit. The matching JSON summary is verified separately.
        # Do not silently fill missing DA rows or infer full coverage from
        # their count. Every emitted row still has an independent identity.
        require(set(counters) == {"LF", "LH", "FNF", "FNH"}
                and 0 <= counters["LH"] <= counters["LF"]
                and len(seen) <= counters["LF"]
                and covered <= counters["LH"]
                and len(seen) - covered <= counters["LF"] - counters["LH"]
                and 0 <= counters["FNH"] <= counters["FNF"],
                f"inconsistent LCOV totals for {name}")
        totals[name] = counters
    return files, lines, totals


def parse_json(root, tracked, document):
    require(document["type"] == "llvm.coverage.json.export"
            and document["version"] == "3.0.1"
            and len(document["data"]) == 1, "unexpected LLVM export format")
    data = document["data"][0]
    functions, regions = {}, {}
    for function in data["functions"]:
        names = function["filenames"]
        code = set()
        for row in function["regions"]:
            require(len(row) == 8 and all(type(n) is int for n in row), "invalid region")
            start, col, end, stop, count, file_id, expanded, kind = row
            require(0 <= file_id < len(names) and 0 <= count and
                    min(start, col, end, stop) > 0
                    and (start, col) <= (end, stop), "invalid region span")
            # LLVM's code regions alone are executable source. Explicitly
            # reject unknown region kinds rather than silently deleting them.
            require(kind in (0, 1, 2, 3), "unreviewed LLVM region kind")
            if kind != 0:
                continue
            require((start, col) < (end, stop), "empty code region")
            filename = source_path(root, names[file_id], tracked)
            key = (filename, start, col, end, stop)
            code.add(key)
            hit(regions, key, count)
        require(code, "mapped function without a source code region")
        # A lexical source function may have multiple generic instantiations
        # and different crate-name mangling in the companion. Identify it by
        # its complete executable source mapping, not by stripping symbol
        # suffixes or by just its starting line. Exact shape changes are new
        # evidence, not silently equated to an ordinary function.
        key = tuple(sorted(code))
        hit(functions, key, function["count"])
    return functions, regions


def verify_line_evidence(root, tracked, document, files, lines, totals):
    # Both summaries come from independently requested exports of the same
    # exact object/indexed profile. LLVM segment coverage can span source
    # lines absent from DA, but never invent DA rows for those lines.
    seen = set()
    for entry in document["data"][0]["files"]:
        name = source_path(root, entry["filename"], tracked)
        require(name not in seen and name in files, "unexpected JSON source summary")
        seen.add(name)
        summary = entry["summary"]
        expected = {"LF": summary["lines"]["count"], "LH": summary["lines"]["covered"],
                    "FNF": summary["functions"]["count"], "FNH": summary["functions"]["covered"]}
        require(expected == totals[name], f"LLVM LCOV/JSON summary differs: {name}")
        segments = entry["segments"]
        mapped = {}
        previous = (0, 0)
        for index, row in enumerate(segments):
            require(len(row) == 6 and all(type(value) is int for value in row[:3])
                    and all(type(value) is bool for value in row[3:]), "invalid LLVM segment")
            line, col, count, has_count, _, gap = row
            require(line > 0 and col > 0 and count >= 0 and (line, col) > previous,
                    "invalid segment position/count")
            previous = (line, col)
            if not has_count or gap:
                continue
            if index + 1 == len(segments):
                # The final segment has no active following span.
                continue
            end, end_col = segments[index + 1][:2]
            require((end, end_col) > (line, col), "invalid segment end")
            last = end if end_col > 1 else end - 1
            if end == line:
                last = line
            for number in range(line, last + 1):
                mapped[number] = mapped.get(number, False) or count > 0
        for (path, line), covered in lines.items():
            if path == name:
                require(mapped.get(line) is covered, f"LCOV/JSON DA line differs: {name}:{line}")
    require(seen == files, "missing JSON file summary")


def union(mappings):
    result = {}
    for mapping in mappings:
        for key, value in mapping.items():
            result[key] = result.get(key, False) or value
    return result


def compare(scopes, tracked):
    require(set(scopes) == set(MODES), "incomplete mode inventory")
    ordinary = scopes["ordinary"]
    expected = tracked - {INCLUDE} - set.union(*SPECIAL.values())
    require(ordinary["files"] == expected, "ordinary source inventory differs")
    for mode in MODES[1:]:
        require(scopes[mode]["files"] == expected | SPECIAL[mode],
                f"{mode} source inventory differs")
    require(all(ordinary["lines"].values()) and all(ordinary["functions"].values()),
            "ordinary mapped source coverage is incomplete")
    review, missed = {}, {}
    for mode in MODES[1:]:
        review[mode], missed[mode] = {}, {}
        for kind in ("lines", "functions", "regions"):
            # Never transfer counts between modes. Only compare exact source
            # mapping identities to discover which evidence is additional.
            extra = set(scopes[mode][kind]) - set(ordinary[kind])
            review[mode][kind] = sorted(extra)
            missed[mode][kind] = sorted(key for key in extra if not scopes[mode][kind][key])
        for path in SPECIAL[mode]:
            require(any(key[0] == path for key in review[mode]["lines"])
                    and any(any(region[0] == path for region in key)
                            for key in review[mode]["functions"]),
                    f"missing actual executable coverage mapping for {path}")
    return review, missed


def git(root, *args):
    return subprocess.check_output(["git", "-C", root, *args], text=True)


def scope_inventory(root, tracked):
    manifest = tomllib.loads((root / "Cargo.toml").read_text())
    features = set(manifest.get("features", {}))
    require(features == {name for mode in FEATURES.values() for name in mode},
            "review changed Cargo feature inventory")
    for (kind, name), (path, feature) in EXPECTED_TARGETS.items():
        targets = [target for target in manifest.get(kind, []) if target["name"] == name]
        require(len(targets) == 1 and targets[0]["path"] == path
                and targets[0].get("required-features") == [feature]
                and (root / path).is_file() and (root / path).resolve() == root / path,
                f"review changed {kind} {name} declaration")
    excluded = {INCLUDE} | set.union(*SPECIAL.values())
    require(excluded <= tracked, "missing expected optional scope source")
    ordinary = tracked - excluded
    # Admit the exact same baseline before scheduling any compiler work.
    # Otherwise a source omission could wait until the JIT supplement.
    JIT["inventory"](tracked, ordinary, root)
    return {mode: {"features": FEATURES[mode],
                   "roles": sorted(ROLES[mode]),
                   "mapped_sources": sorted(ordinary | SPECIAL.get(mode, set()))}
            for mode in MODES}


def checkout(root):
    require(not git(root, "status", "--porcelain", "--untracked-files=all") and
            all(line.startswith("H ") for line in git(root, "ls-files", "-v").splitlines()),
            "expected clean exact tracked checkout")
    tracked = set(git(root, "ls-files", "src/*.rs").splitlines())
    require(INCLUDE in tracked and all((root / p).is_file()
            and (root / p).resolve() == root / p for p in tracked), "invalid source inventory")
    actual = {p: digest(root / p) for p in sorted(tracked)}
    require(actual[INCLUDE] == INCLUDE_SHA,
            "include-only body differs; review the new tree")
    config = {name: digest(root / name) for name in CONFIG}
    return {"commit": git(root, "rev-parse", "HEAD").strip(),
            "tree": git(root, "rev-parse", "HEAD^{tree}").strip(),
            "sources": actual, "config": config,
            "scope_inventory": scope_inventory(root, tracked)}


def toolchain():
    return {command[0]: subprocess.check_output(command, text=True).strip()
            for command in (["rustc", "-vV"], ["cargo", "-V"],
                            ["llvm-cov", "--version"], ["llvm-profdata", "--version"])}


def identity(root, spec):
    actual = checkout(root)
    require(all(spec[key] == value for key, value in actual.items()),
            "source/config/scope identity differs")
    require(spec["toolchain"] == toolchain(), "coverage toolchain differs")
    return set(actual["sources"])


def export(root, tracked, item):
    paths = {}
    for kind in ("object", "profdata"):
        path = Path(item[kind])
        require(path.is_absolute() and path.resolve(strict=True) == path
                and path.is_file() and digest(path) == item[kind + "_sha256"],
                f"invalid {kind} identity")
        paths[kind] = path
    def invoke(fmt):
        command = ["llvm-cov", "export", "-format=" + fmt, str(paths["object"]),
                   "-instr-profile=" + str(paths["profdata"]), str(root / "src")]
        result = subprocess.run(command, cwd=root, capture_output=True, check=True)
        require(not result.stderr, f"LLVM export warnings: {result.stderr!r}")
        return result.stdout.decode()
    files, lines, totals = parse_lcov(root, tracked, invoke("lcov"))
    document = json.loads(invoke("text"))
    functions, regions = parse_json(root, tracked, document)
    verify_line_evidence(root, tracked, document, files, lines, totals)
    require({key[0] for key in lines} == files and
            {key[0] for key in regions} <= files, "inconsistent LLVM source mappings")
    for kind, path in paths.items():
        require(digest(path) == item[kind + "_sha256"], f"{kind} changed during export")
    return {"files": files, "lines": lines, "functions": functions, "regions": regions,
            "totals": totals}


def read_spec(path, expected):
    data = path.read_bytes()
    require(expected is None or hashlib.sha256(data).hexdigest() == expected,
            "classifier input digest differs")
    return json.loads(data)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("spec", type=Path, nargs="?")
    parser.add_argument("--inventory-only", action="store_true",
                        help="read-only exact source, feature, object-role preflight")
    parser.add_argument("--spec-sha256")
    parser.add_argument("--reviewed-delta-sha256")
    args = parser.parse_args()
    root = Path.cwd().resolve()
    if args.inventory_only:
        require(args.spec is None and args.spec_sha256 is None and args.reviewed_delta_sha256 is None,
                "inventory-only cannot accept coverage evidence")
        print(json.dumps(checkout(root), sort_keys=True))
        return 0
    require(args.spec is not None, "expected exact coverage evidence spec")
    spec = read_spec(args.spec, args.spec_sha256)
    tracked = identity(root, spec)
    require(set(spec["modes"]) == set(MODES), "unexpected feature modes")
    scopes, used_objects, used_profiles = {}, set(), set()
    for mode in MODES:
        items = spec["modes"][mode]
        require({item["role"] for item in items} == ROLES[mode]
                and len(items) == len(ROLES[mode])
                and all(item["features"] == FEATURES[mode] for item in items),
                f"{mode}: missing matching object roles or selected features")
        objects = {item["object_sha256"] for item in items}
        profiles = {item["profdata_sha256"] for item in items}
        require(len(objects) == len(items) and objects.isdisjoint(used_objects)
                and profiles.isdisjoint(used_profiles), "object/profile reused across feature modes")
        used_objects.update(objects)
        used_profiles.update(profiles)
        exports = [export(root, tracked, item) for item in items]
        scopes[mode] = {"files": set.union(*(part["files"] for part in exports))}
        for kind in ("lines", "functions", "regions"):
            scopes[mode][kind] = union(part[kind] for part in exports)
    review, missed = compare(scopes, tracked)
    require(identity(root, spec) == tracked, "source changed during export")
    # Bind reviewed deltas to the current source, build feature declarations,
    # lock and toolchain. A previously reviewed mapping digest from another
    # Cargo configuration cannot silently authorize this run.
    binding = {key: spec[key] for key in ("commit", "tree", "sources", "config",
                                         "scope_inventory", "toolchain")}
    binding["delta"] = review
    delta = hashlib.sha256(canonical(binding)).hexdigest()
    print(json.dumps({"delta_sha256": delta, "delta": review, "uncovered": missed}, sort_keys=True), flush=True)
    require(args.reviewed_delta_sha256 == delta, "exact feature mapping review required")
    require(not any(keys for mode in missed.values() for keys in mode.values()),
            "additional feature coverage is incomplete")
    print("Verified independently mapped additional feature source coverage.")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (ValueError, KeyError, TypeError, OSError, subprocess.SubprocessError) as error:
        print(f"Coverage profile supplement: {error}", file=sys.stderr)
        sys.exit(2)
