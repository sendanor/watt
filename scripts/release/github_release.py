"""Publish an already verified WATT distribution against an existing protected tag."""

import argparse
import base64
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import sys

from npm_platforms import packages
from npm_release import BOOTSTRAP, check_registry, unique

REPO = "sendanor/watt"
ROOT = "/repos/" + REPO
BOT = "github-actions[bot]"
API = "api.github.com"
UPLOAD = "uploads.github.com"
REGISTRY = "registry.npmjs.org"


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def request(host, path, method="GET", body=None):
    """Fixed hosts only. Never follow redirects, forward a token to npm or retry writes."""
    headers = {"User-Agent": "watt-release", "Accept": "application/json"}
    if host == REGISTRY:
        require(method == "GET" and body is None, "invalid registry request")
    else:
        require(host in (API, UPLOAD) and path.startswith(ROOT), "unexpected destination")
        token = os.environ.get("GH_TOKEN")
        require(token, "missing GH_TOKEN")
        headers.update({"Authorization": "Bearer " + token,
                        "X-GitHub-Api-Version": "2022-11-28",
                        "Accept": "application/vnd.github+json"})
    if isinstance(body, dict):
        headers["Content-Type"] = "application/json"
        body = json.dumps(body).encode()
    elif body is not None:
        headers["Content-Type"] = "application/octet-stream"
    conn = http.client.HTTPSConnection(host, timeout=120)
    try:
        conn.request(method, path, body=body, headers=headers)
        response = conn.getresponse()
        require(response.status == (201 if method == "POST" else 200),
                f"{method} {host}{path} returned HTTP {response.status}")
        data = response.read(16 * 1024 * 1024 + 1)
        require(len(data) <= 16 * 1024 * 1024, "oversized API response")
        return json.loads(data, object_pairs_hook=unique)
    finally:
        conn.close()


def verify_ref(tag, commit):
    repo = request(API, ROOT)
    require(repo["id"] == 1503826702 and repo["full_name"] == REPO
            and repo["private"] is False, "wrong repository")
    ref = request(API, ROOT + "/git/ref/tags/" + tag)
    require(ref["ref"] == "refs/tags/" + tag and ref["object"]["type"] == "commit"
            and ref["object"]["sha"] == commit, "expected exact lightweight tag")


def find_release(tag):
    # The by-tag endpoint cannot find drafts. Scan the entire visible inventory.
    matches = []
    for page in range(1, 101):
        rows = request(API, ROOT + f"/releases?per_page=100&page={page}")
        require(isinstance(rows, list) and len(rows) <= 100, "bad release inventory")
        matches.extend(row["id"] for row in rows if row["tag_name"] == tag)
        require(len(matches) <= 1, "ambiguous release")
        if len(rows) < 100:
            if not matches:
                return None
            require(type(matches[0]) is int and matches[0] > 0, "bad release ID")
            return matches[0]
    raise ValueError("incomplete release inventory")


def read_assets(dist, version):
    # Manifest validation is a separate required workflow step. Enforce the
    # upload boundary again here, including hidden files and linked entries.
    package = f"sendanor-watt-{version}.tgz"
    names = {"SHA256SUMS", "MANIFEST.json", *packages(version).values()}
    names.update(f"watt-{version}-{system}-{cpu}.tar.gz"
                 for system in ("linux", "macos", "windows") for cpu in ("x64", "arm64"))
    require(not dist.is_symlink() and {p.name for p in dist.iterdir()} == names,
            "unexpected distribution contents")
    assets = {}
    for name in sorted(names):
        path = dist / name
        require(not path.is_symlink() and path.is_file() and path.stat().st_nlink == 1,
                "linked or non-file asset")
        data = path.read_bytes()
        require(data, "empty asset")
        assets[name] = data
    return assets, package


def verify_asset(row, assets):
    name = row["name"]
    require(name in assets and row["state"] == "uploaded"
            and row["uploader"]["login"] == BOT and row.get("label") in (None, "")
            and row["size"] == len(assets[name])
            and row["digest"] == "sha256:" + hashlib.sha256(assets[name]).hexdigest(),
            "unexpected asset or server digest")


