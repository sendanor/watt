"""Publish approved native tarballs and their launcher from the protected npm-production job only."""

import argparse
import base64
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
from urllib.parse import urlsplit

from npm_platforms import packages


REGISTRY = "https://registry.npmjs.org/"
PACKAGE = "@sendanor/watt"
BOOTSTRAP = "0.1.0"
OWNER_SHA = "958bde4745935f6a8e281190ede3ad3c9459b9df972c42d654e22b9f7a368081"
OWNER_SRI = ("sha512-8c7j/jqpWEuYrI4Q8tnuw/lzCRz00JCVTERn+hixqZ9dpYDHfdcn7K34cEVqo8J"
             "cOt/O1JI+WGJnppSuiuOvVQ==")
# Populate only after separate owner bootstrap and trusted-publisher review
# for each name. Values are (first stable version, public SHA-512 SRI).
NATIVE_BOOTSTRAPS = {}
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


def tarball_path(package, version):
    return f"{package}/-/{package.split('/')[1]}-{version}.tgz"


def present(version, data, package=PACKAGE):
    if package == PACKAGE:
        first, bootstrap = BOOTSTRAP, OWNER_SRI
    else:
        require(package in NATIVE_BOOTSTRAPS, "missing owner bootstrap pin")
        first, bootstrap = NATIVE_BOOTSTRAPS[package]
        require(version_key(first) <= version_key(version)
                and re.fullmatch(r"sha512-[A-Za-z0-9+/]{86}==", bootstrap),
                "invalid native bootstrap pin")
    metadata = json.loads(registry_get(package.replace("/", "%2f"), 8 << 20),
                          object_pairs_hook=unique)
    require(metadata["name"] == package, "wrong registry package")
    versions = metadata["versions"]
    original = versions.get(first, {})
    require(original.get("name") == package and original.get("version") == first
            and original.get("dist", {}).get("integrity") == bootstrap
            and original["dist"].get("tarball") == REGISTRY + tarball_path(package, first),
            "owner bootstrap absent or mismatched")
    if version not in versions:
        require(version_key(version) > max(map(version_key, versions)), "refuse downgrade")
        return False
    record = versions[version]
    path = tarball_path(package, version)
    sri = "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode()
    require(record["name"] == package and record["version"] == version
            and record["dist"]["integrity"] == sri and record["dist"]["tarball"] == REGISTRY + path,
            "registry version collision")
    require(registry_get(path, len(data)) == data, "registry bytes differ")
    return True


def check_registry(version, assets, complete=False):
    """Check all public identities before any write, even on an interrupted rerun."""
    expected = packages(version)
    require(version_key(version) > version_key(BOOTSTRAP) and set(assets) == set(expected)
            and set(NATIVE_BOOTSTRAPS) == set(expected) - {PACKAGE},
            "all six owner bootstraps must be reviewed")
    found = {name: present(version, assets[name], name) for name in expected}
    require(not (complete or found[PACKAGE]) or all(found.values()),
            "incomplete public package set")
    return found


def publish(version, dist, seal):
    version_key(version)
    require(all(os.environ.get(k) == v for k, v in CONTEXT.items()), "wrong workflow context")
    require(not any(k.upper().startswith("NPM_") or k.upper() in ("NODE_AUTH_TOKEN", "NODE_OPTIONS")
                    for k in os.environ), "unexpected npm credentials or configuration")
    endpoint = urlsplit(os.environ.get(OIDC[0], ""))
    require(endpoint.scheme == "https" and endpoint.netloc.endswith(".actions.githubusercontent.com")
            and endpoint.username is None and os.environ.get(OIDC[1]), "missing Actions OIDC")
    # Recheck the whole artifact, not just the launcher. Control also calls
    # present() for the manual bootstrap without granting it OIDC permissions.
    from control import VERSION, verify
    require(version == VERSION and version != BOOTSTRAP, "unapproved npm version")
    verify(dist, seal)
    paths = packages(version)
    sums = (dist / "SHA256SUMS").read_bytes()
    require(hashlib.sha256(sums).hexdigest() == seal, "changed distribution")
    expected = {name: digest for digest, name in
                (line.split("  ") for line in sums.decode().splitlines())}
    assets = {name: (dist / path).read_bytes() for name, path in paths.items()}
    for name, data in assets.items():
        require(hashlib.sha256(data).hexdigest() == expected[paths[name]], "changed npm tarball")
    found = check_registry(version, assets)
    for name in paths:
        if name != PACKAGE and not found[name]:
            publish_one(name, version, assets[name])
    # Some natives may have been published on an earlier run. Confirm every
    # one again before the launcher can refer users to this exact set.
    if not found[PACKAGE]:
        for name in paths:
            if name != PACKAGE:
                require(present(version, assets[name], name), "native unavailable")
        publish_one(PACKAGE, version, assets[PACKAGE])
    print(f"Verified {len(assets)} npm packages for {version} against {seal}")


def publish_one(name, version, data):
    if present(version, data, name):
        return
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
    require(present(version, data, name), "published version unconfirmed, check registry before rerun")
    print(f"Verified publication {name}@{version} {hashlib.sha256(data).hexdigest()}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(allow_abbrev=False)
    parser.add_argument("--version", required=True)
    parser.add_argument("--dist", type=Path, required=True)
    parser.add_argument("--seal", required=True)
    publish(**vars(parser.parse_args()))
