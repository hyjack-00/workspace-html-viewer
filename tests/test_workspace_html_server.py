from __future__ import annotations

import http.client
import urllib.parse
import tempfile
import threading
import unittest
from pathlib import Path

import workspace_html_server as server


class CharsetTests(unittest.TestCase):
    def test_adds_utf8_to_text_types(self) -> None:
        self.assertEqual(server.with_utf8_charset("text/html"), "text/html; charset=utf-8")
        self.assertEqual(server.with_utf8_charset("text/css"), "text/css; charset=utf-8")
        self.assertEqual(server.with_utf8_charset("text/plain"), "text/plain; charset=utf-8")
        self.assertEqual(server.with_utf8_charset("application/json"), "application/json; charset=utf-8")
        self.assertEqual(server.with_utf8_charset("image/svg+xml"), "image/svg+xml; charset=utf-8")

    def test_leaves_binary_and_existing_charset_alone(self) -> None:
        self.assertEqual(server.with_utf8_charset("image/png"), "image/png")
        self.assertEqual(server.with_utf8_charset("font/woff2"), "font/woff2")
        self.assertEqual(
            server.with_utf8_charset("text/html; charset=utf-8"),
            "text/html; charset=utf-8",
        )
        self.assertEqual(server.with_utf8_charset(""), "")


class ScanTests(unittest.TestCase):
    def test_scan_finds_nested_html_only(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "a.html").write_text("a", encoding="utf-8")
            (root / "docs").mkdir()
            (root / "docs" / "b.htm").write_text("b", encoding="utf-8")
            (root / "docs" / "c.txt").write_text("c", encoding="utf-8")
            (root / ".git").mkdir()
            (root / ".git" / "hidden.html").write_text("hidden", encoding="utf-8")

            entries = server.scan_html_files(root)

        self.assertEqual([e.rel_path for e in entries], ["a.html", "docs/b.htm"])
        self.assertEqual(entries[0].size, 1)

    def test_viewerignore_filters_globs_and_directories(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / ".viewerignore").write_text("# comment\nskip/\n*.tmp.html\nreports/private*.html\n", encoding="utf-8")
            (root / "keep.html").write_text("keep", encoding="utf-8")
            (root / "drop.tmp.html").write_text("drop", encoding="utf-8")
            (root / "skip").mkdir()
            (root / "skip" / "hidden.html").write_text("hidden", encoding="utf-8")
            (root / "reports").mkdir()
            (root / "reports" / "private-a.html").write_text("private", encoding="utf-8")
            (root / "reports" / "public.html").write_text("public", encoding="utf-8")

            entries = server.scan_html_files(root)

        self.assertEqual([e.rel_path for e in entries], ["keep.html", "reports/public.html"])

    def test_safe_resolve_blocks_path_escape(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            self.assertIsNone(server.safe_resolve(root, "../etc/passwd"))
            self.assertEqual(server.safe_resolve(root, "a.html"), root / "a.html")


class HttpTests(unittest.TestCase):
    def test_index_and_file_routes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            (root / "report.html").write_text("<title>精度报告</title><h1>report</h1>", encoding="utf-8")
            (root / "style.css").write_text("body{}", encoding="utf-8")
            (root / "icon.png").write_bytes(b"\x89PNG\r\n\x1a\n")
            (root / "secret.bin").write_bytes(b"secret")

            index = server.HtmlIndex(root)
            index.scan()
            handler = server.build_handler(root, index, "127.0.0.1", 0)
            httpd = server.ReusableThreadingTCPServer(("127.0.0.1", 0), handler)
            thread = threading.Thread(target=httpd.serve_forever, daemon=True)
            thread.start()
            try:
                port = httpd.server_address[1]
                conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
                conn.request("GET", "/")
                resp = conn.getresponse()
                body = resp.read().decode("utf-8")
                self.assertEqual(resp.status, 200)
                self.assertIn("report.html", body)

                conn.request("GET", "/files/report.html")
                resp = conn.getresponse()
                self.assertEqual(resp.status, 200)
                self.assertEqual(resp.getheader("Content-type"), "text/html; charset=utf-8")
                body = resp.read()
                self.assertIn("report", body.decode("utf-8"))
                self.assertIn("精度报告", body.decode("utf-8"))

                conn.request("GET", "/files/style.css")
                resp = conn.getresponse()
                self.assertEqual(resp.status, 200)
                self.assertEqual(resp.getheader("Content-type"), "text/css; charset=utf-8")
                resp.read()

                conn.request("GET", "/files/icon.png")
                resp = conn.getresponse()
                self.assertEqual(resp.status, 200)
                self.assertEqual(resp.getheader("Content-type"), "image/png")
                resp.read()

                conn.request("GET", "/files/secret.bin")
                resp = conn.getresponse()
                self.assertEqual(resp.status, 403)
                resp.read()

                conn.request("GET", "/files/../report.html")
                resp = conn.getresponse()
                self.assertIn(resp.status, (403, 404))
                resp.read()

                form = urllib.parse.urlencode({"ignore": "report.html\n"})
                conn.request(
                    "POST",
                    "/ignore",
                    body=form,
                    headers={"Content-Type": "application/x-www-form-urlencoded"},
                )
                resp = conn.getresponse()
                self.assertEqual(resp.status, 303)
                resp.read()
                self.assertEqual((root / ".viewerignore").read_text(encoding="utf-8"), "report.html\n")
                entries, _ = index.snapshot()
                self.assertEqual([e.rel_path for e in entries], [])
                conn.close()
            finally:
                httpd.shutdown()
                httpd.server_close()

    def test_server_enables_fast_rebind(self) -> None:
        self.assertTrue(server.ReusableThreadingTCPServer.allow_reuse_address)
        self.assertTrue(server.ReusableThreadingTCPServer.daemon_threads)


if __name__ == "__main__":
    unittest.main()
