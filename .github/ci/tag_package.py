"""Prepare one deterministic CLI package from the just-tested executable."""

import io
import os
from pathlib import Path
import shutil
import sys
import tarfile
import tomllib
import zipfile
import zlib

sys.path.insert(0, str(Path(__file__).resolve().parent))
import ci
import package_cli as package
from platform_build import SOURCE, require
import platform_build as native

POLICY = "public-cli-7d-v1"
RETENTION_SECONDS = 7 * 86400
KIND = "watt-tested-package-v3"
LIMIT = 64 * 1024 * 1024


def licenses(version):
    crate = tomllib.loads(package.read(SOURCE / "Cargo.toml").decode("utf-8"))["package"]
    require(crate.get("license") == "MIT" and "license-file" not in crate,
            "expected the reviewed MIT package declaration")
    return package.licenses(version)


def job_attempt(run, key):
    """Only call after validating the run's attempt history."""
    return 2 if run["run_attempt"] == 2 and key == ci.RETRY_PLATFORM else 1


def filename(version, run_id, key, attempt=1):
    return f"watt-ci-v{version}-{run_id}-{attempt}-{key}.zip"


def verified_tar(snapshot, stem, binary_name, expected):
    # Tar iteration alone can stop before gzip verifies the CRC and length.
    # Check the canonical headers, end markers and padding as well as payloads.
    reference = io.BytesIO()
    with tarfile.open(fileobj=reference, mode="w") as archive:
        for name, body in expected.items():
            entry = tarfile.TarInfo(f"{stem}/{name}")
            entry.mode = 0o755 if name == binary_name else 0o644
            entry.size = len(body)
            archive.addfile(entry, io.BytesIO(body))
    require(len(reference.getbuffer()) <= LIMIT, "oversize uncompressed CLI archive")
    stream = zlib.decompressobj(wbits=31)
    try:
        raw = stream.decompress(snapshot, len(reference.getbuffer()) + 1)
    except zlib.error as exc:
        raise ValueError("invalid gzip stream") from exc
    # The pinned GzipFile writer uses mtime=0, maximum compression and
    # OS=unknown on all six systems. It writes no platform or filename.
    require(snapshot[:10] == b"\x1f\x8b\x08" + bytes(5) + b"\x02\xff" and stream.eof
            and not stream.unused_data and not stream.unconsumed_tail
            and raw == reference.getvalue(), "incomplete or noncanonical archive")
    return raw


def packed_cli(work, compiled, build, texts):
    binary = work / "cli" / compiled.name
    binary.parent.mkdir()
    shutil.copyfile(compiled, binary)
    (binary.parent / "build.json").write_bytes(native.encode(build))

    def verify():
        require(native.validate_receipt(binary.parent, build["platform"], build["source"]) == build,
                "changed native build")

    verify()
    payload = package.read(binary, build["sha256"])
    stem = f"watt-{build['version']}-{build['platform']}"
    path = work / (stem + ".tar.gz")
    package.cli_archive(path, binary.name, payload, texts, build)
    snapshot = package.read(path)
    identity = path.stat()
    expected = {binary.name: payload, **texts, "build.json": package.encode(build)}
    smoke = work / "smoke"
    smoke.mkdir()
    packed = smoke / binary.name
    raw = verified_tar(snapshot, stem, binary.name, expected)
    with tarfile.open(fileobj=io.BytesIO(raw), mode="r:") as archive:
        for member, (key, content) in zip(archive, expected.items(), strict=True):
            require(member.name == f"{stem}/{key}" and member.isfile()
                    and member.mode == (0o755 if key == binary.name else 0o644)
                    and member.size == len(content), "unexpected archive entry")
            actual = archive.extractfile(member).read()
            require(actual == content, "incorrect archive bytes")
            if key == binary.name:
                packed.write_bytes(actual)
    packed.chmod(0o755)
    native.check_architecture(packed, build["platform"])
    native.smoke(packed.resolve(), build["version"], smoke)
    package.read(packed, build["sha256"])
    package.read(path, ci.digest(snapshot))
    require(os.path.samestat(identity, path.stat()), "replaced archive")
    verify()
    return path.name, snapshot, {name: ci.digest(b) for name, b in expected.items()}


def bundle(name, archive, receipt):
    # A single upload without server-side repacking binds the digest GitHub
    # reports to exactly the bytes checked here, including both checksums.
    files = {name: archive, "receipt.json": ci.encode(receipt)}
    files["SHA256SUMS"] = "".join(
        f"{ci.digest(data)}  {key}\n" for key, data in sorted(files.items())
    ).encode()
    output = io.BytesIO()
    with zipfile.ZipFile(output, "w", compression=zipfile.ZIP_STORED) as z:
        for key, data in files.items():
            # No current date, platform defaults, extra fields or permissions
            # from the runner. Only the receipt contains run-specific data.
            info = zipfile.ZipInfo(key, (1980, 1, 1, 0, 0, 0))
            info.create_system = 3
            info.external_attr = 0o100644 << 16
            z.writestr(info, data, compress_type=zipfile.ZIP_STORED)
    with zipfile.ZipFile(output) as z:
        require(z.namelist() == list(files) and all(z.read(k) == v for k, v in files.items()),
                "invalid artifact payload")
    return output.getvalue()


def prepare(record, work, binary, build):
    name, archive, members = packed_cli(work, binary, build, licenses(build["version"]))
    record.update(archive=name, archive_sha256=ci.digest(archive), members_sha256=members,
                  binary=build, smoke="passed", packed_smoke="passed",
                  package_driver_sha256=native.digest(Path(__file__)),
                  packer_sha256=native.digest(SOURCE / "scripts/release/package_cli.py"))
    return archive


def finish(record, archive):
    require(record["status"] == "CASES_PASSED_AT_SHA"
            and record["archive_sha256"] == ci.digest(archive), "incomplete package")
    require(len(ci.encode(record)) <= 128 * 1024, "oversize run receipt")
    body = bundle(record["archive"], archive, record)
    require(len(body) <= LIMIT, "oversize CI artifact")
    require(record["retention"] == POLICY, "unexpected artifact visibility or retention")

    out = Path("verified")
    out.mkdir()
    path = out / filename(record["version"], record["run_id"], record["platform"], record["attempt"])
    with path.open("xb") as stream:
        stream.write(body)
    sha = ci.digest(body)
    package.read(path, sha)
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf8") as summary:
        print(f"\nVerified ZIP for {record['platform']} · {len(body)} bytes · retention 7 days", file=summary)
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf8") as result:
        print(f"sha256={sha}", file=result)
        print("retain=true", file=result)
