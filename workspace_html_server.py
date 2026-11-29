#!/usr/bin/env python3
"""Read-only HTML navigator and static file server for /workspace."""

from __future__ import annotations

import argparse
import fnmatch
import html
import http.server
import os
import socketserver
import sys
import threading
import time
import urllib.parse
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Iterable

HTML_SUFFIXES = {".html", ".htm"}
IGNORE_FILE_NAME = ".viewerignore"
STATIC_SUFFIXES = {
    ".html", ".htm", ".css", ".js", ".mjs", ".json", ".txt", ".md",
    ".png", ".jpg", ".jpeg", ".gif", ".svg", ".webp", ".ico",
    ".woff", ".woff2", ".ttf", ".otf", ".map", ".csv",
}
# MIME types that are text and should be labeled UTF-8. Python's
# SimpleHTTPRequestHandler otherwise sends "text/html" with no charset,
# and browsers then fall back to Windows-1252 — which garbles UTF-8 CJK.
_CHARSET_EXPLICIT_TYPES = {
    "application/javascript",
    "application/json",
    "application/xml",
    "image/svg+xml",
}


@dataclass(frozen=True)
class HtmlEntry:
    rel_path: str
    size: int
    mtime: float

    @property
    def mtime_text(self) -> str:
        return datetime.fromtimestamp(self.mtime, timezone.utc).strftime("%Y-%m-%d %H:%M:%S UTC")

    @property
    def size_text(self) -> str:
        return _format_size(self.size)


def with_utf8_charset(content_type: str) -> str:
    """Append charset=utf-8 to text-like MIME types that lack one."""
    if not content_type:
        return content_type
    if "charset=" in content_type.lower():
        return content_type
    media_type = content_type.split(";", 1)[0].strip().lower()
    if media_type.startswith("text/") or media_type in _CHARSET_EXPLICIT_TYPES:
        return f"{content_type}; charset=utf-8"
    return content_type


def _format_size(size: int) -> str:
    value = float(size)
    for unit in ("B", "KB", "MB", "GB"):
        if value < 1024 or unit == "GB":
            if unit == "B":
                return f"{int(value)} {unit}"
            return f"{value:.1f} {unit}"
        value /= 1024
    return f"{size} B"


def load_ignore_patterns(root: Path) -> list[str]:
    path = root / IGNORE_FILE_NAME
    try:
        lines = path.read_text(encoding="utf-8").splitlines()
    except FileNotFoundError:
        return []
    patterns = []
    for line in lines:
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        patterns.append(stripped)
    return patterns


def read_ignore_text(root: Path) -> str:
    try:
        return (root / IGNORE_FILE_NAME).read_text(encoding="utf-8")
    except FileNotFoundError:
        return ""


def write_ignore_text(root: Path, text: str) -> None:
    (root / IGNORE_FILE_NAME).write_text(text.replace("\r\n", "\n"), encoding="utf-8")


def _matches_ignore_pattern(rel_path: str, pattern: str) -> bool:
    pattern = pattern.strip().lstrip("/")
    if not pattern:
        return False
    rel_path = rel_path.strip("/")
    if pattern.endswith("/"):
        prefix = pattern.rstrip("/") + "/"
        return rel_path.startswith(prefix)
    if "/" not in pattern:
        return any(fnmatch.fnmatch(part, pattern) for part in rel_path.split("/"))
    return fnmatch.fnmatch(rel_path, pattern) or fnmatch.fnmatch("/" + rel_path, pattern)


def is_ignored(rel_path: str, patterns: Iterable[str]) -> bool:
    return any(_matches_ignore_pattern(rel_path, pattern) for pattern in patterns)


def _is_hidden_or_cache(path: Path, root: Path, ignore_patterns: Iterable[str]) -> bool:
    try:
        rel_parts = path.relative_to(root).parts
    except ValueError:
        return True
    ignored = {".git", "__pycache__", ".pytest_cache", ".mypy_cache", "node_modules"}
    rel_path = "/".join(rel_parts)
    return any(part in ignored for part in rel_parts) or is_ignored(rel_path, ignore_patterns)


def scan_html_files(root: Path) -> list[HtmlEntry]:
    root = root.resolve()
    ignore_patterns = load_ignore_patterns(root)
    entries: list[HtmlEntry] = []
    for path in root.rglob("*"):
        if not path.is_file():
            continue
        if path.suffix.lower() not in HTML_SUFFIXES:
            continue
        if _is_hidden_or_cache(path, root, ignore_patterns):
            continue
        try:
            stat = path.stat()
            rel_path = path.relative_to(root).as_posix()
        except OSError:
            continue
        entries.append(HtmlEntry(rel_path=rel_path, size=stat.st_size, mtime=stat.st_mtime))
    entries.sort(key=lambda e: e.rel_path.lower())
    return entries


