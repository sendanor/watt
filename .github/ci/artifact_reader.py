"""Read WATT Actions metadata and one-hop artifact downloads over HTTPS."""

from contextlib import closing
from http.client import HTTPSConnection
import json
import math
import re


_API = "api.github.com"
_BASE = "/repos/sendanor/watt/actions/"
_METADATA_LIMIT = 4 * 1024 * 1024
_ARTIFACT_LIMIT = 64 * 1024 * 1024


def _check(condition):
    if not condition:
        raise ValueError("Invalid Actions response")


def _object(pairs):
    result = {}
    for key, value in pairs:
        _check(key not in result)
        result[key] = value
    return result


def _finite(text):
    value = float(text)
    _check(math.isfinite(value))
    return value


def _body(reply, limit):
    lengths = reply.headers.get_all("Content-Length", [])
    transfers = reply.headers.get_all("Transfer-Encoding", [])
    encodings = reply.headers.get_all("Content-Encoding", [])
    _check(not encodings or [s.lower() for s in encodings] == ["identity"])
    _check(not transfers or (not lengths and [s.lower() for s in transfers] == ["chunked"]))
    if lengths:
        _check(len(lengths) == 1 and re.fullmatch("[0-9]+", lengths[0]))
        _check(int(lengths[0]) <= limit)
    data = reply.read(limit + 1)
    _check(len(data) <= limit and (not lengths or len(data) == int(lengths[0])))
    return data


def _request(host, target, headers, status, limit):
    # A direct connection has no automatic redirects, proxy lookup or cookie jar.
    with closing(HTTPSConnection(host, timeout=30)) as connection:
        connection.request("GET", target, headers={"User-Agent": "watt-ci", **headers})
        with connection.getresponse() as reply:
            _check(reply.status == status)
            if status == 302:
                locations = reply.headers.get_all("Location", [])
                _check(len(locations) == 1)
                return locations[0]
            return _body(reply, limit)


class Reader:
    """Keep the supplied job token on the fixed repository API origin."""

    def __init__(self, token):
        if not isinstance(token, str) or not re.fullmatch(r"[a-zA-Z0-9._~+/-]+=*", token):
            raise ValueError("Expected an Actions token")
        self._headers = {"Authorization": "Bearer " + token,
                         "Accept": "application/vnd.github+json",
                         "X-GitHub-Api-Version": "2026-03-10",
                         "Cache-Control": "no-cache"}

    def get(self, path):
        try:
            _check(re.fullmatch(r"[a-zA-Z0-9_-][a-zA-Z0-9_.-]*(?:/[a-zA-Z0-9_-][a-zA-Z0-9_.-]*)*"
                                r"(?:\?[a-zA-Z0-9_.=&%+-]+)?", path))
            raw = _request(_API, _BASE + path, self._headers, 200, _METADATA_LIMIT)
            value = json.loads(raw.decode("utf-8"), object_pairs_hook=_object,
                               parse_float=_finite, parse_constant=_finite)
            _check(isinstance(value, dict))
            return value
        except Exception:
            # Transport and decoder exceptions can contain private request data.
            pass
        raise ValueError("Cannot read Actions metadata")

    def download(self, id, size):
        try:
            _check(type(id) is int and id > 0 and type(size) is int and 0 < size <= _ARTIFACT_LIMIT)
            location = _request(_API, f"{_BASE}artifacts/{id}/zip", self._headers, 302, 0)
            # Match the raw Location before any URL normalization. Only the API
            # can supply this one-use Azure Blob URL. Its query is confidential.
            _check(len(location) <= 8192 and re.fullmatch(r"[!-~]+", location))
            match = re.fullmatch(r"https://([a-z0-9]{3,24}\.blob\.core\.windows\.net)"
                                 r"(/[^/?#\\][^#\\]*)", location)
            _check(match)
            data = _request(match[1], match[2], {}, 200, size)
            _check(len(data) == size)
            return data
        except Exception:
            # Raise outside the handler to discard even the original exception context.
            pass
        raise ValueError("Cannot download Actions artifact")
