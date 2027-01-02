"""Read the tested CLI and its run receipt as data only, on the promotion host."""

import io
import json
import re
import struct
import zlib

import ci
import package_cli
import tag_package as package
import tag_test
import windows_native
from ci import SOURCE, native, require


def sha(value):
    require(re.fullmatch("[0-9a-f]{64}", value) and value != "0"*64, "invalid SHA-256")
    return value


def positive(value):
    require(type(value) is int and value > 0, "expected a positive integer")
    return value


def fields(actual, expected):
    # Compare canonical encodings. In particular True must not equal 1.
    require(ci.encode(actual) == ci.encode(expected), "different receipt fields")


def stored(body, offset, name, maximum):
    # Read only fixed-layout, bounded, uncompressed members. Recreate the
    # entire envelope below to check CRCs, directory, padding and checksums.
    header = struct.Struct("<4s5H3I2H")
    magic, _, flags, method, _, _, _, size, raw, n, extra = header.unpack_from(body, offset)
    start = offset + header.size
    require(magic == b"PK\x03\x04" and not (flags or method or extra)
            and 0 < size == raw <= maximum and body[start:start+n] == name.encode()
            and start+n+size <= len(body), "unexpected ZIP entry")
    return body[start+n:start+n+size], start+n+size


def contents(body, name):
    require(0 < len(body) <= package.LIMIT, "invalid artifact size")
    archive, offset = stored(body, 0, name, package.LIMIT)
    raw, _ = stored(body, offset, "receipt.json", 128 * 1024)
    receipt = json.loads(raw.decode("utf8"))
    require(isinstance(receipt, dict) and raw == ci.encode(receipt)
            and body == package.bundle(name, archive, receipt), "noncanonical package envelope")
    return archive, receipt


class Executable:
    """Supply only an in-memory stream to the native header checker."""

    def __init__(self, data):
        self.data = data

    def open(self, mode):
        require(mode == "rb", "expected a read-only image")
        return io.BytesIO(self.data)


def cli_bytes(archive, name, build):
    # Decode just the first file by its fixed tar header. No member of the
    # input supplies a path on disk. Check every byte against the known layout.
    stream = zlib.decompressobj(wbits=31)
    raw = stream.decompress(archive, package.LIMIT + 1)
    require(stream.eof and len(raw) <= package.LIMIT and not stream.unused_data
            and not stream.unconsumed_tail and re.fullmatch(rb"[0-7]{11}\0", raw[124:136]),
            "invalid CLI archive")
    n = int(raw[124:135], 8)
    require(64 <= n <= len(raw)-512, "invalid CLI size")
    binary = raw[512:512+n]
    require(ci.digest(binary) == build["sha256"], "wrong CLI digest")
    native.check_architecture(Executable(binary), build["platform"])
    expected = {native.executable(build["platform"]): binary,
                **package.licenses(build["version"]), "build.json": package_cli.encode(build)}
    package.verified_tar(archive, name.removesuffix(".tar.gz"), native.executable(build["platform"]), expected)
    return {path: ci.digest(data) for path, data in expected.items()}


def command(row):
    return dict(start_utc_ns=positive(row["start_utc_ns"]), elapsed_ns=positive(row["elapsed_ns"]),
                status=0, stdout_sha256=sha(row["stdout_sha256"]), stderr_sha256=sha(row["stderr_sha256"]))


def suites(rows, inventory, key, *, full):
    expected = {}
    for suite, (count, names) in inventory.items():
        row = rows[suite]
        suffix = re.escape(".exe" if key.startswith("windows-") else "")
        require(re.fullmatch(rf"{suite}-[0-9a-f]{{16}}{suffix}", row["harness"]), "wrong harness")
        expected[suite] = dict(**command(row), harness=row["harness"], harness_sha256=sha(row["harness_sha256"]),
                               passed=count, names_sha256=names, filtered=0 if full else positive(row["filtered"]))
        if not full and suite == "watt":
            expected[suite]["proof_report_sha256"] = windows_native.PROOF_REPORT
    fields(rows, expected)
    return expected


