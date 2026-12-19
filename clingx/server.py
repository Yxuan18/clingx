"""本地文件服务器：网页搜索 + 下载 + 打包 zip。默认带随机访问令牌。"""

from __future__ import annotations

import hmac
import json
import mimetypes
import os
import re
import secrets
import shutil
import subprocess
import tempfile
import urllib.parse
import zipfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from . import __version__
from .search import IndexMissing, search

MAX_ZIP_ENTRIES = 2000
MAX_ZIP_BYTES = 4 * 1024 * 1024 * 1024

PAGE = """<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>clingx 文件服务器</title>
<style>
  :root { color-scheme: light dark; }
  body { font: 15px/1.5 -apple-system, "PingFang SC", system-ui, sans-serif; margin: 0; padding: 16px; }
  h1 { font-size: 18px; margin: 0 0 12px; }
  form { display: flex; gap: 8px; margin-bottom: 12px; }
  input[type=search] { flex: 1; font-size: 16px; padding: 8px 10px; border: 1px solid #8884; border-radius: 8px; background: transparent; color: inherit; }
  button { font-size: 15px; padding: 8px 14px; border-radius: 8px; border: 1px solid #8884; background: #8881; color: inherit; cursor: pointer; }
  button:hover { background: #8882; }
  .meta { color: #888; font-size: 13px; margin-bottom: 8px; }
  table { width: 100%; border-collapse: collapse; }
  td { padding: 6px 4px; border-bottom: 1px solid #8882; vertical-align: top; }
  td.name { font-weight: 600; white-space: nowrap; }
  td.path { color: #888; font-size: 13px; word-break: break-all; }
  td.size { white-space: nowrap; color: #888; font-size: 13px; text-align: right; }
  a { color: #0a7cff; text-decoration: none; }
  a:hover { text-decoration: underline; }
  .dir { opacity: .7; }
  #zip { margin: 12px 0; }
</style>
</head>
<body>
<h1>clingx 文件服务器</h1>
<form id="form">
  <input id="q" type="search" placeholder="搜索文件名，[内容] 搜索文本，.pdf 限定扩展名" autofocus autocomplete="off">
  <button type="submit">搜索</button>
</form>
<div class="meta" id="meta">输入查询后回车</div>
<div id="zip"><button id="zipbtn" type="button" disabled>打包下载选中项</button></div>
<table id="results"></table>
<script>
const TOKEN = __TOKEN_JS__;
const form = document.getElementById('form');
const q = document.getElementById('q');
const meta = document.getElementById('meta');
const results = document.getElementById('results');
const zipbtn = document.getElementById('zipbtn');
let lastResults = [];

function fmtSize(n) {
  if (!n) return '';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let i = 0, v = n;
  while (v >= 1024 && i < units.length - 1) { v /= 1024; i++; }
  return v.toFixed(i ? 1 : 0) + ' ' + units[i];
}
function esc(s) {
  return String(s).replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
}
function updateZip() {
  const checked = results.querySelectorAll('input[type=checkbox]:checked').length;
  zipbtn.disabled = checked === 0;
  zipbtn.textContent = checked ? '打包下载选中项（' + checked + '）' : '打包下载选中项';
}
async function runSearch(term) {
  meta.textContent = '搜索中…';
  results.innerHTML = '';
  try {
    const res = await fetch('/api/search?q=' + encodeURIComponent(term) + '&n=200&token=' + encodeURIComponent(TOKEN));
    const data = await res.json();
    if (!res.ok) { meta.textContent = '出错：' + (data.error || res.status); return; }
    lastResults = data.results;
    meta.textContent = '找到 ' + data.count + ' 项，用时 ' + data.elapsedMs + ' 毫秒';
    const rows = data.results.map((r, i) => {
      const name = r.is_dir ? '<span class="dir">' + esc(r.name) + '/</span>'
        : '<a href="/download?path=' + encodeURIComponent(r.path) + '&token=' + encodeURIComponent(TOKEN) + '">' + esc(r.name) + '</a>';
      const box = r.is_dir ? '' : '<input type="checkbox" data-i="' + i + '">';
      return '<tr><td>' + box + '</td><td class="name">' + name + '</td><td class="size">' + fmtSize(r.size) + '</td><td class="path">' + esc(r.path) + '</td></tr>';
    });
    results.innerHTML = rows.join('');
    results.querySelectorAll('input[type=checkbox]').forEach(el => el.addEventListener('change', updateZip));
    updateZip();
  } catch (e) {
    meta.textContent = '请求失败：' + e;
  }
}
form.addEventListener('submit', ev => { ev.preventDefault(); runSearch(q.value.trim()); });
zipbtn.addEventListener('click', async () => {
  const paths = Array.from(results.querySelectorAll('input[type=checkbox]:checked')).map(el => lastResults[Number(el.dataset.i)].path);
  if (!paths.length) return;
  zipbtn.disabled = true;
  zipbtn.textContent = '正在打包…';
  try {
    const res = await fetch('/api/zip', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-Token': TOKEN },
      body: JSON.stringify({ paths })
    });
    if (!res.ok) { const t = await res.text(); alert('打包失败：' + t); return; }
    const blob = await res.blob();
    const a = document.createElement('a');
    a.href = URL.createObjectURL(blob);
    a.download = 'clingx-' + new Date().toISOString().replace(/[-:T]/g, '').slice(0, 14) + '.zip';
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(a.href), 5000);
  } catch (e) {
    alert('打包失败：' + e);
  } finally {
    updateZip();
  }
});
</script>
</body>
</html>
"""


