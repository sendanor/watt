#!/usr/bin/env python3
"""A run-specific Cargo workspace wrapper for four-scope ordinary coverage."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys

CFG = "watt_selfgate_proof"
CLI_FLAGS = ["--check-cfg", f"cfg({CFG})", "--cfg", CFG]
COVERAGE = ["-C", "instrument-coverage"]


def require(ok, message):
    if not ok:
        raise ValueError(message)


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def values(args, flag):
    return [args[n + 1] if arg == flag else arg[len(flag)+1:]
            for n, arg in enumerate(args) if arg == flag or arg.startswith(flag + "=")]


def cli_output(args, target):
    # A --check-cfg declaration in Cargo.toml never enables the predicate.
    cfg = values(args, "--cfg")
    require(not any(c.split("=")[0].strip() == CFG for c in cfg)
            and not any(a.startswith("@") for a in args), "unreviewed rustc configuration")
    if values(args, "--crate-name") != ["watt"] or "--test" in args:
        return None
    suffix = [a.split("=", 1)[1] for a in args if a.startswith("extra-filename=")]
    out = target / "debug/deps"
    require(args.count("src/main.rs") == 1 and not cfg and "-o" not in args
            and values(args, "--crate-type") == ["bin"]
            and values(args, "--out-dir") == [str(out)]
            and values(args, "--emit") == ["dep-info,link"]
            and len(suffix) == 1 and re.fullmatch("-[a-f0-9]+", suffix[0]),
            "unexpected ordinary CLI compilation")
    return out / ("watt" + suffix[0])


def recipe(work, args, cli_sha):
    root = Path.cwd()
    output = cli_output(args, root / "target")
    require(output is not None, "not an ordinary CLI link")
    wrapper = work / "ordinary-rustc"
    require(not wrapper.is_symlink() and digest(wrapper) == digest(root / "scripts/coverage-ordinary.py"),
            "ordinary wrapper changed")
    compiler = Path(shutil.which(args[0])).resolve(strict=True)
    require(compiler == Path(shutil.which("rustc")).resolve(strict=True), "ordinary rustc differs")
    plan = work / "broker-plan.json"
    tree = json.loads((work / "reviewed-inventory.json").read_bytes())["tree"]
    require(json.loads(plan.read_bytes())["tree"] == tree, "different ordinary source tree")
    argv = args + CLI_FLAGS + COVERAGE
    return dict(argv=argv, argv_sha256=hashlib.sha256(json.dumps(argv).encode()).hexdigest(),
                tree=tree, work=str(work), output=str(output), status=0, cli_sha256=cli_sha,
                rustc=str(compiler), rustc_sha256=digest(compiler), wrapper_sha256=digest(wrapper),
                main_sha256=digest(root / "src/main.rs"), approval_sha256=digest(plan))


def verify(work, cli_sha):
    raw = (work / "ordinary-cli.json").read_bytes()
    record = json.loads(raw)
    require(raw == (json.dumps(record, sort_keys=True, indent=2) + "\n").encode(),
            "noncanonical ordinary CLI receipt")
    original = record["argv"][:-len(CLI_FLAGS + COVERAGE)]
    require(record == recipe(work, original, cli_sha), "ordinary CLI build receipt differs")


def main():
    args = sys.argv[1:]
    work = Path(os.environ["WATT_COVERAGE_RUST_LEAF"])
    target = Path.cwd() / "target"
    require(work.resolve(strict=True) == work and work.parent == target / "coverage"
            and Path(__file__).absolute() == work / "ordinary-rustc"
            and os.environ["WATT_COVERAGE_WRAPPER"] == "1"
            and os.environ["WATT_TEST_SCRATCH"] == str(work)
            and os.environ["LLVM_PROFILE_FILE"] == str(work / "build-profiles/%m-%p.profraw"),
            "ordinary wrapper outside its coverage run")
    output = cli_output(args, target)
    if output is None:
        os.execvp(args[0], args + COVERAGE)
    # Cargo fingerprints the unique wrapper path. Still require a fresh
    # link and a single successful callback before dispatching any group.
    receipt = work / "ordinary-cli.json"
    require(not os.path.lexists(receipt) and not os.path.lexists(output), "old ordinary link")
    record = recipe(work, args, None)
    subprocess.run(record["argv"], check=True, close_fds=False)
    require(output.is_file() and not output.is_symlink(), "missing ordinary CLI output")
    record["cli_sha256"] = digest(output)
    with receipt.open("x") as stream:
        json.dump(record, stream, sort_keys=True, indent=2)
        stream.write("\n")


if __name__ == "__main__":
    main()
