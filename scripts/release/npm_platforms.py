"""Pack exact-version native dependencies and a data-only npm dependency graph."""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile

from platform_build import PLATFORMS, check_architecture, executable, require

TEMPLATES = Path(__file__).resolve().with_name("templates")
PACKAGE = "@sendanor/watt"
SYSTEMS = {"linux": "linux", "macos": "darwin", "windows": "win32"}
NAMES = {key: f"{PACKAGE}-{SYSTEMS[system]}-{cpu}" for key in PLATFORMS
         for system, cpu in [key.split("-")]}
NOTICES = "THIRD-PARTY-NOTICES.txt"
PINS = {
    "LICENSE": "5ea938adabab6687b506b877c8ad4f398a25e861bbcfcb5822b823382d5775a5",
    NOTICES: "a33d33239ce0a5a76ea85c955b6ca5fe8875295dc895d9fc2902d5ca25048a9f",
}


def packages(version):
    """Publication order. The original owner package stays a single artifact."""
    part = r"(?:0|[1-9][0-9]{0,8})"
    require(re.fullmatch(rf"{part}\.{part}\.{part}", version), "expected stable version")
    require(tuple(map(int, version.split("."))) >= (0, 1, 0), "unsupported release")
    names = [] if version == "0.1.0" else list(NAMES.values())
    return {name: name[1:].replace("/", "-") + f"-{version}.tgz" for name in names + [PACKAGE]}


def digest(data):
    return hashlib.sha256(data).hexdigest()


def encode(value):
    return (json.dumps(value, sort_keys=True, indent=2) + "\n").encode()


def layout(version, source, hashes):
    """Derive every manifest and launcher from the reviewed build receipts."""
    files = packages(version)
    require(version != "0.1.0", "never rebuild the owner bootstrap")
    require(set(hashes) == set(NAMES) and all(re.fullmatch("[0-9a-f]{64}", s)
            for s in [source, *hashes.values()]), "expected six native SHA-256 receipts")
    origin = "https://github.com/sendanor/watt"
    common = dict(version=version, license="MIT",
                  repository={"type": "git", "url": "git+" + origin + ".git"})
    base = dict(repository=origin, commit=source)
    readme = (TEMPLATES / "npm-readme.md").read_bytes()
    receipts = {}
    for platform, name in NAMES.items():
        system, cpu = platform.split("-")
        path = "native/" + executable(platform)
        manifest = dict(common, name=name, description=f"WATT CLI native executable for {platform}",
                        os=[SYSTEMS[system]], cpu=[cpu], files=[path, *PINS, "README.md"],
                        wattSource=dict(base, target=PLATFORMS[platform][1], nativeSha256=hashes[platform]))
        if system == "linux":
            manifest["libc"] = ["glibc"]
        data = encode(manifest)
        receipts[name] = dict(manifest=digest(data), binary=hashes[platform])
        yield files[name], platform, {"package.json": data, "README.md": readme}, path
    meta = encode(dict(common, name=PACKAGE, description="WATT compiler and WebAssembly test runner",
                       files=["bin/watt.cjs", *PINS, "README.md"], engines={"node": ">=20"},
                       bin={"watt": "bin/watt.cjs"}, wattSource=base,
                       optionalDependencies={name: version for name in receipts},
                       wattNative={name: value["binary"] for name, value in receipts.items()}))
    pins = dict(version=version, manifest=digest(meta), native=receipts)
    template = (TEMPLATES / "launcher.cjs").read_bytes()
    require(template.count(b"__WATT_RECEIPTS__") == 1, "missing launcher pins")
    launcher = template.replace(b"__WATT_RECEIPTS__", encode(pins).strip())
    yield files[PACKAGE], None, {"package.json": meta, "README.md": readme,
                                 "bin/watt.cjs": launcher}, "bin/watt.cjs"