def list_addresses() -> list[str]:
    """从 ifconfig 列出可访问的非回环 IPv4 地址（含 Tailscale 100.x）。"""
    addrs: list[str] = []
    try:
        out = subprocess.run(["ifconfig"], capture_output=True, text=True, timeout=5).stdout
    except (OSError, subprocess.TimeoutExpired):
        return addrs
    for match in re.finditer(r"\binet (\d+\.\d+\.\d+\.\d+)\b", out):
        ip = match.group(1)
        if ip.startswith("127.") or ip.startswith("169.254.") or ip == "0.0.0.0":
            continue
        if ip not in addrs:
            addrs.append(ip)
    return addrs


def _content_disposition(filename: str) -> str:
    ascii_name = filename.encode("ascii", "ignore").decode("ascii").replace('"', "").replace("\\", "")
    if not ascii_name or ascii_name.startswith("."):
        ascii_name = "download"
    quoted = urllib.parse.quote(filename, safe="")
    return f"attachment; filename=\"{ascii_name}\"; filename*=UTF-8''{quoted}"


class ServerConfig:
    def __init__(self, db: str | None = None, token: str | None = None,
                 no_token: bool = False, deep: bool = False):
        self.db = db
        self.deep = deep
        self.no_token = no_token
        self.token = "" if no_token else (token or secrets.token_urlsafe(16))


