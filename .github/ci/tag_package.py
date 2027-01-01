"""Build a test artifact for one independently authorized native tag."""

import io
import os
from pathlib import Path
import re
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

WORKFLOW = ".github/workflows/package-tags.yml"
MAIN = "refs/heads/main"
REMOTE = "https://github.com/sendanor/watt.git"


def admit_tag():
    env = os.environ
    ref = env["GITHUB_REF"]
    match = re.fullmatch(r"refs/tags/v(0\.1\.(?:0|[1-9][0-9]*))", ref)
    require(match and match[1] != "0.1.0", "invalid or reserved tag")
    job, event = ci.admit(WORKFLOW, ref, "tag")
    require(env["GITHUB_REF_NAME"] == f"v{match[1]}" and env["GITHUB_REF_PROTECTED"] == "true"
            and event["created"] is True
            and event["before"] == "0" * 64, "expected a new protected tag")
    actor, uid = env["GITHUB_ACTOR"], env["GITHUB_ACTOR_ID"]
    sender = event["sender"]
    require(sender["type"] == "User" and sender["login"] == actor
            and type(sender["id"]) is int and str(sender["id"]) == uid
            and re.fullmatch("[1-9][0-9]*", uid)
            and re.fullmatch("[a-zA-Z0-9-]+", actor), "unexpected tag creator")
    source = job["workflow_sha"]
    require(env["CI_APPROVAL"] == f"{ref}@{source}:{uid}:{actor}", "missing exact owner approval")
    data = native.metadata(env["CI_PLATFORM"], source)
    require(data["version"] == match[1], "tag and Cargo version mismatch")
    crate = tomllib.loads(package.read(SOURCE / "Cargo.toml").decode("utf-8"))["package"]
    require(crate.get("license") == "MIT" and "license-file" not in crate,
            "expected the reviewed MIT package declaration")
    job.update(creator=actor, creator_id=uid, source_ref=MAIN)
    return job, data


def check_refs(job):
    # --refs returns the tag object itself. It must equal the actual HEAD
    # commit, so even an annotated tag peeling to that commit is rejected.
    ref = job["ref"]
    lines = native.run("git", "ls-remote", "--refs", "--exit-code", REMOTE, MAIN, ref)[0].splitlines()
    expected = [job["workflow_sha"] + "\t" + name for name in (MAIN, ref)]
    require(sorted(lines) == sorted(expected), "main or lightweight tag changed")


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
    stream = zlib.decompressobj(wbits=31)
    try:
        raw = stream.decompress(snapshot, len(reference.getbuffer()) + 1)
    except zlib.error as exc:
        raise ValueError("invalid gzip stream") from exc
    require(snapshot[:8] == b"\x1f\x8b\x08" + bytes(5) and stream.eof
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
            z.writestr(key, data)
    with zipfile.ZipFile(output) as z:
        require(z.namelist() == list(files) and all(z.read(k) == v for k, v in files.items()),
                "invalid artifact payload")
    return output.getvalue()


def main():
    job, data = admit_tag()
    check_refs(job)
    texts = package.licenses(data["version"])
    with ci.tested_cli(job, WORKFLOW, data) as (work, binary, manifest):
        name, archive, files = packed_cli(work, binary, manifest["build"], texts)
        receipt = dict(kind="watt-tag-package-v1", **manifest, smoke="passed", archive=name,
                       archive_sha256=ci.digest(archive), members_sha256=files,
                       tag_driver_sha256=native.digest(SOURCE / ".github/ci/tag_package.py"),
                       packer_sha256=native.digest(SOURCE / "scripts/release/package_cli.py"))

    body = bundle(name, archive, receipt)
    check_refs(job)
    out = Path("verified")
    out.mkdir()
    path = out / (f"watt-ci-v{data['version']}-{job['run_id']}-{job['attempt']}-{data['platform']}.zip")
    with path.open("xb") as stream:
        stream.write(body)
    sha = ci.digest(body)
    package.read(path, sha)
    ci.report(receipt)
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf8") as result:
        print(f"sha256={sha}", file=result)


if __name__ == "__main__":
    main()
