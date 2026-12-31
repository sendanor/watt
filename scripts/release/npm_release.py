"""Publish an approved tarball from the protected npm-production job only."""

import argparse
import base64
import hashlib
import http.client
import io
import json
import os
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile
from urllib.parse import urlsplit


REGISTRY = "https://registry.npmjs.org/"
PACKAGE = "@sendanor/watt"
BOOTSTRAP = "0.1.0"
OWNER_SHA = "958bde4745935f6a8e281190ede3ad3c9459b9df972c42d654e22b9f7a368081"
OWNER_SRI = ("sha512-8c7j/jqpWEuYrI4Q8tnuw/lzCRz00JCVTERn+hixqZ9dpYDHfdcn7K34cEVqo8J"
             "cOt/O1JI+WGJnppSuiuOvVQ==")
CONTEXT = {
    "GITHUB_ACTIONS": "true", "RUNNER_ENVIRONMENT": "github-hosted",
    "RUNNER_OS": "Linux", "RUNNER_ARCH": "X64",
    "GITHUB_SERVER_URL": "https://github.com", "GITHUB_REPOSITORY": "sendanor/watt",
    "GITHUB_EVENT_NAME": "workflow_dispatch", "GITHUB_REF": "refs/heads/main",
    "GITHUB_WORKFLOW_REF": "sendanor/watt/.github/workflows/release.yml@refs/heads/main",
}
OIDC = ("ACTIONS_ID_TOKEN_REQUEST_URL", "ACTIONS_ID_TOKEN_REQUEST_TOKEN")


def require(ok, message):
    if not ok:
        raise ValueError(message)


def version_key(version):
    part = r"(?:0|[1-9][0-9]{0,8})"
    require(re.fullmatch(rf"{part}\.{part}\.{part}", version), "expected stable version")
    return tuple(map(int, version.split(".")))


def unique(items):
    result = dict(items)
    require(len(items) == len(result), "duplicate JSON key")
    return result


def inspect(data, version, digest):
    require(hashlib.sha256(data).hexdigest() == digest, "tarball digest mismatch")
    if version == BOOTSTRAP:
        require(digest == OWNER_SHA, "only the reviewed owner tarball matches 0.1.0")
        return
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
        paths = {"package/" + name for name in (
            "package.json", "bin/watt", "native/watt", "README.md",
            "THIRD-PARTY-NOTICES.txt", "LICENSE")}
        for item in archive:
            require(item.isfile() and item.name in paths, "unexpected tar member")
            paths.remove(item.name)
        require(not paths, "incomplete tarball")
        manifest = json.loads(archive.extractfile("package/package.json").read(),
                              object_pairs_hook=unique)
        require(set(manifest) == set("name version description license os cpu libc bin "
                                     "files wattSource repository".split()), "unexpected package fields")
        expected = dict(name=PACKAGE, version=version, license="MIT", os=["linux"],
                        cpu=["x64"], libc=["glibc"], bin={"watt": "bin/watt"},
                        repository={"type": "git", "url": "git+https://github.com/sendanor/watt.git"})
        require(all(manifest[key] == value for key, value in expected.items()), "wrong package")
        native = archive.extractfile("package/native/watt").read()
        require(hashlib.sha256(native).hexdigest() == manifest["wattSource"]["nativeSha256"],
                "wrong native digest")


def registry_get(path, limit):
    # No redirect, credentials, proxy or configurable registry on the read path.
    connection = http.client.HTTPSConnection("registry.npmjs.org", timeout=30)
    try:
        connection.request("GET", "/" + path, headers={"Cache-Control": "no-cache"})
        response = connection.getresponse()
        require(response.status == 200, f"registry HTTP {response.status}, check owner bootstrap")
        data = response.read(limit + 1)
        require(len(data) <= limit, "oversized registry response")
        return data
    finally:
        connection.close()


def present(version, data):
    metadata = json.loads(registry_get("@sendanor%2fwatt", 8 << 20), object_pairs_hook=unique)
    require(metadata["name"] == PACKAGE, "wrong registry package")
    versions = metadata["versions"]
    require(versions.get(BOOTSTRAP, {}).get("dist", {}).get("integrity") == OWNER_SRI,
            "owner bootstrap absent or mismatched")
    if version not in versions:
        require(version_key(version) > max(map(version_key, versions)), "refuse downgrade")
        return False
    record = versions[version]
    path = f"{PACKAGE}/-/watt-{version}.tgz"
    sri = "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode()
    require(record["name"] == PACKAGE and record["version"] == version
            and record["dist"]["integrity"] == sri and record["dist"]["tarball"] == REGISTRY + path,
            "registry version collision")
    require(registry_get(path, len(data)) == data, "registry bytes differ")
    return True


def publish(version, tarball, sha256):
    version_key(version)
    require(all(os.environ.get(k) == v for k, v in CONTEXT.items()), "wrong workflow context")
    require(not any(k.upper().startswith("NPM_") or k.upper() in ("NODE_AUTH_TOKEN", "NODE_OPTIONS")
                    for k in os.environ), "unexpected npm credentials or configuration")
    endpoint = urlsplit(os.environ.get(OIDC[0], ""))
    require(endpoint.scheme == "https" and endpoint.netloc.endswith(".actions.githubusercontent.com")
            and endpoint.username is None and os.environ.get(OIDC[1]), "missing Actions OIDC")
    require(tarball.is_file() and not tarball.is_symlink(), "expected regular file")
    data = tarball.read_bytes()
    inspect(data, version, sha256)
    if present(version, data):
        print(f"Verified existing {PACKAGE}@{version} {sha256}")
        return
    require(version != BOOTSTRAP, "first publish requires owner")
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        (root / "release.tgz").write_bytes(data)
        # Discard all inherited npm configuration and never pass GitHub API credentials.
        env = dict(CONTEXT, HOME=directory, PATH=os.environ["PATH"], CI="true")
        for key in ("SHA", "RUN_ID", "RUN_ATTEMPT", "REPOSITORY_ID", "REPOSITORY_OWNER_ID"):
            env["GITHUB_" + key] = os.environ["GITHUB_" + key]
        for kind in ("user", "global"):
            config = root / kind
            config.touch()
            env["NPM_CONFIG_" + kind.upper() + "CONFIG"] = str(config)
        for command, pin in (("node", "v24.24.0"), ("npm", "11.21.3")):
            actual = subprocess.check_output([command, "--version"], env=env, cwd=root, text=True)
            require(actual.strip() == pin, "unexpected " + command)
        subprocess.run(["npm", "publish", "./release.tgz", "--ignore-scripts", "--provenance",
                        "--access=public", "--registry=" + REGISTRY, "--fetch-retries=0"],
                       cwd=root, env={**env, **{k: os.environ[k] for k in OIDC}},
                       stdin=subprocess.DEVNULL, check=True, timeout=180)
    require(present(version, data), "published version unconfirmed, check registry before rerun")
    print(f"Verified publication {PACKAGE}@{version} {sha256}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(allow_abbrev=False)
    parser.add_argument("--version", required=True)
    parser.add_argument("--tarball", type=Path, required=True)
    parser.add_argument("--sha256", required=True)
    publish(**vars(parser.parse_args()))
