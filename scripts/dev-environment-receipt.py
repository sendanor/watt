#!/usr/bin/env python3
"""Opt-in exact receipts for the independently reviewed WATTLE lint group."""

import argparse
import hashlib
import json
import mmap
import os
from pathlib import Path
import re
import runpy
import shutil
import struct
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parent.parent
NAMES = ["guest_lint_matches_native_local_indices_columns_and_block_order"]
REQUIRED_SOURCES = ["Cargo.toml", "Cargo.lock", "build.rs", "rust-toolchain.toml",
                    "tests/environment.rs", "tests/common/mod.rs", "tests/common/project.rs",
                    *[f"bootstrap/{name}.watt" for name in ("compiler", "shell", "tools", "source", "library")]]


def digest(path):
    with Path(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def abs_path(value):
    path = Path(value)
    if not path.is_absolute():
        raise ValueError("review paths must be absolute")
    return path


def no_coverage_sections(path):
    # Reject known LLVM instrumentation section names without invoking a test
    # binary or external tool. Unknown ELF formats fail closed.
    with Path(path).open("rb") as stream:
        header = stream.read(64)
        if len(header) != 64 or header[:6] != b"\x7fELF\x02\x01":
            raise ValueError("artifact is not reviewed ELF64 little-endian")
        offset = struct.unpack_from("<Q", header, 40)[0]
        width, count, names = struct.unpack_from("<HHH", header, 58)
        if width != 64 or not 0 < names < count:
            raise ValueError("unknown ELF section table")
        stream.seek(offset + names * width)
        table = stream.read(width)
        start, length = struct.unpack_from("<QQ", table, 24)
        if length > 1024 * 1024:
            raise ValueError("unexpected ELF names table")
        stream.seek(start)
        strings = stream.read(length).split(b"\0")
        if any(b"llvm_cov" in name or b"llvm_prf" in name for name in strings):
            raise ValueError("coverage-instrumented artifact is not eligible")


def dep_inputs(path, artifact, root):
    contents = path.read_text()
    prefix = f"{artifact}: "
    matching = [line[len(prefix):] for line in contents.splitlines() if line.startswith(prefix)]
    if len(matching) != 1 or "\\" in matching[0]:
        raise ValueError("artifact dep-info missing/ambiguous or unsupported escaping")
    return {str((root / item).resolve(strict=True)) for item in matching[0].split()}, contents


def validate_review(review_path, expected_digest=None, verify_hashes=False):
    raw = Path(review_path).read_bytes()
    if expected_digest is not None and hashlib.sha256(raw).hexdigest() != expected_digest:
        raise ValueError("review file changed")
    review = json.loads(raw)
    if (review.get("schema") != 1 or review.get("build_kind") != "uninstrumented"
            or review.get("names") != NAMES or not re.fullmatch(r"(?:[0-9a-f]{40}|[0-9a-f]{64})", review.get("source_commit", ""))):
        raise ValueError("review must identify the exact group, source commit and uninstrumented build")
    source = abs_path(review["source_root"])
    binary = abs_path(review["test_binary"])
    watt = abs_path(review["watt_binary"])
    cargo = abs_path(review["cargo_artifacts"])
    build = abs_path(review["build_evidence"])
    env_dep = abs_path(review["environment_dep_info"])
    cli_dep = abs_path(review["watt_dep_info"])
    files = review["expected_sha256"]
    if not isinstance(files, dict) or not all(Path(path).is_absolute() and
            re.fullmatch(r"[0-9a-f]{64}", value) for path, value in files.items()):
        raise ValueError("review must pin every evidence, artifact and dependency digest")
    required = {str(path) for path in [binary, watt, cargo, build, env_dep, cli_dep]}
    required.update(str((source / name).resolve(strict=True)) for name in REQUIRED_SOURCES)
    for config in (".cargo/config", ".cargo/config.toml"):
        if (source / config).is_file():
            required.add(str((source / config).resolve(strict=True)))
    records = [json.loads(line) for line in cargo.read_text().splitlines() if line.startswith("{")]
    for artifact, name, kind, expected_test in ((binary, "environment", "test", True), (watt, "watt", "bin", False)):
        matches = [record for record in records if record.get("reason") == "compiler-artifact"
                   and record.get("executable") == str(artifact) and record.get("target", {}).get("name") == name
                   and kind in record.get("target", {}).get("kind", [])
                   and record.get("profile", {}).get("test") is expected_test
                   and Path(record.get("target", {}).get("src_path", "/")).is_relative_to(source)]
        if not matches:
            raise ValueError(f"missing exact Cargo JSON compiler-artifact for {name}")
    env_sources, env_contents = dep_inputs(env_dep, binary, source)
    cli_sources, _ = dep_inputs(cli_dep, watt, source)
    required.update(env_sources | cli_sources)
    if f"# env-dep:CARGO_BIN_EXE_watt={watt}" not in env_contents.splitlines():
        raise ValueError("Cargo dep-info embedded C0 path mismatch")
    with binary.open("rb") as stream, mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as executable:
        if executable.find(os.fsencode(watt)) < 0:
            raise ValueError("C0 path absent from exact test binary")
    for artifact in (binary, watt):
        no_coverage_sections(artifact)
    for path in review.get("runtime_inputs", []):
        required.add(str(abs_path(path)))
    absent = review.get("absent_inputs", [])
    if not isinstance(absent, list) or not all(Path(path).is_absolute() for path in absent):
        raise ValueError("runtime absence declarations must be absolute paths")
    if review.get("runtime_reviewed") is True:
        required.add(str(abs_path(review["runtime_audit_evidence"])))
    if not required.issubset(files):
        raise ValueError("artifact provenance, fixture/dependency or runtime inputs are unpinned")
    if verify_hashes and any(digest(path) != expected for path, expected in files.items()):
        raise ValueError("stale artifact/source review; build current artifacts in the normal workflow")
    return review, raw


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--review", required=True, type=Path)
    parser.add_argument("--review-sha256", required=True, help="independently approved review file SHA-256")
    parser.add_argument("--state", required=True, type=Path)
    parser.add_argument("--timeout-seconds", type=int, default=25)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--plan", action="store_true", help="verify review/provenance without running the group")
    mode.add_argument("--audit-run", action="store_true", help="execute exact group fresh under external file-access audit")
    mode.add_argument("--reuse", action="store_true", help="allow PASS reuse only after runtime audit review")
    mode.add_argument("--fresh", action="store_true", help="discard matching old receipt and execute exact group")
    args = parser.parse_args()
    try:
        review, raw = validate_review(args.review, args.review_sha256, verify_hashes=args.plan)
        git = shutil.which("git")
        if git is None or subprocess.run([git, "--no-optional-locks", "-C", review["source_root"],
                                          "rev-parse", "HEAD"], capture_output=True, text=True,
                                         check=True).stdout.strip() != review["source_commit"]:
            raise ValueError("source checkout differs from reviewed build pin")
        if args.plan:
            print(f"Reviewed {len(review['expected_sha256'])} pinned inputs for {NAMES[0]}; no test executed")
            return 0
        if not args.audit_run and review.get("runtime_reviewed") is not True:
            raise ValueError("runtime closure must be independently reviewed before reuse or matching fresh mode")
        helpers = runpy.run_path(str(ROOT / "scripts/dev-reference-receipt.py"))
        state = args.state.absolute()
        helpers["secure_dir"](state)
        scratch = state / "scratch"
        helpers["secure_dir"](scratch)
        env = {"LC_ALL": "C", "LANG": "C", "TZ": "UTC", "HOME": str(scratch),
               "TMPDIR": str(scratch), "WATT_TEST_SCRATCH": str(scratch), "PATH": "/nonexistent",
               "WATT_BUILD_CACHE_DIR": "", "WATT_TEST_CACHE_DIR": "", "WATT_JIT_CACHE_DIR": ""}
        binary = review["test_binary"]
        command = [sys.executable, "-I", "-S", str(ROOT / "scripts/run-environment-exact.py"),
                   "--binary", binary, "--review", str(args.review.absolute()), "--review-sha256",
                   hashlib.sha256(raw).hexdigest(), "--timeout-seconds", str(args.timeout_seconds), *NAMES]
        if args.audit_run:
            return subprocess.run(command, cwd=review["source_root"], env=env, check=False).returncode
        # All runtime audit and build evidence bytes are pinned by the reviewed
        # manifest; a stale source cannot silently run an old Cargo artifact.
        expected = review["expected_sha256"] | {str(args.review.absolute()): hashlib.sha256(raw).hexdigest()}
        inputs = list(expected) + [str(ROOT / "scripts/run-environment-exact.py"),
                                  str(ROOT / "scripts/dev-environment-receipt.py"),
                                  str(ROOT / "scripts/dev-reference-receipt.py")]
        absent = review["absent_inputs"] + ["/etc/ld.so.preload", "/etc/ld-nix.so.preload", "/etc/ssl/openssl.cnf"]
        for path in (binary, review["watt_binary"], sys.executable):
            libs = helpers["dynamic_libraries"](Path(path).resolve(strict=True))
            inputs.extend(libs)
            for library in libs:
                if library not in expected:
                    raise ValueError("runtime loader dependency was not covered by independent review")
                if Path(library).name.startswith("ld-linux"):
                    absent.append(str(Path(library).parent.parent / "etc/ld.so.cache"))
        inputs.append("/sys/devices/system/cpu/online")
        groups = Path("/proc/self/cgroup").read_text().splitlines()
        unified = next((line[3:] for line in groups if line.startswith("0::")), None)
        if unified is None:
            raise ValueError("unknown resource configuration")
        group = Path("/sys/fs/cgroup") / unified.lstrip("/")
        for level in [group, *group.parents]:
            if not level.is_relative_to("/sys/fs/cgroup"):
                break
            for name in ("memory.high", "memory.max", "cpu.max", "cpuset.cpus.effective"):
                limit = level / name
                if limit.is_file():
                    inputs.append(str(limit))
        contract = json.dumps({"closed_inputs": True, "command": command, "inputs": sorted(set(inputs)),
                               "expected_sha256": expected, "absent_inputs": sorted(set(absent))}, sort_keys=True).encode()
        contract_hash = hashlib.sha256(contract).hexdigest()
        manifest = state / (contract_hash + ".json")
        if not manifest.exists():
            with tempfile.NamedTemporaryFile(dir=state, delete=False) as stream:
                temporary = Path(stream.name)
                try:
                    stream.write(contract)
                    stream.flush()
                    os.replace(temporary, manifest)
                finally:
                    temporary.unlink(missing_ok=True)
        if manifest.is_symlink() or manifest.read_bytes() != contract:
            raise ValueError("generated manifest differs from reviewed contract")
        return subprocess.run([sys.executable, "-I", "-S", ROOT / "scripts/dev-test-receipt.py", "--cache",
                               state / "receipts", "--manifest-sha256", contract_hash, manifest,
                               "--strict-contract", "--fresh" if args.fresh else "--reuse"], cwd=review["source_root"], env=env,
                              check=False).returncode
    except (OSError, ValueError, KeyError, TypeError, struct.error, subprocess.SubprocessError) as error:
        print(f"WATTLE receipt refused: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
