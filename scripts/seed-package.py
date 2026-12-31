#!/usr/bin/env python3
"""Prepare and verify the exact public C0 source distribution.

No worktree file is copied into the archive. Cargo vendors from a private
staging tree of committed public blobs. Only an extracted archive passing
the frozen checks replaces the previous published local archive.
"""
import argparse
from contextlib import contextmanager
import gzip
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import posixpath
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import urllib.parse

ROOT_FILES = {"Cargo.toml", "Cargo.lock", "build.rs", ".cargo/config.toml",
              "rust-toolchain.toml", "LICENSE", "README.md", "AGENTS.md"}
PUBLIC_DIRS = {"src", "tests", "scripts", "examples", "bootstrap", "docs"}
CHECKOUT_FILES = {"PLAN.md", "BACKLOG.md", "CHANGELOG.md", "CONTRIBUTING.md"}
CHECKOUT_DIRS = {"studio", ".github"}
MANIFEST = "SEED-MANIFEST.json"
SCOPE = "OFFLINE-SCOPE.md"
OPTIONAL_SUITES = (
    ("operator", "native-operator-profiles", "native-operator-profile", "tests/native_operator_profile.rs"),
    ("threads", "native-threads", "native-thread-pair", "tests/native-thread-pair/verify.rs"),
)
OPERATOR_TESTS = {
    b"operator_runs_allowed_sets_without_widening_ordinary_authority_or_caches",
    b"operator_refuses_bad_requests_invalid_modules_and_other_proposals",
    b"operator_exceptions_runs_pure_source_and_saved_bytes_without_widening_authority",
    b"operator_exceptions_direct_wasi_preserves_exit_and_trap_and_refuses_other_grants",
    b"operator_memory64_runs_exact_saved_bytes_and_preserves_ordinary_authority",
    b"operator_memory64_refuses_combined_proposals_and_ungranted_routes_before_execution",
    b"operator_exceptions_keep_original_source_sites_before_dispatch",
    b"operator_exceptions_keep_throw_trap_and_caller_frames_on_pure_and_wasi_paths",
    b"gc_requires_the_dedicated_pure_grant_and_is_never_inherited",
    b"gc_operator_enforces_combined_heap_capacity_fuel_and_fresh_stores",
}
LINUX_OPERATOR_TESTS = {
    b"gc_operator_compiles_explicit_local_sources_with_checked_recursive_types",
    b"gc_operator_rejects_bad_sources_before_execution_and_keeps_authority_local",
    b"operator_memory64_profile_reports_exact_mixed_growth_and_numeric_results",
    b"operator_memory64_profile_refuses_ungranted_routes_and_withholds_reports_on_traps",
}
OTHER_OPERATOR_TESTS = {
    b"operator_memory64_measurement_fails_closed_without_a_safe_file_input_adapter",
}
THREAD_TESTS = {
    b"explicit_fixed_shared_pair_preserves_default_denial_and_checks_real_atomic_operations",
    b"after_actual_wake_deadline_or_cancellation_reaps_the_pair_without_publishing",
    b"pin_rejects_nonregular_or_replaced_inode_and_hidden_ticket_wait_is_bounded",
    b"fixed_pair_checks_memory_indices_zero_growth_and_busy_cancellation",
}


def require(ok, message):
    if not ok:
        raise ValueError(message)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def safe_name(name):
    pure = PurePosixPath(name)
    return (bool(pure.parts) and not pure.is_absolute() and pure.as_posix() == name
            and all(part not in ("", ".", "..") for part in pure.parts)
            and not any(ord(c) < 32 or ord(c) == 127 for c in name)
            and "\\" not in name)


def public(name):
    parts = PurePosixPath(name).parts
    return (name in ROOT_FILES or parts[0] in PUBLIC_DIRS
            or len(parts) == 3 and parts[:2] == ("experiments", "simd-endian-hint")
            and (name.endswith(".wat") or parts[2] == "endian-identity.watt"))


def git(repo, *args):
    return subprocess.check_output(["git", "-C", repo, *args])


def tracked(repo, rev):
    result = {}
    for entry in git(repo, "ls-tree", "-r", "-z", "--full-tree", rev).split(b"\0"):
        if not entry:
            continue
        metadata, rawname = entry.split(b"\t", 1)
        mode, kind, oid = metadata.decode().split()
        name = rawname.decode("utf-8")
        require(safe_name(name) and name not in result, "invalid tracked path")
        result[name] = (mode, kind, oid)
    require(ROOT_FILES <= set(result), "required seed inputs missing")
    return result


