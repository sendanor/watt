"""Publish original CLI bytes only after two independent reads of the same tag run."""

from contextlib import closing
from http.client import HTTPSConnection
import os
from pathlib import Path
import platform
import re
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import artifact_reader
import ci
import promote
from ci import native, require
from verify_package import positive, sha

ROOT = f"/repos/{ci.REPO}/releases"
PAGE = "?per_page=100"
NUMBER = r"/[1-9][0-9]*"
ASSET = r"(?:SHA256SUMS|watt-0\.1\.[1-9][0-9]*-(?:linux|macos|windows)-(?:arm64|x64)\.tar\.gz)"


class Publisher(artifact_reader.Reader):
    def request(self, method, path, body=None):
        """Fixed HTTPS routes only. Never follow URLs from release metadata or retry a mutation."""
        host, status = "api.github.com", 200
        headers = {"User-Agent": "watt-ci", **self._headers}
        require(path.startswith(ROOT), "wrong release repository")
        route = path[len(ROOT):]
        if method == "GET":
            require(body is None and (route == PAGE or re.fullmatch(NUMBER, route)
                    or re.fullmatch(NUMBER + r"/assets\?per_page=100", route)), "unexpected release read")
        else:
            require(type(body) is bytes and body, "missing release bytes")
            if method == "POST" and re.fullmatch(NUMBER + r"/assets\?name=" + ASSET, route):
                host, status = "uploads.github.com", 201
                headers["Content-Type"] = "application/octet-stream"
            else:
                if method == "POST" and route == "":
                    fields = artifact_reader._json(body)
                    require(set(fields) == {"draft", "tag_name", "target_commitish", "name", "body", "prerelease"}
                            and fields["draft"] is True and fields["prerelease"] is False
                            and re.fullmatch(r"v0\.1\.[1-9][0-9]*", fields["tag_name"])
                            and sha(fields["target_commitish"]), "unexpected draft")
                else:
                    require(method == "PATCH" and re.fullmatch(NUMBER, route)
                            and body == ci.encode({"draft": False}), "unexpected release mutation")
                status = 201 if method == "POST" else 200
                headers["Content-Type"] = "application/json"
        with closing(HTTPSConnection(host, timeout=30)) as conn:
            conn.request(method, path, body=body, headers=headers)
            with conn.getresponse() as reply:
                require(reply.status == status and "Link" not in reply.headers, "incomplete release response")
                return artifact_reader._json(artifact_reader._body(reply, 4 * 1024 * 1024))


def prepare(record, archives):
    """Describe the verified inputs. Do not copy the temporary Actions ZIPs or receipts."""
    tag = record["ref"].removeprefix("refs/tags/")
    version = record["version"]
    checked = record["checked"]
    require(tag == f"v{version}" and set(checked) == set(native.PLATFORMS) and len(archives) == 6,
            "incomplete release")
    for key, result in checked.items():
        name = f"watt-{version}-{key}.tar.gz"
        require(result["archive"] == name and ci.digest(archives[name]) == result["archive_sha256"],
                "different archive")
    sums = "".join(f"{ci.digest(data)}  {name}\n" for name, data in sorted(archives.items()))
    run = record["original"]
    attempts = ("all six jobs on attempt 1" if run["attempt"] == 1 else
                "five jobs on attempt 1 and macOS ARM64 on attempt 2 after an unassigned runner")
    counts = ", ".join(f"{key} {checked[key]['tests']}" for key in sorted(checked))
    notes = (
        f"Native WATT CLI {tag} from commit {record['source']}.\n\n"
        f"[Hosted build and tests]({run['url']}) · {attempts}. "
        f"Passed cases by platform — {counts}. Direct and packaged CLI smoke checks passed on all six.\n\n"
        "Download the archive for your platform and verify it against SHA256SUMS. "
        "These are the tested CLI archives with the MIT license and third-party notices. "
        "GitHub generates the source archives separately. The Studio sources have their own FSL-1.1-MIT license.\n\n"
        f"Promotion evidence SHA-256 {promote.binding(record)}"
    )
    return (dict(tag_name=tag, target_commitish=record["source"], name=f"WATT {tag}",
                 body=notes, prerelease=False), {**archives, "SHA256SUMS": sums.encode("ascii")})