def verify_release(row, rid, metadata, assets):
    require(type(rid) is int and rid > 0 and row["id"] == rid
            and row["author"]["login"] == BOT
            and all(row[k] == v for k, v in metadata.items())
            and row["prerelease"] is False, "release identity changed")
    require(type(row["draft"]) is bool and
            ((row["published_at"] is None) if row["draft"] else bool(row["published_at"])),
            "inconsistent publication state")
    rows = row["assets"]
    require(len(rows) == len(assets) and {a["name"] for a in rows} == set(assets),
            "partial or unexpected assets")
    for item in rows:
        verify_asset(item, assets)
    return row["draft"]


def publish(action, version, commit, dist):
    require(action in ("draft", "finalize"), "invalid phase")
    require(re.fullmatch(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", version),
            "expected stable version")
    require(re.fullmatch("[0-9a-f]{64}", commit), "expected full SHA-256 commit")
    assets, package = read_assets(dist, version)
    npm_assets = {k: assets[v] for k, v in packages(version).items()}
    tag = "v" + version
    metadata = dict(tag_name=tag, name="WATT CLI " + version,
                    prerelease=False, body=(
                        f"WATT CLI {version} from `{commit}`. The CLI uses the MIT license. "
                        "See the bundled third-party notices for dependency terms. "
                        "GitHub's automatic source archives also contain 105 files under "
                        "`studio/` governed by FSL-1.1-MIT."))
    verify_ref(tag, commit)
    if version != BOOTSTRAP and action == "draft":
        check_registry(version, npm_assets)
    rid = find_release(tag)
    if rid is None:
        require(action == "draft", "no release to finalize")
        verify_ref(tag, commit)
        row = request(API, ROOT + "/releases", "POST", dict(metadata, draft=True))
        rid = row["id"]
        require(verify_release(row, rid, metadata, {}), "expected new empty draft")
        for name, data in assets.items():
            path = ROOT + f"/releases/{rid}/assets?name={name}"
            uploaded = request(UPLOAD, path, "POST", data)
            verify_asset(uploaded, {name: data})

    path = ROOT + f"/releases/{rid}"

    def inspect():
        require(find_release(tag) == rid, "release ID changed")
        draft = verify_release(request(API, path), rid, metadata, assets)
        verify_ref(tag, commit)
        return draft

    draft = inspect()
    if action == "finalize":
        if version == BOOTSTRAP:
            registry = request(REGISTRY, "/@sendanor%2fwatt")
            require(registry["name"] == "@sendanor/watt", "wrong registry package")
            npm = registry["versions"][version]
            digest = base64.b64encode(hashlib.sha512(assets[package]).digest()).decode()
            require(npm["name"] == "@sendanor/watt" and npm["version"] == version
                    and npm["dist"]["integrity"] == "sha512-" + digest
                    and npm["dist"]["tarball"] == f"https://{REGISTRY}/@sendanor/watt/-/watt-{version}.tgz",
                    "public npm package does not match")
        else:
            check_registry(version, npm_assets, complete=True)
        if draft:
            # Release edits and Git refs are not atomic. The protected environment,
            # tag rules and single writer remain necessary throughout this call.
            require(inspect(), "draft changed before publication")
            row = request(API, path, "PATCH", {"draft": False})
            require(not verify_release(row, rid, metadata, assets), "still a draft")
            require(not inspect(), "publication not confirmed")
    return rid


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("draft", "finalize"))
    parser.add_argument("--version", required=True)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--dist", required=True, type=Path)
    try:
        rid = publish(**vars(parser.parse_args()))
    except (OSError, ValueError, TypeError, KeyError, http.client.HTTPException):
        # Do not log request headers, response bodies or server-provided text.
        sys.exit("Release stopped. Inspect the protected tag, release and registry before retrying.")
    print(f"Verified GitHub release {rid}")


if __name__ == "__main__":
    main()