def make_handler(config: ServerConfig):
    class Handler(BaseHTTPRequestHandler):
        server_version = f"clingx/{__version__}"
        protocol_version = "HTTP/1.1"

        # ---- 工具 ----
        def log_message(self, fmt, *args):  # noqa: N802
            if os.environ.get("CLINGX_QUIET"):
                return
            super().log_message(fmt, *args)

        def _cookies(self) -> dict:
            jar: dict[str, str] = {}
            for part in (self.headers.get("Cookie") or "").split(";"):
                if "=" in part:
                    k, v = part.strip().split("=", 1)
                    jar[k] = v
            return jar

        def _request_token(self, query: dict[str, list[str]]) -> str:
            if "token" in query and query["token"]:
                return query["token"][0]
            header = self.headers.get("X-Token")
            if header:
                return header
            return self._cookies().get("clingx_token", "")

        def _authorized(self, query: dict[str, list[str]]) -> bool:
            if config.no_token:
                return True
            supplied = self._request_token(query)
            return bool(supplied) and hmac.compare_digest(supplied, config.token)

        def _send_json(self, status: int, obj, extra_headers: dict | None = None) -> None:
            body = json.dumps(obj, ensure_ascii=False).encode("utf-8")
            self.close_connection = True
            self.send_response(status)
            self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            self.send_header("X-Content-Type-Options", "nosniff")
            self.send_header("Connection", "close")
            for k, v in (extra_headers or {}).items():
                self.send_header(k, v)
            self.end_headers()
            self.wfile.write(body)

        def _send_text(self, status: int, text: str, ctype: str = "text/plain; charset=utf-8",
                       extra_headers: dict | None = None) -> None:
            body = text.encode("utf-8")
            self.close_connection = True
            self.send_response(status)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("X-Content-Type-Options", "nosniff")
            self.send_header("Connection", "close")
            for k, v in (extra_headers or {}).items():
                self.send_header(k, v)
            self.end_headers()
            self.wfile.write(body)

        def _deny(self) -> None:
            self._send_text(403, "需要访问令牌：请在链接中附上 ?token=… 或先访问带令牌的首页。\n")

        def _parse_query(self, qs: str) -> dict[str, list[str]]:
            return urllib.parse.parse_qs(qs, keep_blank_values=True)

        # ---- 路由 ----
        def do_GET(self):  # noqa: N802
            parsed = urllib.parse.urlsplit(self.path)
            query = self._parse_query(parsed.query)
            path = parsed.path
            if path == "/healthz":
                self._send_json(200, {"ok": True, "name": "clingx", "version": __version__})
                return
            if path == "/":
                if not self._authorized(query):
                    self._deny()
                    return
                extra = {}
                if not config.no_token:
                    cookie = f"clingx_token={config.token}; Path=/; HttpOnly; SameSite=Lax"
                    extra["Set-Cookie"] = cookie
                page = PAGE.replace("__TOKEN_JS__", json.dumps("" if config.no_token else config.token))
                self._send_text(200, page, "text/html; charset=utf-8",
                                {"Cache-Control": "no-store", **extra})
                return
            if path == "/api/search":
                if not self._authorized(query):
                    self._deny()
                    return
                q = (query.get("q") or [""])[0].strip()
                try:
                    n = int((query.get("n") or ["200"])[0])
                except ValueError:
                    n = 200
                n = max(1, min(n, 2000))
                if not q:
                    self._send_json(200, {"query": "", "count": 0, "total": 0, "elapsedMs": 0.0, "results": []})
                    return
                try:
                    result = search(q, limit=n, db=config.db, deep=config.deep)
                except IndexMissing as exc:
                    self._send_json(500, {"error": f"索引不存在：{exc}。请先运行 clingx index build"})
                    return
                except Exception as exc:  # noqa: BLE001
                    self._send_json(500, {"error": f"搜索失败：{exc}"})
                    return
                self._send_json(200, result)
                return
            if path == "/download":
                if not self._authorized(query):
                    self._deny()
                    return
                target = (query.get("path") or [""])[0]
                self._send_file(target)
                return
            self._send_text(404, "未找到\n")

        def do_POST(self):  # noqa: N802
            parsed = urllib.parse.urlsplit(self.path)
            query = self._parse_query(parsed.query)
            if parsed.path != "/api/zip":
                self._send_text(404, "未找到\n")
                return
            if not self._authorized(query):
                self._deny()
                return
            try:
                length = int(self.headers.get("Content-Length") or "0")
            except ValueError:
                length = 0
            if length <= 0 or length > 4 * 1024 * 1024:
                self._send_text(400, "请求体无效\n")
                return
            raw = self.rfile.read(length)
            try:
                payload = json.loads(raw.decode("utf-8"))
                paths = payload.get("paths")
                if not isinstance(paths, list) or not all(isinstance(p, str) for p in paths):
                    raise ValueError("paths 必须是字符串数组")
            except (ValueError, UnicodeDecodeError) as exc:
                self._send_text(400, f"请求无效：{exc}\n")
                return
            if len(paths) > MAX_ZIP_ENTRIES:
                self._send_text(400, f"一次最多打包 {MAX_ZIP_ENTRIES} 个文件\n")
                return
            self._send_zip(paths)

        # ---- 实现 ----
        def _send_file(self, target: str) -> None:
            if not target or "\0" in target:
                self._send_text(400, "缺少 path 参数\n")
                return
            real = os.path.realpath(os.path.expanduser(target))
            if not os.path.isfile(real):
                self._send_text(404, "文件不存在\n")
                return
            try:
                st = os.stat(real)
                fh = open(real, "rb")
            except OSError as exc:
                self._send_text(403, f"无法读取：{exc}\n")
                return
            ctype = mimetypes.guess_type(real)[0] or "application/octet-stream"
            self.send_response(200)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(st.st_size))
            self.send_header("Content-Disposition", _content_disposition(os.path.basename(real)))
            self.send_header("X-Content-Type-Options", "nosniff")
            self.end_headers()
            try:
                with fh:
                    shutil.copyfileobj(fh, self.wfile, 1024 * 256)
            except (BrokenPipeError, ConnectionResetError):
                pass

        def _send_zip(self, paths: list[str]) -> None:
            tmp = tempfile.NamedTemporaryFile(prefix="clingx-", suffix=".zip", delete=False)
            tmp_path = tmp.name
            tmp.close()
            used_names: set[str] = set()
            total = 0
            added = 0
            try:
                with zipfile.ZipFile(tmp_path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=1) as zf:
                    for item in paths:
                        if "\0" in item:
                            continue
                        real = os.path.realpath(os.path.expanduser(item))
                        if not os.path.isfile(real):
                            continue
                        try:
                            st = os.stat(real)
                        except OSError:
                            continue
                        if total + st.st_size > MAX_ZIP_BYTES:
                            continue
                        arcname = os.path.basename(real) or "file"
                        if arcname in used_names:
                            base, dot, ext = arcname.rpartition(".")
                            i = 2
                            while True:
                                candidate = f"{base} ({i}).{ext}" if dot else f"{arcname} ({i})"
                                if candidate not in used_names:
                                    arcname = candidate
                                    break
                                i += 1
                        used_names.add(arcname)
                        try:
                            zf.write(real, arcname)
                        except OSError:
                            used_names.discard(arcname)
                            continue
                        total += st.st_size
                        added += 1
                size = os.path.getsize(tmp_path)
                fh = open(tmp_path, "rb")
            except Exception as exc:  # noqa: BLE001
                try:
                    os.unlink(tmp_path)
                except OSError:
                    pass
                self._send_json(500, {"error": f"打包失败：{exc}"})
                return
            self.send_response(200)
            self.send_header("Content-Type", "application/zip")
            self.send_header("Content-Length", str(size))
            self.send_header("Content-Disposition", _content_disposition("clingx-files.zip"))
            self.send_header("X-Content-Type-Options", "nosniff")
            self.end_headers()
            try:
                with fh:
                    shutil.copyfileobj(fh, self.wfile, 1024 * 256)
            except (BrokenPipeError, ConnectionResetError):
                pass
            finally:
                try:
                    os.unlink(tmp_path)
                except OSError:
                    pass

    return Handler