def linux_abi(data, platform):
    """Check the ELF64 interpreter and actual GNU symbol version requirements."""
    loader = (b"/lib64/ld-linux-x86-64.so.2\0" if platform == "linux-x64"
              else b"/lib/ld-linux-aarch64.so.1\0")

    def block(blob, start, size):
        require(start + size <= len(blob), "truncated ELF")
        return blob[start:start + size]

    def word(blob, offset, size=4):
        return int.from_bytes(block(blob, offset, size), "little")

    def rows(header, count, stride, size):
        require(word(data, stride, 2) == size, "wrong ELF entry size")
        start = word(data, header, 8)
        return [block(data, start + i * size, size) for i in range(word(data, count, 2))]

    require(data.startswith(b"\x7fELF\x02\x01"), "expected little-endian ELF64")
    programs = rows(32, 56, 54, 56)
    require([block(data, word(row, 8, 8), word(row, 32, 8)) for row in programs
             if word(row, 0) == 3] == [loader], "unexpected GNU ELF interpreter")
    sections = rows(40, 60, 58, 64)
    needs = [row for row in sections if word(row, 4) == 0x6ffffffe]
    require(len(needs) == 1, "expected GNU version requirements")
    row = needs[0]
    link = word(row, 40)
    require(link < len(sections) and word(sections[link], 4) == 3, "missing ELF string table")
    strings = block(data, word(sections[link], 24, 8), word(sections[link], 32, 8))
    versions = block(data, word(row, 24, 8), word(row, 32, 8))
    # Walk Elf64_Verneed and its linked Vernaux records. Unreferenced text
    # (including messages in the CLI itself) must not affect the minimum ABI.
    offset = 0
    glibc = False
    needs_count = word(row, 44)
    require(0 < needs_count <= len(versions) // 32, "invalid ELF version requirement count")
    for group in range(needs_count):
        # Both the declared counts and the link chain must agree. Otherwise
        # stopping at either one alone could hide a later GLIBC requirement.
        count = word(versions, offset + 2, 2)
        first = word(versions, offset + 8)
        next_group = word(versions, offset + 12)
        require(word(versions, offset, 2) == 1 and count > 0 and first >= 16,
                "invalid ELF version requirement")
        require(next_group == 0 if group + 1 == needs_count else next_group >= 32,
                "ELF version requirement count mismatch")
        limit = offset + next_group if next_group else len(versions)
        aux = offset + first
        for index in range(count):
            require(aux + 16 <= limit, "overlapping ELF version records")
            start = word(versions, aux + 8)
            end = strings.find(b"\0", start)
            require(end > start, "invalid ELF version string")
            name = strings[start:end]
            if name.startswith(b"GLIBC_"):
                require(re.fullmatch(rb"GLIBC_[0-9]+\.[0-9]+(?:\.[0-9]+)?", name)
                        and tuple(map(int, name[6:].split(b"."))) <= (2, 39, 0),
                        "unsupported glibc symbol version")
                glibc = True
            step = word(versions, aux + 12)
            require(step == 0 if index + 1 == count else step >= 16,
                    "ELF version auxiliary count mismatch")
            aux += step
        require(aux + 16 == limit, "unexpected trailing version records")
        offset = limit
    require(glibc, "no glibc symbol requirements")


def verify_packages(stage, version, source, hashes):
    """Read tar members as data only. Reconstruct the expected bytes independently."""
    for filename, platform, entries, program in layout(version, source, hashes):
        expected = dict(PINS, **{key: digest(value) for key, value in entries.items()})
        if platform:
            expected[program] = hashes[platform]
        file = stage / filename
        require(file.is_file() and not file.is_symlink() and file.stat().st_nlink == 1,
                "linked or missing npm package")
        with tarfile.open(file, "r:gz") as archive:
            for member in archive:
                path = member.name.removeprefix("package/")
                require(member.name.startswith("package/") and path in expected and member.isfile()
                        and member.mode == (0o755 if path == program else 0o644)
                        and 0 < member.size <= 64 << 20, "unexpected npm entry")
                data = archive.extractfile(member).read()
                require(digest(data) == expected.pop(path), "wrong npm content")
                if platform and platform.startswith("linux-") and path == program:
                    linux_abi(data, platform)
            require(not expected, "incomplete npm package")


def pack_packages(stage, version, source, binaries, texts):
    """Use a private assembly stage. The caller promotes it only after verification."""
    require(set(texts) == set(PINS) and all(digest(texts[k]) == v for k, v in PINS.items()),
            "unexpected license texts")
    hashes = {p: digest(data) for p, data in binaries.items()}
    for filename, platform, entries, program in layout(version, source, hashes):
        if platform:
            entries[program] = binaries[platform]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "pkg"
            for name, data in {**texts, **entries}.items():
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(data)
                path.chmod(0o755 if name == program else 0o644)
            if platform:
                check_architecture(root / program, platform)
                if platform.startswith("linux-"):
                    linux_abi(entries[program], platform)
            subprocess.run(["npm", "pack", "--offline", "--ignore-scripts", "--silent"],
                           cwd=root, env={"PATH": os.environ["PATH"], "HOME": tmp},
                           stdout=subprocess.DEVNULL, check=True, timeout=60)
            with (stage / filename).open("xb") as target:
                target.write((root / filename).read_bytes())
    verify_packages(stage, version, source, hashes)