def blob(repo, oid):
    return git(repo, "cat-file", "blob", oid)


def check_pins(cargo, lock):
    manifest, locked = tomllib.loads(cargo.decode()), tomllib.loads(lock.decode())
    packages = locked["package"]
    root, = [p for p in packages if p["name"] == manifest["package"]["name"]
             and p["version"] == manifest["package"]["version"] and "source" not in p]
    registry = {}
    for package in packages:
        if package is root:
            continue
        require(package.get("source") == "registry+https://github.com/rust-lang/crates.io-index"
                and re.fullmatch(r"[a-f0-9]{64}", package.get("checksum", "")),
                "nonregistry or unpinned locked dependency")
        key = (package["name"], package["version"])
        require(key not in registry, "duplicate locked registry package")
        registry[key] = package["checksum"]
    pins = {}
    tables = [manifest, *manifest.get("target", {}).values()]
    for table in tables:
        for section in ("dependencies", "dev-dependencies", "build-dependencies"):
            for name, spec in table.get(section, {}).items():
                version = spec if isinstance(spec, str) else spec.get("version", "")
                actual_name = name if isinstance(spec, str) else spec.get("package", name)
                require(version.startswith("=") and (actual_name, version[1:]) in registry,
                        f"direct dependency is not exact/locked: {name}")
                require(actual_name in root["dependencies"] or
                        f"{actual_name} {version[1:]}" in root["dependencies"],
                        f"direct dependency missing from root lock: {name}")
                require(name not in pins or pins[name] == version[1:], "inconsistent direct pin")
                pins[name] = version[1:]
    require(pins, "missing dependency pins")
    return manifest, pins, registry


def link_scope(sources, all_names):
    # Inline Markdown destination paths; anchors within a bundled file stay
    # local. The full-checkout target still must exist in the exact Git tree.
    directories = {str(parent) for name in all_names for parent in PurePosixPath(name).parents}
    bundled_dirs = {str(parent) for name in sources for parent in PurePosixPath(name).parents}
    links = []
    for name, content in sorted(sources.items()):
        if not name.endswith(".md"):
            continue
        for line_no, line in enumerate(content.decode("utf-8").splitlines(), 1):
            for match in re.finditer(r"\]\(([^ )]+)(?: +\"[^\"]*\")?\)", line):
                raw = match.group(1).strip("<>")
                url = urllib.parse.urlsplit(raw)
                if url.scheme or url.netloc or not url.path:
                    continue
                target = posixpath.normpath(posixpath.join(posixpath.dirname(name),
                                                         urllib.parse.unquote(url.path)))
                if target in sources or target in bundled_dirs:
                    continue
                require(target in all_names or target in directories,
                        f"missing local documentation target {name}:{line_no}: {target}")
                require(target in CHECKOUT_FILES or target.split("/")[0] in CHECKOUT_DIRS,
                        f"unclassified omitted documentation target {name}:{line_no}: {target}")
                links.append({"file": name, "line": line_no, "target": target})
    return links


def literal_includes(sources):
    checked = 0
    for name, data in sources.items():
        if not name.endswith(".rs"):
            continue
        for match in re.finditer(rb'include_(?:str|bytes)!\(\s*"([^"\\]+)"', data):
            target = posixpath.normpath(posixpath.join(posixpath.dirname(name),
                                                     match.group(1).decode("utf-8")))
            require(target in sources, f"unbundled literal Rust include: {name}: {target}")
            checked += 1
    return checked


def check_test_targets(manifest):
    # Cargo can skip an explicit test when its feature is disabled. Each
    # declaration must correspond to a separate frozen command below.
    expected = [{"name": suite, "path": path, "required-features": [feature]}
                for _, feature, suite, path in OPTIONAL_SUITES
                if feature in manifest.get("features", {})]
    tests = manifest.get("test", [])
    require(len(tests) == len(expected) and all(t in tests for t in expected),
            "unexpected or missing Cargo test target or required features")