def create_server(host: str = "0.0.0.0", port: int = 8765, config: ServerConfig | None = None) -> ThreadingHTTPServer:
    config = config or ServerConfig()
    httpd = ThreadingHTTPServer((host, port), make_handler(config))
    httpd.daemon_threads = True
    httpd.config = config  # type: ignore[attr-defined]
    return httpd


def serve(host: str = "0.0.0.0", port: int = 8765, db: str | None = None,
          token: str | None = None, no_token: bool = False, deep: bool = False) -> int:
    config = ServerConfig(db=db, token=token, no_token=no_token, deep=deep)
    httpd = create_server(host, port, config)
    actual_port = httpd.server_address[1]
    suffix = "" if no_token else f"?token={config.token}"
    print(f"clingx 文件服务器已启动，监听 {host}:{actual_port}", flush=True)
    if host in ("0.0.0.0", "::"):
        print(f"  本机：http://127.0.0.1:{actual_port}/{suffix}", flush=True)
        for ip in list_addresses():
            print(f"  网络：http://{ip}:{actual_port}/{suffix}", flush=True)
    else:
        print(f"  地址：http://{host}:{actual_port}/{suffix}", flush=True)
    if no_token:
        print("  警告：已用 --no-token 关闭访问令牌，同一网络内任何人都能访问。", flush=True)
    try:
        httpd.serve_forever()
    except KeyboardInterrupt:
        print("\n已停止", flush=True)
    finally:
        httpd.server_close()
    return 0
