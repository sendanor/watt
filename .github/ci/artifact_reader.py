"""Read WATT rules, Actions metadata and one-hop artifact downloads over HTTPS."""

from contextlib import closing
from http.client import HTTPSConnection
import json
import math
import re
import time


_API = "api.github.com"
_BASE = "/repos/sendanor/watt/actions/"
_RULES = "/repos/sendanor/watt/rulesets"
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


def _json(raw):
    return json.loads(raw.decode("utf-8"), object_pairs_hook=_object,
                      parse_float=_finite, parse_constant=_finite)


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
            _check("Link" not in reply.headers)
            return _body(reply, limit)


def _rules_data(reply, number):
    _check("Link" not in reply.headers)
    data = _json(_body(reply, _METADATA_LIMIT))
    if number is None:
        _check(isinstance(data, list) and len(data) < 100)
    else:
        _check(isinstance(data, dict))
    return data


def _delay(status, headers, backoff):
    """Return a safe wait in seconds, or stop without retrying."""
    if status not in (403, 429, 500, 502, 503, 504):
        return None

    def seconds(name):
        values = headers.get_all(name, [])
        if not values:
            return None
        _check(len(values) == 1 and re.fullmatch("[0-9]{1,12}", values[0]))
        return int(values[0])

    retry = seconds("Retry-After")
    remaining = seconds("X-RateLimit-Remaining")
    if remaining == 0:
        reset = seconds("X-RateLimit-Reset")
        _check(reset is not None and reset > 0)
        # A primary limit requires waiting until *after* the UTC reset.
        return max(backoff, retry or 0, reset - int(time.time()) + 1)
    if retry is not None:
        return max(backoff, retry)
    if status == 403:
        return None  # An ordinary denial is not evidence of throttling.
    return 60 if status == 429 else backoff


class RulesUnavailable(ValueError):
    """Only a locally generated diagnostic may cross the API boundary."""


class Reader:
    """Keep the supplied job token on the fixed repository API origin."""

    def __init__(self, token):
        if not isinstance(token, str) or not re.fullmatch(r"[a-zA-Z0-9._~+/-]+=*", token):
            raise ValueError("Expected an Actions token")
        self._headers = {"Authorization": "Bearer " + token,
                         "Accept": "application/vnd.github+json",
                         "X-GitHub-Api-Version": "2026-03-10",
                         "Cache-Control": "no-cache"}
        # Shared by the list, all details and both reads during promotion.
        self._retries = 0
        self._wait = 0

    def rulesets(self, number=None):
        """Only these two GET shapes may carry the job token to the rules API."""
        status = None
        try:
            _check(number is None or (type(number) is int and 0 < number < 2**63))
            target = _RULES + ("?includes_parents=false&per_page=100" if number is None else f"/{number}")
            while True:
                status = None
                try:
                    with closing(HTTPSConnection(_API, timeout=15)) as connection:
                        connection.request("GET", target, headers={"User-Agent": "watt-ci", **self._headers})
                        with connection.getresponse() as reply:
                            _check(type(reply.status) is int and 100 <= reply.status <= 599)
                            status = reply.status
                            if status == 200:
                                return _rules_data(reply, number)
                            delay = _delay(status, reply.headers, 2**self._retries)
                except (TimeoutError, ConnectionError):
                    delay = 2**self._retries
                if delay is None or self._retries >= 2 or self._wait + delay > 65:
                    break
                self._wait += delay
                self._retries += 1
                time.sleep(delay)
        except Exception:
            # Never include exceptions, headers, URLs or response text in a job log.
            pass
        reason = f"HTTP {status}" if status is not None else "transport or input"
        raise RulesUnavailable(f"Cannot verify repository rules ({reason})")

    def get(self, path):
        try:
            _check(re.fullmatch(r"[a-zA-Z0-9_-][a-zA-Z0-9_.-]*(?:/[a-zA-Z0-9_-][a-zA-Z0-9_.-]*)*"
                                r"(?:\?[a-zA-Z0-9_.=&%+-]+)?", path))
            raw = _request(_API, _BASE + path, self._headers, 200, _METADATA_LIMIT)
            value = _json(raw)
            _check(isinstance(value, dict))
            return value
        except Exception:
            # Transport and decoder exceptions can contain private request data.
            pass
        raise ValueError("Cannot read Actions metadata")

    def capacity_check(self, number):
        """Only read the job's own GitHub check and its complete annotation list."""
        try:
            _check(type(number) is int and 0 < number < 2**63)
            path = f"/repos/sendanor/watt/check-runs/{number}"
            return tuple(_json(_request(_API, path + suffix, self._headers, 200, _METADATA_LIMIT))
                         for suffix in ("", "/annotations?per_page=100"))
        except Exception:
            pass
        raise ValueError("Cannot read capacity evidence")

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


class PublicReader(Reader):
    """Local read-only diagnosis. Never a fallback for an authenticated request."""

    def __init__(self):
        self._headers = {"Accept": "application/vnd.github+json",
                         "X-GitHub-Api-Version": "2026-03-10", "Cache-Control": "no-cache"}
        self._retries = self._wait = 0
