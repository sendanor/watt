#!/usr/bin/env python3
"""Reviewed WABT/Node reference-group recipe for development PASS receipts."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import struct
import runpy
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parent.parent
AUDITED = {
    "scripts/check-references.mjs": "18c6068c1495a66018d2f0515f157fd9ee953029125fb2ef583cab95dafd8f99",
    "scripts/default-host-env.mjs": "637302f2fc038957a34d1b5b2e72f001c094e16a421f3d7e0715c9733e32f565",
}
# Executable identities from the initial Linux file-access audit. New tool
# builds still run (fresh); expand this list only after reviewing their closure.
AUDITED_TOOLS = {
    "node": "260e358e58fa2f91f90938863a79009ec8ad4b8174a6ab684c99e31c216e2490",
    "wat2wasm": "bd0af3facfe5d0517be778028ba9cf18da5a77f9e747ebf4aa3e5777dd632dda",
    "wasm-validate": "ae629ff60e8f432cee2146d5dfe9e9f557c8523d323b7c907d2407232539daff",
    "watt": "f987e0a75403f4db1014141ea6f7ce5e087b05c6084b8ff77d90848d832b92c6",
}
FIXTURES = ["tests/references/" + name for name in (
    "dispatch.wat", "extern.wat", "imports.wat", "inline.wat", "transfer.wat", "invalid.txt")
] + ["examples/compat/segments.wat"]


def secure_dir(path):
    private_directory = runpy.run_path(str(ROOT / "scripts/dev-test-receipt.py"))["private_directory"]
    with private_directory(path):
        return path


def interpreter(executable):
    # The audited host uses little-endian ELF64 and the glibc loader. Inspect
    # PT_INTERP rather than invoking an unaudited tool's main entry point.
    with executable.open("rb") as stream:
        header = stream.read(64)
        if len(header) != 64 or header[:6] != b"\x7fELF\x02\x01":
            raise ValueError("unknown ELF layout")
        offset = struct.unpack_from("<Q", header, 32)[0]
        size, count = struct.unpack_from("<HH", header, 54)
        if size != 56 or count > 128:
            raise ValueError("unknown ELF program header")
        for index in range(count):
            stream.seek(offset + index * size)
            program = stream.read(size)
            if len(program) != size:
                raise ValueError("truncated ELF program header")
            if struct.unpack_from("<I", program)[0] == 3:
                start = struct.unpack_from("<Q", program, 8)[0]
                length = struct.unpack_from("<Q", program, 32)[0]
                if length > 4096:
                    raise ValueError("unknown ELF interpreter")
                stream.seek(start)
                loader = Path(os.fsdecode(stream.read(length).rstrip(b"\0")))
                if (not loader.is_relative_to("/nix/store") or
                        loader.name != "ld-linux-x86-64.so.2" or
                        loader.stat().st_mode & 0o222):
                    raise ValueError("unexpected ELF interpreter")
                return loader
    raise ValueError("missing ELF interpreter")


def dynamic_libraries(executable):
    # Query the executable's own ELF loader in the same restricted environment;
    # ldd can use an unrelated system loader on Nix. Unknown formats fail closed.
    loader = interpreter(executable)
    output = subprocess.run([loader, "--list", executable], env={"LC_ALL": "C"},
                            capture_output=True, text=True, timeout=5, check=True).stdout
    libraries = []
    for line in output.splitlines():
        if "linux-vdso.so" in line:
            continue
        match = re.fullmatch(r"\s*(?:\S+ => )?(/\S+) \(0x[0-9a-f]+\)", line)
        if match is None:
            raise ValueError("unknown loader dependency")
        libraries.append(match.group(1))
    if not libraries:
        raise ValueError("no loader dependencies identified")
    return libraries


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--node", required=True, type=Path)
    parser.add_argument("--wabt-dir", required=True, type=Path)
    parser.add_argument("--watt", type=Path, help="include native C0 assertions; otherwise WABT-only")
    parser.add_argument("--state", required=True, type=Path, help="private local state directory")
    parser.add_argument("--reuse", action="store_true")
    parser.add_argument("--fresh", action="store_true")
    args = parser.parse_args()
    node = args.node.resolve(strict=True)
    wabt = args.wabt_dir.resolve(strict=True)
    watt = args.watt.resolve(strict=True) if args.watt else None
    state = args.state.absolute()
    secure_dir(state)
    scratch = state / "scratch"
    secure_dir(scratch)
    env = {"LC_ALL": "C", "LANG": "C", "TZ": "UTC", "HOME": str(scratch),
           "TMPDIR": str(scratch), "PATH": str(wabt)}
    if watt:
        env["WATT"] = str(watt)
    command = [str(node), "--disable-warning=ExperimentalWarning",
               str(ROOT / "scripts/check-references.mjs"), "--native" if watt else "--reference-only"]
    fresh = lambda: subprocess.run(command, cwd=ROOT, env=env, check=False).returncode
    if not args.reuse and not args.fresh:
        return fresh()
    try:
        if not sys.platform.startswith("linux"):
            raise ValueError("runtime closure audited only on Linux")
        expected = {str(ROOT / path): digest for path, digest in AUDITED.items()}
        absent = ["/etc/ld.so.preload", "/etc/ld-nix.so.preload", "/etc/ssl/openssl.cnf"]
        tools = [node, wabt / "wat2wasm", wabt / "wasm-validate"] + ([watt] if watt else [])
        inputs = [str(ROOT / path) for path in [*AUDITED, *FIXTURES]] + [__file__]
        # Fingerprint the actual paths opened through PATH, not only their targets.
        for name, tool in zip(AUDITED_TOOLS, tools):
            expected[str(tool)] = AUDITED_TOOLS[name]
            inputs.append(str(tool))
            libs = dynamic_libraries(tool)
            inputs.extend(libs)
            for library in libs:
                if Path(library).name.startswith("ld-linux"):
                    config = Path(library).parent.parent / "etc/ld.so.cache"
                    absent.append(str(config))
        inputs.extend(dynamic_libraries(Path(sys.executable).resolve(strict=True)))
        for path in absent:
            if os.path.lexists(path):
                raise ValueError("unexpected host runtime configuration")
        # CPU availability and cgroup configured memory limits affect engine setup.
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
        # The manifest is stable on repeat calls and contains no environment secrets.
        contract = json.dumps({"closed_inputs": True, "command": command,
                               "inputs": sorted(set(inputs)), "expected_sha256": expected,
                               "absent_inputs": sorted(set(absent))}, sort_keys=True).encode()
        manifest = state / (hashlib.sha256(contract).hexdigest() + ".json")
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
            raise ValueError("manifest is not the expected closed-input contract")
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print(f"Reference receipt bypass: {error}", file=sys.stderr)
        return fresh()
    return subprocess.run([sys.executable, "-I", "-S", ROOT / "scripts/dev-test-receipt.py", "--cache",
                           state / "receipts", "--manifest-sha256", hashlib.sha256(contract).hexdigest(),
                           manifest, "--fresh" if args.fresh else "--reuse"],
                          cwd=ROOT, env=env, check=False).returncode


if __name__ == "__main__":
    status = main()
    sys.exit(status if status >= 0 else 128 - status)