def collect(repo, rev):
    all_files = tracked(repo, rev)
    selected, info = {}, {}
    for name, (mode, kind, oid) in all_files.items():
        if not public(name):
            continue
        require(kind == "blob" and mode in ("100644", "100755"),
                f"nonregular selected Git entry: {name}")
        content = blob(repo, oid)
        selected[name] = content
        info[name] = {"sha256": sha(content), "git_blob": oid, "mode": int(mode[-3:], 8)}
    manifest, pins, registry = check_pins(selected["Cargo.toml"], selected["Cargo.lock"])
    check_test_targets(manifest)
    for kind in ("bin", "test"):
        for target in manifest.get(kind, []):
            require(target.get("path") in selected, f"unbundled Cargo {kind}: {target}")
            require(set(target.get("required-features", [])) <= set(manifest.get("features", {})),
                    "unknown required Cargo feature")
    links = link_scope(selected, set(all_files))
    includes = literal_includes(selected)
    return selected, info, pins, registry, manifest.get("features", {}), links, includes


def scope_document(rev, links):
    rows = ["# Offline source distribution", "",
            f"Exact Git commit: `{rev}`.", "",
            "This is the public MIT C0 source and vendored dependency distribution.",
            "The following local references require a full Git checkout; Studio is not",
            "bundled and keeps its separate license. Git history, CI workflows, development",
            "plans, backlog and contribution policy are not required to build C0.", "",
            "## Full-checkout links", ""]
    for entry in links:
        rows.append(f"- `{entry['file']}:{entry['line']}` → `{entry['target']}` (full checkout)")
    return ("\n".join(rows) + "\n").encode()


def write(stage, name, data, mode=0o644):
    require(safe_name(name), "invalid output path")
    path = stage / name
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("xb") as stream:
        stream.write(data)
    path.chmod(mode)


def vendor_inventory(stage, registry):
    vendor = stage / "vendor"
    require(vendor.is_dir() and not vendor.is_symlink(), "missing private vendor tree")
    expected_dirs = {f"{name}-{version}" for name, version in registry}
    require({p.name for p in vendor.iterdir()} == expected_dirs, "vendor lock inventory differs")
    for (name, version), checksum in registry.items():
        directory = vendor / f"{name}-{version}"
        require(directory.is_dir() and not directory.is_symlink(), "invalid vendored crate path")
        check = json.loads((directory / ".cargo-checksum.json").read_text(), object_pairs_hook=unique_keys)
        require(check["package"] == checksum, "vendored package checksum differs")
        paths = {p.relative_to(directory).as_posix() for p in directory.rglob("*")
                 if p.is_file() and p.relative_to(directory).as_posix() != ".cargo-checksum.json"}
        require(paths == set(check["files"]), f"vendored file inventory differs: {name}")
        for path, digest in check["files"].items():
            require(safe_name(path) and sha((directory / path).read_bytes()) == digest,
                    f"vendored file checksum differs: {name}/{path}")


VENDOR_MANIFEST = "vendor-v1.json"
REGISTRY_ID = "index.crates.io-1949cf8c6b5b557f"


def unique_keys(items):
    result = {}
    for key, value in items:
        require(key not in result, "duplicate JSON key")
        result[key] = value
    return result


def sparse_name(name):
    name = name.lower()
    require(re.fullmatch(r"[a-z0-9_-]+", name), "unexpected registry package name")
    if len(name) < 3:
        return f"{len(name)}/{name}"
    if len(name) == 3:
        return f"3/{name[0]}/{name}"
    return f"{name[:2]}/{name[2:4]}/{name}"


def copy_cache(source, home, registry):
    # Cargo trusts previously expanded registry/src entries. Give the vendor
    # process only locked, freshly hashed archives and the local sparse index.
    def copy(name, expected=None):
        path = source / "registry" / name
        require(stat.S_ISREG(path.lstat().st_mode), f"nonregular registry input: {name}")
        data = path.read_bytes()
        if expected is not None:
            require(sha(data) == expected, f"registry archive checksum differs: {name}")
        write(home / "registry", name, data, 0o600)

    copy(f"index/{REGISTRY_ID}/config.json")
    for name in sorted({name for name, _ in registry}):
        copy(f"index/{REGISTRY_ID}/.cache/{sparse_name(name)}")
    for (name, version), checksum in sorted(registry.items()):
        copy(f"cache/{REGISTRY_ID}/{name}-{version}.crate", checksum)


def store_root(store, repo):
    require(store.is_absolute() and store.resolve(strict=True) == store and store.is_dir()
            and store.stat().st_uid == os.getuid() and stat.S_IMODE(store.stat().st_mode) == 0o700
            and not store.is_relative_to(repo), "expected private directory outside checkout")
    return store