class HtmlIndex:
    def __init__(self, root: Path) -> None:
        self.root = root.resolve()
        self._lock = threading.Lock()
        self._entries: list[HtmlEntry] = []
        self._last_scan: float | None = None

    def scan(self) -> None:
        entries = scan_html_files(self.root)
        with self._lock:
            self._entries = entries
            self._last_scan = time.time()

    def snapshot(self) -> tuple[list[HtmlEntry], float | None]:
        with self._lock:
            return list(self._entries), self._last_scan


def start_scan_thread(index: HtmlIndex, interval: float, stop_event: threading.Event) -> threading.Thread:
    def loop() -> None:
        while not stop_event.wait(interval):
            index.scan()

    thread = threading.Thread(target=loop, name="html-scan", daemon=True)
    thread.start()
    return thread


def safe_resolve(root: Path, rel_path: str) -> Path | None:
    if rel_path.startswith("/"):
        rel_path = rel_path[1:]
    decoded = urllib.parse.unquote(rel_path)
    candidate = (root / decoded).resolve()
    try:
        candidate.relative_to(root.resolve())
    except ValueError:
        return None
    return candidate


def _last_scan_text(last_scan: float | None) -> str:
    if last_scan is None:
        return "never"
    return datetime.fromtimestamp(last_scan, timezone.utc).strftime("%Y-%m-%d %H:%M:%S UTC")


def render_index(entries: Iterable[HtmlEntry], *, root: Path, last_scan: float | None, host: str, port: int) -> bytes:
    entries_list = list(entries)
    ignore_text = read_ignore_text(root)
    rows = []
    for entry in entries_list:
        href = "/files/" + urllib.parse.quote(entry.rel_path)
        rows.append(
            "<tr>"
            f"<td><a href=\"{href}\">{html.escape(entry.rel_path)}</a></td>"
            f"<td>{html.escape(entry.mtime_text)}</td>"
            f"<td class=\"num\">{html.escape(entry.size_text)}</td>"
            "</tr>"
        )
    rows_html = "".join(rows) or '<tr><td colspan="3" class="muted">No HTML files found.</td></tr>'
    body = f"""<!doctype html>
<html><head>
<meta charset="utf-8"/>
<title>Workspace HTML Viewer</title>
<style>
 body {{ background:#0d1117; color:#c9d1d9; font-family:-apple-system,BlinkMacSystemFont,Segoe UI,sans-serif; margin:0; padding:24px; }}
 h1 {{ margin:0 0 4px; font-size:22px; }}
 .sub,.muted {{ color:#8b949e; font-size:13px; }}
 .panel {{ background:#161b22; border:1px solid #30363d; border-radius:8px; padding:16px; margin:18px 0; }}
 input,textarea {{ background:#0d1117; color:#c9d1d9; border:1px solid #30363d; border-radius:6px; padding:8px 10px; }}
 textarea {{ width:100%; min-height:160px; box-sizing:border-box; font-family:"SFMono-Regular",Menlo,Consolas,monospace; font-size:13px; }}
 button {{ background:#238636; color:white; border:0; border-radius:6px; padding:9px 14px; cursor:pointer; }}
table {{ border-collapse:collapse; width:100%; font-family:"SFMono-Regular",Menlo,Consolas,monospace; font-size:13px; }}
 th,td {{ padding:8px 10px; border-bottom:1px solid #21262d; text-align:left; }}
 th {{ color:#8b949e; text-transform:uppercase; font-size:11px; letter-spacing:1px; }}
 a {{ color:#58a6ff; text-decoration:none; }}
 a:hover {{ text-decoration:underline; }}
 .num {{ text-align:right; white-space:nowrap; }}
 .path {{ width:min(720px, 70vw); }}
</style>
<script>
function goPath() {{
  const raw = document.getElementById('manualPath').value.trim();
  if (!raw) return false;
  const normalized = raw.startsWith('/') ? raw.slice(1) : raw;
  window.location.href = '/files/' + normalized.split('/').map(encodeURIComponent).join('/');
  return false;
}}
function filterRows() {{
  const q = document.getElementById('filter').value.toLowerCase();
  for (const row of document.querySelectorAll('tbody tr')) {{
    row.style.display = row.innerText.toLowerCase().includes(q) ? '' : 'none';
  }}
}}
</script>
</head><body>
<h1>Workspace HTML Viewer</h1>
<div class="sub">root={html.escape(root.as_posix())} · listen={html.escape(host)}:{port} · files={len(entries_list)} · scanned={html.escape(_last_scan_text(last_scan))}</div>
<div class="panel">
  <form onsubmit="return goPath()">
    <input id="manualPath" class="path" placeholder="Manual path, e.g. AgentExecTunnel.ntfy/var/availability/reports/report-latest.html"/>
    <button type="submit">Open</button>
  </form>
</div>
<div class="panel">
  <input id="filter" class="path" oninput="filterRows()" placeholder="Filter HTML files..."/>
</div>
<table>
<thead><tr><th>HTML file</th><th>Modified</th><th class="num">Size</th></tr></thead>
<tbody>{rows_html}</tbody>
</table>
<div class="panel">
  <h2>Ignore rules</h2>
  <div class="sub">Edit {html.escape(IGNORE_FILE_NAME)} under {html.escape(root.as_posix())}. Supports comments, blank lines, globs, and directory rules ending in /.</div>
  <form method="post" action="/ignore">
    <textarea name="ignore">{html.escape(ignore_text)}</textarea>
    <div style="margin-top:10px"><button type="submit">Save & rescan</button></div>
  </form>
</div>
</body></html>
"""
    return body.encode("utf-8")


