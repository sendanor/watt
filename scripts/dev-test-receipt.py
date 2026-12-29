#!/usr/bin/env python3
"""Opt-in PASS receipts for audited, closed-input development test groups."""

import argparse
from contextlib import contextmanager
import fcntl
import hashlib
import json
import os
from pathlib import Path
import platform
import stat
import subprocess
import sys
import tempfile


SCHEMA = 2


def stat_signature(info):
    return (info.st_ino, info.st_dev, info.st_size, info.st_mtime_ns,
            info.st_ctime_ns, info.st_mode, info.st_uid, info.st_gid)


def signature(path):
    return (str(path.resolve(strict=True)), *stat_signature(path.stat()))


def file_identity(path):
    path = Path(path).absolute()
    before = signature(path)
    if not stat.S_ISREG(before[6]):
        raise ValueError(f"not a regular input: {path}")
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        if stat_signature(os.fstat(stream.fileno())) != before[1:]:
            raise ValueError(f"input changed before open: {path}")
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
        if stat_signature(os.fstat(stream.fileno())) != before[1:]:
            raise ValueError(f"input changed while open: {path}")
    if before != signature(path):
        raise ValueError(f"input changed while reading: {path}")
    # The signature also detects ordinary replacements and metadata changes.
    return [str(path), *before, digest.hexdigest()]


def check_absent(paths):
    if any(os.path.lexists(path) for path in paths):
        raise ValueError("unexpected previously absent input")


def key_for(manifest, manifest_bytes, command, files, expected, absent):
    # Never print or store individual environment values in receipts.
    check_absent(absent)
    runtime_files = []
    for module in list(sys.modules.values()):
        for attribute in ("__file__", "__cached__"):
            path = getattr(module, attribute, None)
            if path and Path(path).is_file():
                runtime_files.append(path)
    paths = {str(Path(path).absolute()) for path in [*files, *runtime_files, manifest,
                                                     __file__, sys.executable, command[0]]}
    expected = {str(Path(path).absolute()): digest for path, digest in expected.items()}
    expected[str(Path(manifest).absolute())] = hashlib.sha256(manifest_bytes).hexdigest()
    if not set(expected).issubset(paths):
        raise ValueError("reviewed digest refers to an undeclared input")
    identities = [file_identity(path) for path in sorted(paths)]
    for identity in identities:
        if identity[0] in expected and identity[-1] != expected[identity[0]]:
            raise ValueError("reviewed input digest changed")
    host = Path("/proc/sys/kernel/random/boot_id")
    boot_id = host.read_text().strip() if host.is_file() else None
    data = [SCHEMA, os.getcwd(), list(os.uname()), boot_id, platform.python_version(),
            sorted(os.environ.items()), command, sorted(absent), identities]
    key = hashlib.sha256(json.dumps(data, ensure_ascii=True,
                                    separators=(",", ":")).encode()).hexdigest()
    return key, identities


def unchanged(identities):
    return all(tuple(identity[1:-1]) == signature(Path(identity[0])) for identity in identities)


def owned_private_dir(fd):
    info = os.fstat(fd)
    if (not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid()
            or stat.S_IMODE(info.st_mode) != 0o700):
        raise ValueError("receipt anchor is not an owner-private directory")
    return info


@contextmanager
def private_directory(path):
    # The explicitly selected owner-private parent is the trust anchor. Open
    # it once, verify it, and perform all cache operations via descriptors;
    # ancestors cannot redirect an opened directory even in a user namespace.
    # No symlink components are accepted at initial resolution.
    path = Path(path).absolute()
    if path.resolve() != path:
        raise ValueError("receipt path has a symlink ancestor")
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    parent = os.open(path.parent, flags)
    try:
        owned_private_dir(parent)
        try:
            os.mkdir(path.name, 0o700, dir_fd=parent)
        except FileExistsError:
            pass
        directory = os.open(path.name, flags, dir_fd=parent)
        try:
            owned_private_dir(directory)
            # Linux descriptor-relative pathname also works for tempfile and
            # atomic rename. Never hand this path to an unrelated subprocess.
            yield Path(f"/proc/self/fd/{directory}")
        finally:
            os.close(directory)
    finally:
        os.close(parent)