def seal_vendor(directory):
    for path in directory.rglob("*"):
        mode = path.lstat().st_mode
        require(stat.S_ISREG(mode) or stat.S_ISDIR(mode), "nonregular vendor input")
        path.chmod(0o500 if stat.S_ISDIR(mode) or mode & 0o111 else 0o400)
    directory.chmod(0o500)


def verify_vendor(directory, lock, registry, digest):
    for path in (directory, *directory.rglob("*")):
        meta = path.lstat()
        require(meta.st_uid == os.getuid() and (
            stat.S_ISDIR(meta.st_mode) and stat.S_IMODE(meta.st_mode) == 0o500 or
            stat.S_ISREG(meta.st_mode) and meta.st_nlink == 1
            and stat.S_IMODE(meta.st_mode) in (0o400, 0o500)), "unsealed vendor entry")
    data = (directory / VENDOR_MANIFEST).read_bytes()
    require(sha(data) == digest, "vendor manifest digest differs")
    record = json.loads(data, object_pairs_hook=unique_keys)
    require(record["format"] == 1 and record["lock_sha256"] == sha(lock)
            and record["archives"] == {f"{n}-{v}": d for (n, v), d in registry.items()},
            "vendor lock identity differs")
    require({p.name for p in directory.iterdir()} == {"vendor", VENDOR_MANIFEST}
            and file_inventory(directory / "vendor") == record["files"], "vendor manifest differs")
    vendor_inventory(directory, registry)
    return record


def vendor_stage(destination):
    # Rename across parents needs write access to change the directory's
    # ".." entry on Linux. Keep the final 0500 directory a sibling throughout.
    return Path(tempfile.mkdtemp(prefix=".vendor-", dir=destination.parent))


def prepare_vendor(repo, store, selected, info, registry):
    lock = selected["Cargo.lock"]
    destination = store_root(store, repo) / sha(lock)
    require(not os.path.lexists(destination), "vendor store already contains this lock")
    source = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")).resolve(strict=True)
    with retained_work(store) as work:
        home, stage = work / "cargo", work / "source"
        for directory in (home, stage):
            directory.mkdir(mode=0o700)
        copy_cache(source, home, registry)
        for name, data in selected.items():
            write(stage, name, data, info[name]["mode"])
        env = {"PATH": os.environ["PATH"], "CARGO_HOME": str(home), "HOME": str(work),
               "CARGO_NET_OFFLINE": "true", "LC_ALL": "C"}
        cargo = subprocess.check_output(["cargo", "--version"], cwd=stage, env=env, text=True)
        command = ["cargo", "vendor", "--frozen", "--quiet", "--versioned-dirs", "vendor"]
        subprocess.run(command, cwd=stage, env=env, check=True, stdout=subprocess.DEVNULL)
        require((stage / "Cargo.lock").read_bytes() == lock, "vendor changed Cargo.lock")
        ready = vendor_stage(destination)
        print(f"Vendor staging directory: {ready}", file=sys.stderr, flush=True)
        (stage / "vendor").rename(ready / "vendor")
        files = file_inventory(ready / "vendor")
        vendor_inventory(ready, registry)
        record = {"format": 1, "lock_sha256": sha(lock), "cargo": cargo.strip(), "command": command,
                  "archives": {f"{n}-{v}": d for (n, v), d in registry.items()}, "files": files}
        data = (json.dumps(record, sort_keys=True, indent=2) + "\n").encode()
        write(ready, VENDOR_MANIFEST, data)
        seal_vendor(ready)
        verify_vendor(ready, lock, registry, sha(data))
        ready.rename(destination)
        print(json.dumps({"vendor_manifest_sha256": sha(data), "lock_sha256": sha(lock),
                          "packages": len(registry), "files": len(files), "cargo": cargo.strip()}))


def file_inventory(root, *, extracted=False):
    result = {}
    for path in sorted(root.rglob("*")):
        name = path.relative_to(root).as_posix()
        mode = path.lstat().st_mode
        require(safe_name(name) and (stat.S_ISDIR(mode) or stat.S_ISREG(mode)),
                f"unexpected nonregular archive input: {name}")
        if stat.S_ISREG(mode):
            data = path.read_bytes()
            permissions = stat.S_IMODE(mode) if extracted else (0o755 if mode & 0o111 else 0o644)
            result[name] = {"sha256": sha(data), "size": len(data), "mode": permissions}
    return result


