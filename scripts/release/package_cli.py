"""Assemble only verified CLI products on the unprivileged Linux runner."""

import argparse
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile

from control import provenance
from platform_build import PLATFORMS, executable, validate_receipt


TEMPLATES = Path(__file__).resolve().with_name("templates")
BOOTSTRAP_SOURCE = "21ddb0b0b820c73eca99c25a4d0060b24294cf54afb3c79be733be4a90b87ea7"
BOOTSTRAP_SHA = "958bde4745935f6a8e281190ede3ad3c9459b9df972c42d654e22b9f7a368081"
NOTICE = "THIRD-PARTY-NOTICES.txt"
LOCK_SHA = "3f43c96188d6231eee415150d3db7fb7a84c9408a59f04ddafd1053f7580646e"
LICENSE_SHA = "5ea938adabab6687b506b877c8ad4f398a25e861bbcfcb5822b823382d5775a5"
NOTICE_SHA = "a33d33239ce0a5a76ea85c955b6ca5fe8875295dc895d9fc2902d5ca25048a9f"


def digest(data):
    return hashlib.sha256(data).hexdigest()


def encode(value):
    return (json.dumps(value, indent=2, sort_keys=True) + "\n").encode()


def read(path, expected=None):
    if path.is_symlink() or not path.is_file() or path.stat().st_nlink != 1:
        raise ValueError(f"Expected a single regular file at {path}")
    data = path.read_bytes()
    if not data or (expected and digest(data) != expected):
        raise ValueError(f"Invalid digest or empty file at {path}")
    return data


def licenses(version):
    # Allow a root package version bump alone. Any dependency or resolution
    # change requires reviewing the notices and updating the pins together.
    lock = read(Path("source/Cargo.lock"))
    stanza = f'\nname = "watt"\nversion = "{version}"\n'.encode()
    original = b'\nname = "watt"\nversion = "0.1.0"\n'
    if lock.count(stanza) != 1 or digest(lock.replace(stanza, original)) != LOCK_SHA:
        raise ValueError("Review third-party notices against the new Cargo.lock")
    return {"LICENSE": read(Path("source/LICENSE"), LICENSE_SHA),
            NOTICE: read(TEMPLATES / NOTICE, NOTICE_SHA)}


def cli_archive(path, binary_name, binary, texts, receipt):
    # Create all entries from bytes, with no filesystem metadata or links.
    with path.open("xb") as output, gzip.GzipFile(
        filename="", mode="wb", fileobj=output, mtime=0
    ) as compressed, tarfile.open(fileobj=compressed, mode="w") as archive:
        files = {binary_name: binary, **texts, "build.json": encode(receipt)}
        for name, data in files.items():
            entry = tarfile.TarInfo(path.name.removesuffix(".tar.gz") + "/" + name)
            entry.mode = 0o755 if name == binary_name else 0o644
            entry.size = len(data)
            archive.addfile(entry, io.BytesIO(data))


def pack_npm(path, version, source, binary, texts):
    files = {"bin/watt": read(TEMPLATES / "launcher.sh"), "native/watt": binary,
             **texts, "README.md": read(TEMPLATES / "npm-readme.md")}
    files["package.json"] = encode({
        "name": "@sendanor/watt", "version": version, "license": "MIT",
        "description": "WATT CLI for Linux x86-64 with glibc 2.39 or newer",
        "repository": {"type": "git", "url": "git+https://github.com/sendanor/watt.git"},
        "os": ["linux"], "cpu": ["x64"], "libc": ["glibc"],
        "bin": {"watt": "bin/watt"}, "files": list(files),
        "wattSource": {"repository": "https://github.com/sendanor/watt",
                       "commit": source, "nativeSha256": digest(binary)},
    })
    with tempfile.TemporaryDirectory() as tmp:
        package = Path(tmp) / "pkg"
        for name, data in files.items():
            item = package / name
            item.parent.mkdir(parents=True, exist_ok=True)
            item.write_bytes(data)
            item.chmod(0o755 if name in ("bin/watt", "native/watt") else 0o644)
        subprocess.run(["npm", "pack", "--offline", "--ignore-scripts", "--silent"],
                       cwd=package, env={"PATH": os.environ["PATH"], "HOME": tmp},
                       check=True)
        data = read(package / path.name)
        # Inspect the packer's own output without extracting anything.
        with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
            pending = {"package/" + name: content for name, content in files.items()}
            for item in archive:
                mode = 0o755 if item.name in ("package/bin/watt", "package/native/watt") else 0o644
                if (not item.isfile() or item.name not in pending or item.mode != mode
                        or archive.extractfile(item).read() != pending.pop(item.name)):
                    raise ValueError("Unexpected npm entry")
            if pending:
                raise ValueError("Incomplete npm package")
        path.write_bytes(data)


def assemble(version, source, incoming, dist):
    number = r"(?:0|[1-9][0-9]{0,8})"
    if not re.fullmatch(rf"{number}\.{number}\.{number}", version):
        raise ValueError("Expected a stable version")
    if not re.fullmatch("[0-9a-f]{64}", source):
        raise ValueError("Expected a full commit ID")
    if dist.exists() or dist.is_symlink():
        raise ValueError("Output directory must be new")
    if incoming.is_symlink() or {p.name for p in incoming.iterdir()} != set(PLATFORMS):
        raise ValueError("Expected exactly the release matrix")
    texts = licenses(version)
    builds = {}
    manifest = {"provenance": provenance(), "version": version, "source": source, "builds": builds}
    with tempfile.TemporaryDirectory(dir=dist.parent) as tmp:
        stage = Path(tmp) / "release"
        stage.mkdir()
        npm = stage / f"sendanor-watt-{version}.tgz"
        if version == "0.1.0":
            if source != BOOTSTRAP_SOURCE:
                raise ValueError("Unexpected bootstrap source")
            npm.write_bytes(read(Path("bootstrap.tgz"), BOOTSTRAP_SHA))
            manifest["note"] = (
                "The npm package uses the original 0.1.0 Linux x64 build from this "
                "source, produced independently of the release matrix."
            )
        for platform in sorted(PLATFORMS):
            folder = incoming / platform
            name = executable(platform)
            receipt = validate_receipt(folder, platform, source)
            if receipt["version"] != version:
                raise ValueError(f"Version mismatch for {platform}")
            binary = read(folder / name, receipt["sha256"])
            builds[platform] = receipt
            cli_archive(stage / f"watt-{version}-{platform}.tar.gz",
                        name, binary, texts, receipt)
            if platform == "linux-x64" and version != "0.1.0":
                pack_npm(npm, version, source, binary, texts)
        hashes = {path.name: digest(read(path)) for path in stage.iterdir()}
        manifest["assets"] = hashes.copy()
        metadata = encode(manifest)
        (stage / "MANIFEST.json").write_bytes(metadata)
        hashes["MANIFEST.json"] = digest(metadata)
        (stage / "SHA256SUMS").write_bytes("".join(
            f"{hashes[name]}  {name}\n" for name in sorted(hashes)
        ).encode())
        stage.rename(dist)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--incoming", type=Path, default=Path("incoming"))
    parser.add_argument("--dist", type=Path, default=Path("dist"))
    args = parser.parse_args()
    assemble(args.version, args.commit, args.incoming, args.dist)