@contextmanager
def key_lock(path):
    fd = os.open(path, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600)
    try:
        info = os.fstat(fd)
        if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid()
                or stat.S_IMODE(info.st_mode) != 0o600 or info.st_nlink != 1):
            raise ValueError("untrusted receipt lock")
        # Do not unlink locks: concurrent waiters must refer to the same inode.
        fcntl.flock(fd, fcntl.LOCK_EX)
        yield
    finally:
        os.close(fd)


def hit(path, key):
    try:
        with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK),
                       "rb") as stream:
            info = os.fstat(stream.fileno())
            if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid()
                    or stat.S_IMODE(info.st_mode) != 0o600 or info.st_nlink != 1):
                return False
            return stream.read(80) == f"PASS {SCHEMA} {key}\n".encode()
    except OSError:
        return False


def store(path, key):
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as stream:
        temporary = Path(stream.name)
        try:
            stream.write(f"PASS {SCHEMA} {key}\n".encode())
            stream.flush()
            os.fsync(stream.fileno())
            os.replace(temporary, path)
        finally:
            temporary.unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--reuse", action="store_true", help="allow routine PASS reuse")
    parser.add_argument("--fresh", action="store_true", help="force a run; discard a matching old receipt")
    parser.add_argument("--cache", required=True, help="owner-private directory")
    parser.add_argument("--strict-contract", action="store_true",
                        help="refuse rather than run an unreviewed fallback when inputs or cache trust change")
    parser.add_argument("--manifest-sha256", help="expected manifest digest from a reviewed recipe")
    parser.add_argument("manifest", help="reviewed JSON closed-input contract")
    args = parser.parse_args()
    manifest_bytes = Path(args.manifest).read_bytes()
    if args.manifest_sha256 is not None and hashlib.sha256(manifest_bytes).hexdigest() != args.manifest_sha256:
        parser.error("manifest differs from reviewed recipe")
    contract = json.loads(manifest_bytes)
    command = contract["command"]
    files = contract["inputs"]
    if (not isinstance(command, list) or not command or
            not all(isinstance(item, str) for item in command) or
            not os.path.isabs(command[0]) or not isinstance(files, list) or
            not all(isinstance(item, str) for item in files)):
        parser.error("command must start with an absolute executable; inputs must be paths")
    absent = contract.get("absent_inputs", [])
    if not isinstance(absent, list) or not all(isinstance(path, str) for path in absent):
        parser.error("absent_inputs must be path strings")
    expected = contract.get("expected_sha256", {})
    if not isinstance(expected, dict) or not all(
            isinstance(path, str) and isinstance(digest, str) and len(digest) == 64
            and all(char in "0123456789abcdef" for char in digest)
            for path, digest in expected.items()):
        parser.error("expected_sha256 must map declared paths to reviewed SHA-256 values")

    def run():
        status = subprocess.run(command, check=False).returncode
        return status if status >= 0 else 128 - status

    if args.strict_contract and (not (args.reuse or args.fresh) or contract.get("closed_inputs") is not True
                                 or not args.manifest_sha256):
        parser.error("strict mode requires --reuse or --fresh and a reviewed closed-input manifest digest")
    if (args.reuse or args.fresh) and contract.get("closed_inputs") is True:
        try:
            with private_directory(args.cache) as directory:
                key, identities = key_for(args.manifest, manifest_bytes, command, files, expected, absent)
                receipt = directory / key
                with key_lock(directory / (key + ".lock")):
                    check_absent(absent)
                    if not unchanged(identities):
                        raise ValueError("input changed while waiting for receipt lock")
                    if args.fresh:
                        receipt.unlink(missing_ok=True)
                        return run()
                    if hit(receipt, key):
                        print(f"CACHED PASS (development receipt {key}; no test executed)", flush=True)
                        return 0
                    status = run()
                    if status == 0:
                        try:
                            if key_for(args.manifest, manifest_bytes, command, files, expected, absent)[0] == key:
                                store(receipt, key)
                                print(f"Fresh PASS receipt {key}", flush=True)
                        except (OSError, ValueError, TypeError) as error:
                            print(f"PASS not cached: {type(error).__name__}", file=sys.stderr)
                    return status
        except (OSError, ValueError, TypeError) as error:
            if args.strict_contract:
                print(f"Receipt contract refused: {type(error).__name__}; test not executed", file=sys.stderr)
                return 2
            print(f"No receipt lookup: {type(error).__name__}; running fresh", file=sys.stderr)
    return run()


if __name__ == "__main__":
    sys.exit(main())