def bot(user):
    require(user["type"] == "Bot" and user["login"] == "github-actions[bot]"
            and positive(user["id"]) == 41898282, "unexpected release author")


def asset(row, files):
    name = row["name"]
    bot(row["uploader"])
    require(name in files and row["state"] == "uploaded" and row["label"] in ("", None)
            and positive(row["size"]) == len(files[name])
            and row["digest"] == "sha256:" + ci.digest(files[name]), "different release asset")
    return name, positive(row["id"])


def assets(rows, files):
    require(type(rows) is list and len(rows) == len(files), "partial release")
    ids = dict(asset(row, files) for row in rows)
    require(set(ids) == set(files) and len(set(ids.values())) == len(files), "ambiguous release assets")
    return ids


def release(row, meta, draft):
    bot(row["author"])
    require(row["draft"] is draft and row["prerelease"] is False
            and all(row[k] == v for k, v in meta.items()), "conflicting release or draft")
    return positive(row["id"])


def existing(api, tag):
    # The public by-tag endpoint cannot rule out an unfinished draft.
    rows = api.request("GET", ROOT + PAGE)
    require(type(rows) is list and len(rows) < 100, "incomplete releases list")
    matches = [r for r in rows if r["tag_name"].casefold() == tag.casefold()]
    require(len(matches) <= 1, "ambiguous release")
    return matches[0] if matches else None


def inspect(api, meta, number, draft, files, ids):
    path = f"{ROOT}/{number}"
    row = existing(api, meta["tag_name"])
    require(row is not None and release(row, meta, draft) == number
            and assets(row["assets"], files) == ids, "missing or different release")
    detail = api.request("GET", path)
    require(release(detail, meta, draft) == number and assets(detail["assets"], files) == ids
            and assets(api.request("GET", path + "/assets" + PAGE), files) == ids, "asset set changed")


def publish(api, record, archives):
    meta, files = prepare(record, archives)
    prior = existing(api, meta["tag_name"])
    if prior is not None:
        # Never adopt even a complete draft. Only an identical public result is a no-op.
        number = release(prior, meta, False)
        ids = assets(prior["assets"], files)
        outcome = "ALREADY_PUBLISHED"
    else:
        promote.recheck(record, api)
        draft = api.request("POST", ROOT, ci.encode(dict(meta, draft=True)))
        number = release(draft, meta, True)
        require(draft["assets"] == [], "nonempty new draft")
        path = f"{ROOT}/{number}"
        ids = {}
        for name, data in sorted(files.items()):
            promote.observe(record)
            row = api.request("POST", path + "/assets?name=" + name, data)
            actual, uid = asset(row, files)
            require(actual == name and uid not in ids.values(), "unexpected upload")
            ids[name] = uid
        promote.recheck(record, api)
        inspect(api, meta, number, True, files, ids)
        promote.observe(record)
        final = api.request("PATCH", path, ci.encode({"draft": False}))
        require(release(final, meta, False) == number and assets(final["assets"], files) == ids,
                "unexpected publication response")
        outcome = "PUBLISHED"
    inspect(api, meta, number, False, files, ids)
    promote.recheck(record, api)
    return dict(status=outcome, release_id=number, source=record["source"], tag=meta["tag_name"],
                run=record["original"]["id"], evidence=promote.binding(record),
                assets={n: dict(id=ids[n], size=len(b), sha256=ci.digest(b)) for n, b in files.items()})


def main():
    api = Publisher(os.environ.pop("RELEASE_WRITER"))
    expected = sha(os.environ["EXPECTED_EVIDENCE"])
    require(os.environ["GITHUB_JOB"] == "publish" and len(sys.argv) == 1
            and platform.python_version() == ci.PYTHON, "wrong publication job")
    native.check_host("linux-x64", "ubuntu-24.04")
    record = promote.admit(os.environ, artifact_reader._json(Path(os.environ["GITHUB_EVENT_PATH"]).read_bytes()))
    archives = promote.verify(record, api)
    require(promote.binding(record) == expected, "different evidence from read-only review")
    result = publish(api, record, archives)
    print(ci.encode(result).decode())


if __name__ == "__main__":
    try:
        main()
    except Exception:
        # A lost response may follow a committed write. Never reveal request data or try again.
        sys.exit("HOLD: inspect GitHub release state and evidence before any further action.")