def verify(body, key, run, snapshot, rulesets, *, capacity=None, window=None, archives=None):
    require(type(run["run_attempt"]) is int and
            ((run["run_attempt"] == 1 and capacity is None) or
             (run["run_attempt"] == 2 and capacity and window)), "missing or unexpected retry history")
    attempt = str(package.job_attempt(run, key))
    source, actor = run["head_sha"], run["actor"]
    data = native.metadata(key, source)
    name = f"watt-{data['version']}-{key}.tar.gz"
    archive, row = contents(body, name)
    cli = sha(row["cli_sha256"])
    binary = dict(data, sha256=cli)
    ref = f"refs/tags/v{data['version']}"
    system, arch = key.split("-")
    rustc = row["rustc"]
    require(isinstance(rustc, list) and all(isinstance(s, str) for s in rustc)
            and [s for s in rustc if s.startswith("host:")] == ["host: " + data["target"]]
            and [s for s in rustc if s.startswith("release:")] == ["release: " + native.RUST],
            "different Rust platform or release")
    full, selected = windows_native.tag_plan(system)
    extra = {suite: (len(names), ci.digest(("\n".join(sorted(names)) + "\n").encode()))
             for suite, names in selected.items()}
    machine = {}
    if system == "windows":
        machine["machine"] = windows_native.MACHINES[key]
    before = positive(row["before"]["utc_ns"])
    after = positive(row["after"]["utc_ns"])
    # Each invocation is sequential. UTC snapshots bracket the monotonic
    # durations, including the final smoke check and packaging work.
    require(0 < after - before <= 90 * 60 * 10**9, "invalid native job interval")
    if window:
        # REST step timestamps have whole-second resolution, unlike the job receipt.
        from check_develop import instant
        require(instant(window["started_at"]) * 10**9 <= before
                and after < (instant(window["completed_at"]) + 1) * 10**9,
                "receipt outside its successful native step")
    commands = [row["build"]]
    for group, inventory in (("suites", full), ("additional", extra)):
        require(isinstance(row[group], dict) and set(row[group]) == set(inventory), "incomplete test inventory")
        commands.extend(row[group][name] for name in inventory)
    end = before
    for cmd in commands:
        start = positive(cmd["start_utc_ns"])
        require(end <= start, "invalid observation or command order")
        end = start + positive(cmd["elapsed_ns"])
    require(end + positive(row["smoke_ns"]) <= after, "commands outside native job interval")
    drivers = {field: native.digest(SOURCE / path) for field, path in {
        "workflow_sha256": ci.WORKFLOW,
        "package_driver_sha256": ".github/ci/tag_package.py",
        "tag_driver_sha256": ".github/ci/tag_test.py",
        "guard_sha256": ".github/ci/develop.py",
        "ci_sha256": ".github/ci/ci.py",
        "driver_sha256": ".github/ci/windows_native.py",
        "smoke_driver_sha256": "scripts/release/platform_build.py",
        "packer_sha256": "scripts/release/package_cli.py",
        "rust_pin_sha256": "rust-toolchain.toml",
    }.items()}
    expected = dict(
        **snapshot, **drivers, **machine, repository=ci.REPO, repository_id=ci.REPO_ID,
        source=source, workflow_sha=source, ref=ref, event="push", kind=package.KIND,
        workflow=f"{ci.REPO}/{ci.WORKFLOW}@{ref}", creator=actor["login"], creator_id=actor["id"],
        retention=package.POLICY, rulesets=rulesets, status="CASES_PASSED_AT_SHA",
        run_id=str(run["id"]), run=run["html_url"]+"/attempts/"+attempt, attempt=attempt,
        # The original job's ZIP digest binds its ancestry check. Snapshot tips
        # may differ across jobs and must never select a build or promotion.
        ancestry=dict(ref=tag_test.DEVELOP_SNAPSHOT, tip=sha(row["ancestry"]["tip"]), ancestor=source),
        before=dict(tag=source, utc_ns=before),
        after=dict(tag=source, utc_ns=after),
        platform=key, image=data["runner"], os={"linux": "Linux", "macos": "macOS", "windows": "Windows"}[system],
        arch=arch.upper(), profile="release", locked=True, lock_sha256=data["lock_sha256"],
        python=ci.PYTHON, rustc=rustc, target=data["target"], version=data["version"],
        node=dict(version=ci.NODE, arch=arch, platform={"linux": "linux", "macos": "darwin", "windows": "win32"}[system]),
        build=dict(platform=key, **command(row["build"])), binary=binary, cli_sha256=cli,
        suites=suites(row["suites"], full, key, full=True),
        additional=suites(row["additional"], extra, key, full=False),
        smoke="passed", packed_smoke="passed", smoke_ns=positive(row["smoke_ns"]),
        archive=name, archive_sha256=ci.digest(archive), members_sha256=cli_bytes(archive, name, binary))
    if attempt == "2":
        expected["capacity"] = capacity
    fields(row, expected)
    if archives is not None:
        require(window and name not in archives, "missing job window or duplicate package")
        archives[name] = archive
    return dict(archive=name, archive_sha256=expected["archive_sha256"], cli_sha256=cli,
                receipt_sha256=ci.digest(ci.encode(row)),
                tests=sum(r["passed"] for group in (row["suites"], row["additional"]) for r in group.values()))
