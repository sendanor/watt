"""Build and smoke-test one native CLI without publishing credentials."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform as host
import re
import shutil
import subprocess
import tempfile
import tomllib

SOURCE = Path("source")
RUST = "1.98.1"
PLATFORMS = {
    "linux-x64": ("ubuntu-24.04", "x86_64-unknown-linux-gnu"),
    "linux-arm64": ("ubuntu-24.04-arm", "aarch64-unknown-linux-gnu"),
    "macos-x64": ("macos-15-intel", "x86_64-apple-darwin"),
    "macos-arm64": ("macos-15", "aarch64-apple-darwin"),
    "windows-x64": ("windows-2025", "x86_64-pc-windows-msvc"),
    "windows-arm64": ("windows-11-arm", "aarch64-pc-windows-msvc"),
}


def require(ok, message):
    if not ok:
        raise ValueError(message)


def executable(platform):
    return "watt.exe" if platform.startswith("windows-") else "watt"


def check_host(platform, runner):
    system, arch = platform.split("-")
    os_name, kernel = {
        "linux": ("Linux", "Linux"), "macos": ("macOS", "Darwin"),
        "windows": ("Windows", "Windows"),
    }[system]
    machines = {"arm64": {"arm64", "aarch64"}, "x64": {"amd64", "x86_64"}}
    require(runner == PLATFORMS[platform][0]
            and os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted"
            and os.environ.get("RUNNER_OS") == os_name
            and os.environ.get("RUNNER_ARCH") == arch.upper()
            and host.system() == kernel and host.machine().lower() in machines[arch],
            "expected the selected native GitHub-hosted runner")


def check_architecture(path, platform):
    # Windows and macOS can run emulated binaries, so smoke alone is insufficient.
    system, arch = platform.split("-")
    arm = arch == "arm64"
    with path.open("rb") as stream:
        header = stream.read(64)
        require(len(header) == 64, "truncated executable")
        if system == "linux":
            valid = (header.startswith(b"\x7fELF\x02\x01")
                     and int.from_bytes(header[18:20], "little") == (183 if arm else 62))
        elif system == "macos":
            valid = (header.startswith(b"\xcf\xfa\xed\xfe")
                     and int.from_bytes(header[4:8], "little") == (0x100000c if arm else 0x1000007))
        else:
            stream.seek(int.from_bytes(header[60:64], "little"))
            valid = header.startswith(b"MZ") and stream.read(6) == (
                b"PE\0\0" + (b"\x64\xaa" if arm else b"\x64\x86"))
        require(valid, "unexpected native binary architecture")


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def metadata(platform, source):
    require(re.fullmatch("[0-9a-f]{64}", source), "expected a full SHA-256 commit")
    pin = tomllib.loads((SOURCE / "rust-toolchain.toml").read_text("utf8"))
    require(pin["toolchain"]["channel"] == RUST, "unexpected Rust pin")
    package = tomllib.loads((SOURCE / "Cargo.toml").read_text("utf8"))["package"]
    require(package["name"] == "watt", "unexpected package")
    runner, target = PLATFORMS[platform]
    return dict(source=source, platform=platform, runner=runner, target=target,
                rust=RUST, version=package["version"], lock_sha256=digest(SOURCE / "Cargo.lock"))


def encode(receipt):
    return (json.dumps(receipt, sort_keys=True) + "\n").encode()


def validate_receipt(directory: Path, platform: str, source: str) -> dict:
    """Check incoming artifacts as data. Never execute them during packaging."""
    binary = directory / executable(platform)
    report = directory / "build.json"
    require(not directory.is_symlink() and set(directory.iterdir()) == {binary, report},
            "unexpected artifact contents")
    for path in (binary, report):
        require(not path.is_symlink() and path.is_file() and path.stat().st_nlink == 1,
                "expected ordinary single-link files")
    check_architecture(binary, platform)
    expected = dict(metadata(platform, source), sha256=digest(binary))
    require(report.stat().st_size == len(encode(expected)) and report.read_bytes() == encode(expected),
            "build receipt mismatch")
    return expected


def run(*args, cwd=SOURCE, code=0):
    result = subprocess.run(args, cwd=cwd, capture_output=True, encoding="utf8",
                            errors="replace", timeout=120)
    require(result.returncode == code,
            f"{args[0]} returned {result.returncode} instead of {code}: {result.stderr}")
    return result.stdout, result.stderr


def smoke(binary, version, work):
    def cli(*args, code=0):
        return run(binary, *args, cwd=work, code=code)

    shutil.copyfile(SOURCE / "examples/types/branches.watt", work / "branches.watt")
    shutil.copyfile(SOURCE / "tests/gc/shared/i31-cast.wat.txt", work / "gc.wat")
    require(cli("--version")[0].strip() == f"watt {version}", "wrong CLI version")
    cli("build", "branches.watt", "-o", "branches.wasm")
    require(cli("test", "branches.watt")[0].splitlines() == [
        "PASS test_choose (1)", "PASS test_choose#2 (1)", "PASS test_main (1)"
    ], "unexpected typed test results")
    require(cli("run", "branches.wasm")[0].strip() == "42", "wrong typed result")
    saved = digest(work / "branches.wasm")
    (work / "bad.wat").write_bytes(b"(module (func (result i32) f64.const 0))\n")
    error = cli("build", "bad.wat", "-o", "branches.wasm", code=2)[1]
    require("type mismatch" in error and digest(work / "branches.wasm") == saved,
            "invalid build must preserve the previous product")
    cli("build", "gc.wat", "-o", "gc.wasm")
    require("WebAssembly GC is not supported by the Wasmtime runtime"
            in cli("run", "gc.wasm", code=2)[1], "expected GC execution denial")


def build(platform, runner, source):
    check_host(platform, runner)
    data = metadata(platform, source)
    require(run("git", "rev-parse", "HEAD")[0].strip() == source
            and not run("git", "status", "--porcelain", "--ignored")[0],
            "source must be a clean checkout of the selected commit")
    for key in list(os.environ):
        if key.startswith(("WATT_", "CARGO_PROFILE_", "CARGO_TARGET_", "CARGO_BUILD_")) or key in {
            "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "RUSTC", "RUSTC_WRAPPER",
            "RUSTC_WORKSPACE_WRAPPER", "LLVM_PROFILE_FILE"
        }:
            del os.environ[key]
    target = data["target"]
    toolchain = f"{RUST}-{target}"
    subprocess.run(["rustup", "toolchain", "install", toolchain, "--profile", "minimal",
                    "--no-self-update"], check=True)
    rustc = run("rustup", "run", toolchain, "rustc", "-vV")[0].splitlines()
    require(f"host: {target}" in rustc and f"release: {RUST}" in rustc, "wrong Rust host or version")
    output = Path("out")
    output.mkdir()
    with tempfile.TemporaryDirectory() as scratch:
        work = Path(scratch).resolve()
        cargo_target = work / "target"
        subprocess.run(["rustup", "run", toolchain, "cargo", "build", "--locked", "--release",
                        "--bin", "watt", "--target", target, "--target-dir", cargo_target],
                       cwd=SOURCE, check=True)
        binary = output / executable(platform)
        shutil.copy(cargo_target / target / "release" / binary.name, binary)
        check_architecture(binary, platform)
        receipt = dict(data, sha256=digest(binary))
        smoke(binary.resolve(), data["version"], work)
        require(not run("git", "status", "--porcelain", "--ignored")[0], "build modified source")
        (output / "build.json").write_bytes(encode(receipt))
    validate_receipt(output, platform, source)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--platform", required=True, choices=PLATFORMS)
    parser.add_argument("--runner", required=True)
    parser.add_argument("--source", required=True)
    build(**vars(parser.parse_args()))