def manifest_inventory(manifest):
    # Pin the serialized payload, not a second scan that could silently accept
    # a changed source. The manifest itself cannot contain its own digest.
    expected = json.loads(manifest)["payload"]
    require(MANIFEST not in expected, "recursive seed manifest")
    expected[MANIFEST] = {"sha256": sha(manifest), "size": len(manifest), "mode": 0o644}
    return expected


def archive_sha(path):
    require(stat.S_ISREG(path.lstat().st_mode), "nonregular seed archive")
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def check_extraction(directory, inventory):
    require(file_inventory(directory, extracted=True) == inventory, "extracted tree differs")


def make_archive(stage, archive, inventory):
    with archive.open("xb") as raw, gzip.GzipFile(filename="", mode="wb", fileobj=raw,
                                                   mtime=0) as compressed:
        with tarfile.open(fileobj=compressed, mode="w") as tar:
            for name, item in sorted(inventory.items()):
                path = stage / name
                metadata = tarfile.TarInfo(name)
                require(path.stat().st_size == item["size"], "archive input size changed")
                metadata.size = item["size"]
                metadata.mode = item["mode"]
                metadata.mtime = 0
                with path.open("rb") as stream:
                    tar.addfile(metadata, stream)


def extract_checked(archive, directory, inventory):
    with tarfile.open(archive, "r:gz") as tar:
        seen = set()
        for member in tar:
            require(member.isfile() and safe_name(member.name) and member.name in inventory
                    and member.name not in seen, "unexpected archive entry")
            entry = inventory[member.name]
            require(member.size == entry["size"], "archive entry size differs")
            data = tar.extractfile(member).read()
            require(member.mode == entry["mode"] and sha(data) == entry["sha256"],
                    f"archive payload differs: {member.name}")
            write(directory, member.name, data, member.mode)
            seen.add(member.name)
        require(seen == set(inventory), "incomplete archive")
    check_extraction(directory, inventory)


def publish(archive, target, digest, evidence):
    # The rename is the commit point. Flush all fallible output first.
    print(f"Tested candidate SHA256={digest}; retained logs: {evidence}", flush=True)
    require(archive_sha(archive) == digest, "archive changed after verification")
    os.replace(archive, target / "watt-c0.tar.gz")


@contextmanager
def retained_work(target):
    work = Path(tempfile.mkdtemp(prefix="seed-", dir=target))
    try:
        yield work
    except BaseException:
        print(f"Seed verification evidence retained: {work}", file=sys.stderr)
        raise
    else:
        try:
            shutil.rmtree(work)
        except OSError as error:
            # The verified archive already replaced the old one.
            try:
                print(f"Seed published, cleanup incomplete: {work}: {error}", file=sys.stderr)
            except (OSError, ValueError):
                pass


def frozen_commands(features):
    # WATTLE pays for register allocation in each fresh guest compilation.
    # Build workers hash the full compiler at every identity check. Keep these
    # host dependency settings identical so all four commands share one build.
    base = ["cargo", "--config", "scripts/vendor.toml",
            "--config", "profile.dev.package.cranelift-codegen.opt-level=1",
            "--config", "profile.dev.package.sha2.opt-level=3",
            "--config", "profile.dev.package.regalloc2.opt-level=1"]
    commands = {"build": [*base, "build", "--frozen"],
                "ordinary": [*base, "test", "--frozen"]}
    for name, feature, suite, _ in OPTIONAL_SUITES:
        if feature in features:
            commands[name] = [*base, "test", "--frozen", "--features", feature, "--test", suite]
    return commands


def check_test_results(log, names, error):
    # Match each process control exactly once regardless of completion order.
    expected = {b"test " + name + b" ... ok" for name in names}
    summary = (f"test result: ok. {len(expected)} passed; 0 failed; 0 ignored; "
               "0 measured; 0 filtered out;").encode()
    results = [line for line in log.splitlines() if line.startswith(b"test ")]
    require(len(results) == len(expected) + 1 and results[-1].startswith(summary)
            and set(results[:-1]) == expected, error)


def check_operator_tests(log):
    platform = LINUX_OPERATOR_TESTS if sys.platform == "linux" else OTHER_OPERATOR_TESTS
    check_test_results(log, OPERATOR_TESTS | platform, "missing native operator profile tests")


def check_thread_tests(log):
    check_test_results(log, THREAD_TESTS, "missing native thread process tests")


