"""Offline tests of the read-only Actions transport."""

from email.message import Message
from io import BytesIO
import unittest
from unittest.mock import Mock, call, patch

import artifact_reader as reader


HOST = "results123.blob.core.windows.net"
TARGET = "/artifacts/cli.zip?sig=private%2Fvalue&sp=r"
URL = "https://" + HOST + TARGET
TOKEN = "fixture-token"
API = "/repos/sendanor/watt/actions/"


class Reply(BytesIO):
    def __init__(self, status, body=b"", *headers):
        super().__init__(body)
        self.status = status
        self.headers = Message()
        for key, value in headers:
            self.headers[key] = value
        self.read = Mock(wraps=self.read)


class Transport(unittest.TestCase):
    def setUp(self):
        self.connect = self.enterContext(patch.object(reader, "HTTPSConnection"))
        self.reader = reader.Reader(TOKEN)

    def serve(self, *replies):
        self.connect.reset_mock()
        streams = [Mock() for _ in replies]
        for stream, reply in zip(streams, replies):
            stream.getresponse.return_value = reply
        self.connect.side_effect = streams
        return streams

    def denied(self, action, *args):
        with self.assertRaises(ValueError) as error:
            action(*args)
        self.assertIn(str(error.exception), ("Cannot read Actions metadata",
                                             "Cannot download Actions artifact"))
        self.assertIsNone(error.exception.__context__)

    def test_api_paths_and_headers(self):
        for path in ("workflows/tag-test.yml/runs?event=push&head_sha=" + "a"*64 + "&per_page=100",
                     "runs/123/attempts/1/jobs?per_page=100", "runs/123/artifacts?per_page=100"):
            reply = Reply(200, b'{"value":1.5}', ("Transfer-Encoding", "chunked"))
            stream, = self.serve(reply)
            self.assertEqual(self.reader.get(path), {"value": 1.5})
            self.connect.assert_called_once_with("api.github.com", timeout=30)
            self.assertEqual(stream.request.call_args.args, ("GET", API + path))
            self.assertEqual(stream.request.call_args.kwargs["headers"]["Authorization"], "Bearer " + TOKEN)
            self.assertTrue(reply.closed)
            stream.close.assert_called_once()

    def test_invalid_requests_never_connect(self):
        for bad in (None, "", "x\r\nX-Header: y", "invalid value"):
            with self.assertRaises(ValueError):
                reader.Reader(bad)
        for path in ("", "/runs/1", "../runs", "runs/../a", "runs/%2e%2e",
                     "https://example.invalid/", "//other", "x#y", "x\ny", "a\\b"):
            self.denied(self.reader.get, path)
        for args in ((True, 1), (0, 1), ("1", 1), (1, True), (1, 0), (1, 64*1024*1024 + 1)):
            self.denied(self.reader.download, *args)
        self.connect.assert_not_called()

    def test_json_is_bounded_and_unambiguous(self):
        for raw in (b'{"id":1,"id":2}', b'{"items":[{"x":0,"\\u0078":0}]}',
                    b'{"n":NaN}', b'{"n":Infinity}', b'{"n":1e309}', b'{"x":"\xff"}',
                    b'[]', b'{}{}', b''):
            self.serve(Reply(200, raw))
            self.denied(self.reader.get, "runs/123")
        with patch.object(reader, "_METADATA_LIMIT", 2):
            oversized = Reply(200, b'{} ')
            self.serve(oversized)
            self.denied(self.reader.get, "runs/123")
            oversized.read.assert_called_once_with(3)

    def test_metadata_does_not_redirect(self):
        for status in (301, 302, 307, 401, 403, 404, 429, 500):
            self.serve(Reply(status, b"private", ("Location", URL)))
            self.denied(self.reader.get, "runs/123")
            self.assertEqual(self.connect.call_count, 1)

    def test_download_uses_a_fresh_anonymous_request(self):
        redirect = Reply(302, b"", ("Location", URL), ("Set-Cookie", "secret=1"))
        blob = Reply(200, b"PK\x00\xff", ("Content-Length", "4"))
        api, storage = self.serve(redirect, blob)
        self.assertEqual(self.reader.download(13, 4), b"PK\x00\xff")
        self.assertEqual(self.connect.call_args_list, [call("api.github.com", timeout=30),
                                                       call(HOST, timeout=30)])
        self.assertEqual(api.request.call_args.args, ("GET", API + "artifacts/13/zip"))
        self.assertEqual(api.request.call_args.kwargs["headers"]["Authorization"], "Bearer " + TOKEN)
        storage.request.assert_called_once_with("GET", TARGET, headers={"User-Agent": "watt-ci"})
        redirect.read.assert_not_called()
        for stream in (api, storage):
            stream.close.assert_called_once()

    def test_only_one_location_from_api_302(self):
        for status in (200, 301, 303, 307, 308, 410):
            self.serve(Reply(status, b"x", ("Location", URL)))
            self.denied(self.reader.download, 13, 1)
            self.assertEqual(self.connect.call_count, 1)
        for headers in ((), (("Location", URL), ("Location", URL))):
            self.serve(Reply(302, b"", *headers))
            self.denied(self.reader.download, 13, 1)
            self.assertEqual(self.connect.call_count, 1)

    def test_invalid_blob_locations(self):
        for location in ("http://" + HOST + TARGET, "//" + HOST + TARGET,
                         "https://blob.core.windows.net/a", "https://api.github.com/a",
                         "https://user@" + HOST + TARGET, "https://" + HOST + ":443/a",
                         "https://x." + HOST + TARGET, "https://" + HOST + ".invalid/a",
                         "https://" + HOST + "@other/a", "https://" + HOST + "//other",
                         "https://" + HOST, URL + "#fragment", URL + "\n", URL + "\\",
                         URL + "a"*8192):
            self.serve(Reply(302, b"", ("Location", location)))
            self.denied(self.reader.download, 13, 1)
            self.assertEqual(self.connect.call_count, 1)

    def test_blob_status_and_size(self):
        for blob in (Reply(302, b"", ("Location", URL)), Reply(206, b"data"),
                     Reply(200, b"dat"), Reply(200, b"data!"),
                     Reply(200, b"data", ("Content-Length", "3")),
                     Reply(200, b"data", ("Content-Length", "4"), ("Content-Length", "4")),
                     Reply(200, b"data", ("Transfer-Encoding", "chunked"), ("Content-Length", "4")),
                     Reply(200, b"data", ("Content-Encoding", "gzip"))):
            self.serve(Reply(302, b"", ("Location", URL)), blob)
            self.denied(self.reader.download, 13, 4)
            self.assertEqual(self.connect.call_count, 2)
        too_large = Reply(200, b"", ("Content-Length", "67108865"))
        self.serve(Reply(302, b"", ("Location", URL)), too_large)
        self.denied(self.reader.download, 13, 64*1024*1024)
        too_large.read.assert_not_called()

    def test_transport_failures_are_private(self):
        api, blob = self.serve(Reply(302, b"", ("Location", URL)), None)
        blob.getresponse.side_effect = OSError(URL)
        self.denied(self.reader.download, 13, 10)
        api.close.assert_called_once()
        blob.close.assert_called_once()
        self.connect.side_effect = OSError(TOKEN)
        self.denied(self.reader.get, "runs/123")


if __name__ == "__main__":
    unittest.main()