class WorkspaceHtmlHandler(http.server.SimpleHTTPRequestHandler):
    index: HtmlIndex
    root: Path
    host_label: str
    port_label: int

    def log_message(self, fmt: str, *args: object) -> None:
        sys.stderr.write("[workspace-html] " + fmt % args + "\n")

    def end_headers(self) -> None:
        # Keep served reports isolated even when a report contains active HTML.
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("X-Frame-Options", "DENY")
        self.send_header("Referrer-Policy", "no-referrer")
        self.send_header("Content-Security-Policy", "default-src 'self'; base-uri 'none'; frame-ancestors 'none'")
        super().end_headers()

    def guess_type(self, path: str) -> str:
        return with_utf8_charset(super().guess_type(path))

    def do_GET(self) -> None:  # noqa: N802
        parsed = urllib.parse.urlparse(self.path)
        if parsed.path == "/":
            entries, last_scan = self.index.snapshot()
            body = render_index(entries, root=self.root, last_scan=last_scan, host=self.host_label, port=self.port_label)
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        if parsed.path.startswith("/files/"):
            rel = parsed.path[len("/files/"):]
            file_path = safe_resolve(self.root, rel)
            if file_path is None or not file_path.is_file():
                self.send_error(404, "file not found")
                return
            if file_path.suffix.lower() not in STATIC_SUFFIXES:
                self.send_error(403, "file type not served")
                return
            self.path = "/" + file_path.relative_to(self.root).as_posix()
            return super().do_GET()
        self.send_error(404, "not found")

    def do_POST(self) -> None:  # noqa: N802
        parsed = urllib.parse.urlparse(self.path)
        if parsed.path != "/ignore":
            self.send_error(404, "not found")
            return
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            self.send_error(400, "invalid content length")
            return
        if length > 1_000_000:
            self.send_error(413, "ignore file too large")
            return
        raw = self.rfile.read(length).decode("utf-8", errors="replace")
        params = urllib.parse.parse_qs(raw, keep_blank_values=True)
        text = params.get("ignore", [""])[0]
        write_ignore_text(self.root, text)
        self.index.scan()
        self.send_response(303)
        self.send_header("Location", "/")
        self.end_headers()

    def translate_path(self, path: str) -> str:
        parsed = urllib.parse.urlparse(path)
        rel = parsed.path.lstrip("/")
        resolved = safe_resolve(self.root, rel)
        if resolved is None:
            return os.fspath(self.root / "__forbidden__")
        return os.fspath(resolved)


class ReusableThreadingTCPServer(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True


def build_handler(root: Path, index: HtmlIndex, host: str, port: int):
    class Handler(WorkspaceHtmlHandler):
        pass

    Handler.root = root.resolve()
    Handler.index = index
    Handler.host_label = host
    Handler.port_label = port
    return Handler


def serve(root: Path, host: str, port: int, scan_interval: float) -> None:
    root = root.resolve()
    index = HtmlIndex(root)
    print(f"[workspace-html] scanning {root} ...", flush=True)
    index.scan()
    stop_event = threading.Event()
    start_scan_thread(index, scan_interval, stop_event)
    handler = build_handler(root, index, host, port)
    with ReusableThreadingTCPServer((host, port), handler) as httpd:
        print(f"[workspace-html] serving http://{host}:{port}/ root={root} scan_interval={scan_interval}s", flush=True)
        try:
            httpd.serve_forever()
        except KeyboardInterrupt:
            print("[workspace-html] stopped", flush=True)
        finally:
            stop_event.set()


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Serve a searchable HTML index for a workspace directory.")
    parser.add_argument("--root", default="/workspace", help="directory to expose read-only")
    parser.add_argument("--host", default="127.0.0.1", help="bind host (use 0.0.0.0 only behind a trusted network boundary)")
    parser.add_argument("--port", type=int, default=8001, help="bind port")
    parser.add_argument("--scan-interval", type=float, default=60.0, help="seconds between background rescans")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    serve(Path(args.root), args.host, args.port, args.scan_interval)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