def reviewed_inventory(data, pin, tree, selected):
    require(sha(data) == pin, "reviewed test inventory digest differs")
    inventory = json.loads(data, object_pairs_hook=unique_keys)
    require(set(inventory) == {"tree", "targets", "total"} and inventory["tree"] == tree,
            "reviewed test inventory tree differs")
    # Cargo auto-discovers these integrations and one binary unit harness.
    excluded = {path for _, _, _, path in OPTIONAL_SUITES}
    ordinary = {Path(name).stem for name in selected
                if re.fullmatch(r"tests/\w+\.rs", name) and name not in excluded}
    targets = inventory["targets"]
    require(isinstance(targets, dict) and set(targets) == ordinary | {"watt"},
            "unexpected ordinary Cargo targets")
    for names in targets.values():
        require(isinstance(names, list) and names and names == sorted(set(names))
                and all(re.fullmatch(r"[a-zA-Z0-9_:]+", name) for name in names),
                "invalid exact test names")
    require(type(inventory["total"]) is int and inventory["total"] == sum(map(len, targets.values())),
            "reviewed inventory total differs")
    return targets


def test_suites(commands, ordinary):
    cases = {"operator": OPERATOR_TESTS | LINUX_OPERATOR_TESTS, "threads": THREAD_TESTS}
    suites = {"ordinary": ordinary}
    for mode, _, name, _ in OPTIONAL_SUITES:
        if mode in commands:
            suites[mode] = {name.replace("-", "_"): sorted(n.decode() for n in cases[mode])}
    return suites


# Only integration tests with independent projects and immutable per-process
# setup. Keep shared service state, nested Cargo and optional commands serial.
PARALLEL_TARGETS = {"ai", "cli", "environment", "guest_coverage", "measure", "source_tools"}


def admitted(key):
    value = os.environ.get(key, "1")
    require(re.fullmatch(r"[1-9][0-9]*", value) and int(value) <= len(os.sched_getaffinity(0)),
            f"invalid reservation for {key}")
    return int(value)


def test_settings(suites):
    limit = admitted("WATT_SEED_TEST_THREADS")
    ordinary = suites["ordinary"]
    parallel = {name: min(limit, len(names)) for name, names in ordinary.items()
                if name in PARALLEL_TARGETS and min(limit, len(names)) > 1}
    # Each build_cache case owns its store. One launches two writers, so
    # allow only one peer and leave room for the second writer.
    if limit >= 3 and len(ordinary.get("build_cache", ())) >= 2:
        parallel["build_cache"] = 2
    # Each lint case owns its project, disk, child environment and stdin writer.
    # Limit the concurrent WATTLE sessions to the measured pair.
    if limit >= 2 and len(ordinary.get("lint_stdin", ())) >= 2:
        parallel["lint_stdin"] = 2
    return {"affinity": sorted(os.sched_getaffinity(0)), "build_jobs": admitted("CARGO_BUILD_JOBS"),
            "seed_test_threads": limit, "parallel_targets": parallel}


def isolated_environment(root):
    # Do not forward credentials, tool wrappers, flags, Cargo settings, WATT
    # caches or host sockets. Keep the job's already allocated CPU limits.
    env = {"PATH": os.environ["PATH"], "CARGO_NET_OFFLINE": "true", "LC_ALL": "C",
           "CARGO_TERM_COLOR": "never"}
    env["CARGO_BUILD_JOBS"] = str(admitted("CARGO_BUILD_JOBS"))
    for key in ("RUST_TEST_THREADS", "RAYON_NUM_THREADS"):
        require(admitted(key) == 1, f"{key} must stay at one for the offline suite")
        env[key] = "1"
    for key, name in (("HOME", "h"), ("CARGO_HOME", "cargo"), ("CARGO_TARGET_DIR", "build"),
                      ("XDG_CACHE_HOME", "cache"), ("TMPDIR", "tmp")):
        path = root / name
        path.mkdir(mode=0o700)
        env[key] = str(path)
    require(len(os.fsencode(env["HOME"])) <= 42, "shorter scratch path required for Unix sockets")
    return env


def run_frozen(root, extracted, commands, suites):
    env = isolated_environment(root)
    evidence = root / "evidence"
    evidence.mkdir(mode=0o700)
    plan = {**test_settings(suites), "commands": commands, "suites": suites, "outer_net": os.readlink("/proc/self/ns/net"),
            "uid": os.getuid(), "gid": os.getgid()}
    require(plan["uid"] != 0, "offline checks require an unprivileged user")
    data = json.dumps(plan).encode()
    write(root, "plan.json", data)
    # The outer user namespace only brings up loopback. The second restores
    # the operator's numeric identity, without capabilities in the netns.
    args = ["unshare", "--user", "--map-root-user", "--net", "sh", "-ec",
            'ip link set lo up; exec unshare --user --map-user="$1" --map-group="$2" -- "$3" -IB "$4" "$5"',
            "seed", str(plan["uid"]), str(plan["gid"]), sys.executable,
            str(extracted / "scripts/seed-offline.py"), sha(data)]
    with (evidence / "isolation.log").open("xb") as log:
        subprocess.run(args, cwd=extracted, env=env, stdin=subprocess.DEVNULL,
                       stdout=log, stderr=subprocess.STDOUT, check=True)
    require((root / "plan.json").read_bytes() == data, "seed plan changed")
    write(evidence, "plan.json", data)
    for mode, command in commands.items():
        log = (evidence / f"{mode}.log").read_bytes()
        result = json.loads((evidence / f"{mode}.json").read_bytes())
        require(result["exit"] == 0 and result["command"] == command and result["log_sha256"] == sha(log),
                "frozen command evidence differs")
        if mode == "operator":
            check_operator_tests(log)
        elif mode == "threads":
            check_thread_tests(log)
        for name, names in suites.get(mode, {}).items():
            record = json.loads((evidence / mode / f"{name}.json").read_bytes())
            threads = plan["parallel_targets"].get(name, 1) if mode == "ordinary" else 1
            flags = [f"--test-threads={threads}", "--show-output", "--color", "never"] if threads > 1 else []
            binary = Path(record["argv"][0])
            require(record["names"] == names and record["exit"] == 0
                    and record["threads"] == threads and record["argv"][1:] == flags
                    and binary.parent == root / "build/debug/deps"
                    and re.fullmatch(re.escape(name) + "-[0-9a-f]+", binary.name)
                    and type(record["elapsed_ns"]) is int and record["elapsed_ns"] > 0
                    and re.fullmatch("[a-f0-9]{64}", record["binary_sha256"]),
                    f"frozen target evidence differs: {name}")
    return evidence


def package(repo, revision, selected, info, pins, registry, features, links, includes, args):
    commands = frozen_commands(features)
    require(sys.platform == "linux", "verifying the offline seed requires Linux")
    require(not git(repo, "status", "--porcelain", "--untracked-files=no")
            and all(line.startswith(b"H ") for line in git(repo, "ls-files", "-v").splitlines()),
            "packaging requires a clean tracked checkout")
    tree = git(repo, "rev-parse", revision + "^{tree}").decode().strip()
    review = args.inventory.read_bytes()
    ordinary = reviewed_inventory(review, args.inventory_sha256, tree, selected)
    suites = test_suites(commands, ordinary)
    scratch = store_root(args.scratch, repo)
    require(not re.search(r"\s", str(scratch) + sys.executable), "runner paths cannot contain whitespace")
    for ancestor in (scratch, *scratch.parents):
        for config in ("config", "config.toml"):
            require(not os.path.lexists(ancestor / ".cargo" / config), "ancestor Cargo config outside seed")
    lock = selected["Cargo.lock"]
    sealed = store_root(args.vendor, repo) / sha(lock)
    vendor = verify_vendor(sealed, lock, registry, args.vendor_sha256)
    target = repo / "target"
    target.mkdir(exist_ok=True)
    require(target.is_dir() and target.resolve() == target, "unsafe target directory")
    with retained_work(target) as work, retained_work(scratch) as fresh:
        stage, extracted = work / "source", fresh / "extracted"
        for directory in (stage, extracted):
            directory.mkdir(mode=0o700)
        for name, data in selected.items():
            write(stage, name, data, info[name]["mode"])
        for name, item in vendor["files"].items():
            require(safe_name(name), "invalid vendor path")
            write(stage, f"vendor/{name}", (sealed / "vendor" / name).read_bytes(), item["mode"])
        write(stage, SCOPE, scope_document(revision, links))
        inventory = file_inventory(stage)
        require(set(inventory) == set(selected) | {SCOPE} | {f"vendor/{n}" for n in vendor["files"]}
                and all(inventory[f"vendor/{n}"] == item for n, item in vendor["files"].items()),
                "vendor copy differs")
        require(all(inventory[name]["sha256"] == info[name]["sha256"]
                    and inventory[name]["mode"] == info[name]["mode"] for name in selected),
                "committed source bytes changed during staging")
        receipt = {"commit": revision, "tree": tree, "direct_pins": pins, "cargo_features": sorted(features),
                   "checkout_only_links": links, "literal_rust_includes": includes,
                   "vendor_manifest_sha256": args.vendor_sha256, "locked_archives": vendor["archives"],
                   "reviewed_inventory_sha256": args.inventory_sha256, "frozen_commands": commands,
                   "frozen_suites": suites, "git_sources": info, "payload": inventory}
        manifest = (json.dumps(receipt, sort_keys=True, indent=2) + "\n").encode()
        write(stage, MANIFEST, manifest)
        archive = work / "watt-c0.tar.gz"
        archive_inventory = manifest_inventory(manifest)
        require(file_inventory(stage) == archive_inventory, "stage differs from seed manifest")
        make_archive(stage, archive, archive_inventory)
        digest = archive_sha(archive)
        extract_checked(archive, extracted, archive_inventory)
        vendor_inventory(extracted, registry)
        run = run_frozen(fresh, extracted, commands, suites)
        require(git(repo, "rev-parse", "HEAD").decode().strip() == revision
                and not git(repo, "status", "--porcelain", "--untracked-files=no"),
                "source changed during package verification")
        check_extraction(extracted, archive_inventory)
        evidence = Path(tempfile.mkdtemp(prefix=f"seed-evidence-{revision[:12]}-", dir=target))
        shutil.copytree(run, evidence, dirs_exist_ok=True)
        require(file_inventory(run) == file_inventory(evidence), "evidence copy differs")
        write(evidence, MANIFEST, manifest)
        write(evidence, "reviewed-inventory.json", review)
        write(evidence, "result.json", (json.dumps({
            "archive_sha256": digest, "commit": revision, "tree": tree,
            "platform": json.loads((run / "platform.json").read_bytes()),
            "commands": commands, "status": {name: 0 for name in commands},
            "cargo_net_offline": True, "vendor_manifest_sha256": args.vendor_sha256,
            "reviewed_inventory_sha256": args.inventory_sha256,
        }, sort_keys=True, indent=2) + "\n").encode())
        write(evidence, "SHA256SUMS", "".join(f"{item['sha256']}  {name}\n"
              for name, item in file_inventory(evidence).items()).encode())
        publish(archive, target, digest, evidence)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--prepare-vendor", type=Path, metavar="STORE", help="seal locked sources only")
    mode.add_argument("--audit", metavar="REVISION", help="read-only committed source inventory")
    mode.add_argument("--vendor", type=Path, metavar="STORE", help="use prepared vendor sources")
    parser.add_argument("--vendor-sha256", help="independently retained vendor manifest pin")
    parser.add_argument("--inventory", type=Path, help="reviewed ordinary test inventory for this tree")
    parser.add_argument("--inventory-sha256", help="independently reviewed inventory pin")
    parser.add_argument("--scratch", type=Path, help="short, private directory outside the checkout")
    args = parser.parse_args()
    gate = [args.vendor, args.vendor_sha256, args.inventory, args.inventory_sha256, args.scratch]
    if not ((args.audit is not None or args.prepare_vendor is not None) and not any(gate) or all(gate)):
        parser.error("packaging requires a vendor store, reviewed inventory, both SHA256 pins and scratch")
    if args.audit is not None and not args.audit.strip():
        parser.error("--audit requires a nonempty revision")
    repo = Path(__file__).resolve().parents[1]
    revision = git(repo, "rev-parse", "--verify", "--end-of-options",
                   (args.audit or "HEAD") + "^{commit}").decode().strip()
    selected, info, pins, registry, features, links, includes = collect(repo, revision)
    if args.audit is not None:
        print(json.dumps({"commit": revision, "files": len(info), "direct_pins": pins,
                          "locked_registry_packages": len(registry), "features": sorted(features),
                          "frozen_commands": frozen_commands(features),
                          "checkout_only_links": links, "literal_rust_includes": includes}, sort_keys=True))
    elif args.prepare_vendor is not None:
        prepare_vendor(repo, args.prepare_vendor, selected, info, registry)
    else:
        package(repo, revision, selected, info, pins, registry, features, links, includes, args)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, TypeError, OSError, subprocess.SubprocessError) as error:
        print(f"Seed package: {error}", file=sys.stderr)
        sys.exit(2)
