//! 本地文件服务器：网页搜索 + 下载 + 打包 zip。默认带随机访问令牌。
//! 标准库实现（TcpListener + 线程），与 clingx/server.py 接口一致。

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::json;
use crate::search::{search, SearchError};
use crate::zip::{build_zip, MAX_ZIP_ENTRIES};

const DENY: &str =
    "需要访问令牌：请打开带 #token=… 的首页链接，或通过 X-Token 请求头访问 API。\n";

const O_NOFOLLOW: i32 = 0x0100;

fn open_nofollow(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW)
        .open(path)
}

pub struct ServerConfig {
    pub db: Option<String>,
    pub token: String,
    pub no_token: bool,
    pub deep: bool,
}

const PAGE: &str = r####"<!doctype html>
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
let TOKEN = '';
let authReady = false;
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
async function ensureAuth() {
  if (authReady) return;
  const hash = location.hash || '';
  const m = hash.match(/(?:^#|&)token=([^&]*)/);
  if (m) {
    TOKEN = decodeURIComponent(m[1]);
    try { history.replaceState(null, '', location.pathname + location.search); } catch (e) {}
  }
  if (TOKEN) {
    try {
      await fetch('/api/auth', { method: 'POST', headers: { 'X-Token': TOKEN } });
    } catch (e) {}
  }
  authReady = true;
}
function authHeaders() {
  return TOKEN ? { 'X-Token': TOKEN } : {};
}
function updateZip() {
  const checked = results.querySelectorAll('input[type=checkbox]:checked').length;
  zipbtn.disabled = checked === 0;
  zipbtn.textContent = checked ? '打包下载选中项（' + checked + '）' : '打包下载选中项';
}
async function runSearch(term) {
  await ensureAuth();
  meta.textContent = '搜索中…';
  results.innerHTML = '';
  try {
    const res = await fetch('/api/search?q=' + encodeURIComponent(term) + '&n=200', { headers: authHeaders() });
    const data = await res.json();
    if (!res.ok) { meta.textContent = '出错：' + (data.error || res.status); return; }
    lastResults = data.results;
    meta.textContent = '找到 ' + data.count + ' 项，用时 ' + data.elapsedMs + ' 毫秒';
    const rows = data.results.map((r, i) => {
      const name = r.is_dir ? '<span class="dir">' + esc(r.name) + '/</span>'
        : '<a href="/download?path=' + encodeURIComponent(r.path) + '">' + esc(r.name) + '</a>';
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
  await ensureAuth();
  zipbtn.disabled = true;
  zipbtn.textContent = '正在打包…';
  try {
    const res = await fetch('/api/zip', {
      method: 'POST',
      headers: Object.assign({ 'Content-Type': 'application/json' }, authHeaders()),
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
ensureAuth();
</script>
</body>
</html>
"####;

fn base64url_nopad(data: &[u8]) -> String {
    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    let mut i = 0usize;
    while i + 3 <= data.len() {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8) | (data[i + 2] as u32);
        out.push(B64[((n >> 18) & 63) as usize] as char);
        out.push(B64[((n >> 12) & 63) as usize] as char);
        out.push(B64[((n >> 6) & 63) as usize] as char);
        out.push(B64[(n & 63) as usize] as char);
        i += 3;
    }
    let rem = data.len() - i;
    if rem == 1 {
        let n = (data[i] as u32) << 16;
        out.push(B64[((n >> 18) & 63) as usize] as char);
        out.push(B64[((n >> 12) & 63) as usize] as char);
    } else if rem == 2 {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8);
        out.push(B64[((n >> 18) & 63) as usize] as char);
        out.push(B64[((n >> 12) & 63) as usize] as char);
        out.push(B64[((n >> 6) & 63) as usize] as char);
    }
    out
}

fn generate_token() -> String {
    let mut buf = [0u8; 16];
    let ok = File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .is_ok();
    if !ok {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let mut x = nanos ^ ((std::process::id() as u64) << 32) ^ 0x9E37_79B9_7F4A_7C15;
        for b in buf.iter_mut() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = x as u8;
        }
    }
    base64url_nopad(&buf)
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let max = a.len().max(b.len());
    let mut acc: u8 = 0;
    for i in 0..max {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        acc |= x ^ y;
    }
    acc == 0 && a.len() == b.len()
}

pub fn is_loopback_host(host: &str) -> bool {
    matches!(
        host.trim().to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1" | "[::1]"
    )
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(s: &str, plus_as_space: bool) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' && i + 2 < bytes.len() + 1 && i + 2 <= bytes.len() - 1 {
            if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        if b == b'+' && plus_as_space {
            out.push(b' ');
        } else {
            out.push(b);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for &b in s.as_bytes() {
        let keep = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn content_disposition(filename: &str) -> String {
    let ascii: String = filename
        .chars()
        .filter(|c| c.is_ascii())
        .filter(|c| *c != '"' && *c != '\\')
        .collect();
    let ascii = if ascii.is_empty() || ascii.starts_with('.') {
        "download".to_string()
    } else {
        ascii
    };
    format!(
        "attachment; filename=\"{}\"; filename*=UTF-8''{}",
        ascii,
        percent_encode(filename)
    )
}

fn guess_mime(name: &str) -> &'static str {
    let ext = match name.rfind('.') {
        Some(p) => name[p + 1..].to_lowercase(),
        None => String::new(),
    };
    match ext.as_str() {
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "json" => "application/json",
        "txt" | "text" | "log" => "text/plain",
        "md" | "markdown" => "text/markdown",
        "csv" => "text/csv",
        "xml" => "application/xml",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "heic" => "image/heic",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "tar" => "application/x-tar",
        "wasm" => "application/wasm",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        _ => "application/octet-stream",
    }
}

fn find_sub(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

struct Request {
    method: String,
    path: String,
    query: Vec<(String, String)>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Request {
    fn q(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|s| s.as_str())
    }
}

fn cookie_value(header: Option<&str>, name: &str) -> Option<String> {
    let header = header?;
    for part in header.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            if k.trim() == name {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let head_end;
    loop {
        if let Some(pos) = find_sub(&buf, b"\r\n\r\n") {
            head_end = pos + 4;
            break;
        }
        if buf.len() > 65536 {
            return None;
        }
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let first = lines.next()?;
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let mut headers: HashMap<String, String> = HashMap::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let (path, query_str) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.clone(), String::new()),
    };
    let query: Vec<(String, String)> = query_str
        .split('&')
        .filter(|s| !s.is_empty())
        .map(|pair| {
            let (k, v) = match pair.split_once('=') {
                Some((k, v)) => (k, v),
                None => (pair, ""),
            };
            (percent_decode(k, true), percent_decode(v, true))
        })
        .collect();
    let mut body: Vec<u8> = Vec::new();
    let clen: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if clen > 0 {
        if clen > 8 * 1024 * 1024 {
            return None;
        }
        body.extend_from_slice(&buf[head_end..]);
        while body.len() < clen {
            let n = stream.read(&mut tmp).ok()?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&tmp[..n]);
        }
        body.truncate(clen);
    }
    Some(Request {
        method,
        path,
        query,
        headers,
        body,
    })
}

fn status_text(code: u16) -> &'static str {
    match code {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        413 => "Payload Too Large",
        500 => "Internal Server Error",
        _ => "OK",
    }
}

fn write_head(
    stream: &mut TcpStream,
    code: u16,
    content_type: &str,
    content_length: u64,
    extra: &[(String, String)],
) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nServer: clingx/{}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        code,
        status_text(code),
        crate::cli::VERSION,
        content_type,
        content_length
    );
    for (k, v) in extra {
        head.push_str(k);
        head.push_str(": ");
        head.push_str(v);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())
}

fn send_bytes(
    stream: &mut TcpStream,
    code: u16,
    content_type: &str,
    body: &[u8],
    extra: &[(String, String)],
) {
    if write_head(stream, code, content_type, body.len() as u64, extra).is_err() {
        return;
    }
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn send_text(stream: &mut TcpStream, code: u16, text: &str) {
    send_bytes(stream, code, "text/plain; charset=utf-8", text.as_bytes(), &[]);
}

fn send_json(stream: &mut TcpStream, code: u16, body: &str) {
    let extra = vec![
        ("Cache-Control".to_string(), "no-store".to_string()),
        ("X-Content-Type-Options".to_string(), "nosniff".to_string()),
    ];
    send_bytes(
        stream,
        code,
        "application/json; charset=utf-8",
        body.as_bytes(),
        &extra,
    );
}

fn error_json(msg: &str) -> String {
    format!("{{\"error\": {}}}", json::quote(msg))
}

fn copy_file_to_stream(f: &mut File, stream: &mut TcpStream) -> io::Result<()> {
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        stream.write_all(&buf[..n])?;
    }
    stream.flush()
}

enum TargetError {
    BadRequest,
    NotFound,
    Forbidden,
}

fn open_server_index(cfg: &ServerConfig) -> Result<crate::index::Index, String> {
    let path = crate::index::db_path(cfg.db.as_deref());
    match crate::index::Index::open(&path) {
        Ok(idx) => Ok(idx),
        Err(_) => Err(format!(
            "索引不存在或无法读取：{}。请先运行 clingx index build",
            path
        )),
    }
}

/// 只允许访问索引里登记过的普通文件；路径先规范化/解析符号链接，
/// 再与索引条目比对。返回真实路径。
fn indexed_roots(idx: &crate::index::Index) -> Vec<String> {
    idx.roots()
        .split('\n')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect()
}

fn longest_root_for<'a>(roots: &'a [String], path: &str) -> Option<&'a str> {
    let mut best: Option<&'a str> = None;
    for r in roots {
        let matched = if r == "/" {
            path.starts_with('/')
        } else {
            path == r || (path.starts_with(r) && path.as_bytes().get(r.len()) == Some(&b'/'))
        };
        if matched && best.map(|b| r.len() > b.len()).unwrap_or(true) {
            best = Some(r);
        }
    }
    best
}

/// 索引扫描不会跟随符号链接；如果索引根之下（含根自身和最末路径组件）出现符号
/// 链接，说明文件/目录在建立索引后被替换，拒绝下载，防止把根外文件带出去。
fn path_has_symlink_from_root(root: &str, abs: &str) -> bool {
    let mut cur = PathBuf::from(root);
    match fs::symlink_metadata(&cur) {
        Ok(m) if m.file_type().is_symlink() => return true,
        Err(_) => return true,
        _ => {}
    }
    if let Ok(rel) = Path::new(abs).strip_prefix(root) {
        for comp in rel.components() {
            cur.push(comp);
            match fs::symlink_metadata(&cur) {
                Ok(m) if m.file_type().is_symlink() => return true,
                Ok(_) => {}
                Err(_) => return true,
            }
        }
    }
    false
}

fn resolve_indexed_file(
    idx: &crate::index::Index,
    target: &str,
) -> Result<PathBuf, TargetError> {
    if target.is_empty() || target.contains('\0') {
        return Err(TargetError::BadRequest);
    }
    let expanded = crate::index::expand_user(target);
    let abs = crate::query::normalize_path(&expanded);
    if !abs.starts_with('/') {
        return Err(TargetError::BadRequest);
    }
    let lmeta = match fs::symlink_metadata(&abs) {
        Ok(m) => m,
        Err(_) => return Err(TargetError::NotFound),
    };
    if lmeta.file_type().is_symlink() {
        return Err(TargetError::Forbidden);
    }
    let roots = indexed_roots(idx);
    let covering = longest_root_for(&roots, &abs);
    if let Some(root) = covering {
        if path_has_symlink_from_root(root, &abs) {
            return Err(TargetError::Forbidden);
        }
    }
    let real = match fs::canonicalize(&abs) {
        Ok(p) => p,
        Err(_) => return Err(TargetError::NotFound),
    };
    let rmeta = match fs::symlink_metadata(&real) {
        Ok(m) => m,
        Err(_) => return Err(TargetError::NotFound),
    };
    if !rmeta.is_file() {
        return Err(TargetError::NotFound);
    }
    let real_str = real.to_string_lossy().to_string();
    // 索引路径本身只有在确实位于索引根之下且沿途无符号链接时才可信。
    if covering.is_some() {
        if let Some(i) = idx.find_by_path(&abs) {
            if !idx.is_dir(i) {
                return Ok(real);
            }
        }
    }
    if let Some(i) = idx.find_by_path(&real_str) {
        if !idx.is_dir(i) {
            return Ok(real);
        }
    }
    Err(TargetError::Forbidden)
}

fn handle_download(stream: &mut TcpStream, cfg: &ServerConfig, target: &str) {
    let idx = match open_server_index(cfg) {
        Ok(idx) => idx,
        Err(msg) => {
            send_text(stream, 500, &format!("{}\n", msg));
            return;
        }
    };
    let real = match resolve_indexed_file(&idx, target) {
        Ok(p) => p,
        Err(TargetError::BadRequest) => {
            send_text(stream, 400, "缺少 path 参数\n");
            return;
        }
        Err(TargetError::NotFound) => {
            send_text(stream, 404, "文件不存在\n");
            return;
        }
        Err(TargetError::Forbidden) => {
            send_text(stream, 403, "只能下载索引中的文件\n");
            return;
        }
    };
    let mut f = match open_nofollow(&real) {
        Ok(f) => f,
        Err(e) => {
            send_text(stream, 403, &format!("无法读取：{}\n", e));
            return;
        }
    };
    let fmeta = match f.metadata() {
        Ok(m) if m.is_file() => m,
        _ => {
            send_text(stream, 403, "只能下载索引中的普通文件\n");
            return;
        }
    };
    let size = fmeta.len();
    let fname = real
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "download".to_string());
    let ctype = guess_mime(&fname);
    let extra = vec![
        (
            "Content-Disposition".to_string(),
            content_disposition(&fname),
        ),
        ("X-Content-Type-Options".to_string(), "nosniff".to_string()),
    ];
    if write_head(stream, 200, ctype, size, &extra).is_err() {
        return;
    }
    let _ = copy_file_to_stream(&mut f, stream);
}

// ---------------------------------------------------------------------------
// 极简 JSON 解析（只用于 /api/zip 的 {"paths": [...]}）

struct JsonParser<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\r' | b'\n') {
            self.i += 1;
        }
    }
    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }
    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err("期望字符串".to_string());
        }
        self.i += 1;
        let mut out = String::new();
        while self.i < self.b.len() {
            let c = self.b[self.i];
            if c == b'"' {
                self.i += 1;
                return Ok(out);
            }
            if c == b'\\' {
                self.i += 1;
                if self.i >= self.b.len() {
                    return Err("转义不完整".to_string());
                }
                let e = self.b[self.i];
                self.i += 1;
                match e {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{08}'),
                    b'f' => out.push('\u{0c}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        if self.i + 4 > self.b.len() {
                            return Err("\\u 转义不完整".to_string());
                        }
                        let hex = std::str::from_utf8(&self.b[self.i..self.i + 4])
                            .map_err(|_| "\\u 转义无效".to_string())?;
                        let code = u32::from_str_radix(hex, 16)
                            .map_err(|_| "\\u 转义无效".to_string())?;
                        self.i += 4;
                        if (0xD800..0xDC00).contains(&code) {
                            if self.i + 6 <= self.b.len()
                                && self.b[self.i] == b'\\'
                                && self.b[self.i + 1] == b'u'
                            {
                                let hex2 = std::str::from_utf8(&self.b[self.i + 2..self.i + 6])
                                    .map_err(|_| "\\u 转义无效".to_string())?;
                                let low = u32::from_str_radix(hex2, 16)
                                    .map_err(|_| "\\u 转义无效".to_string())?;
                                if (0xDC00..0xE000).contains(&low) {
                                    self.i += 6;
                                    let cp = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                                    out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                                    continue;
                                }
                            }
                            out.push('\u{FFFD}');
                        } else {
                            out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                        }
                    }
                    _ => return Err("未知转义".to_string()),
                }
                continue;
            }
            // 入口已验证整个请求体是 UTF-8，这里按字符边界前进
            let rest = unsafe { std::str::from_utf8_unchecked(&self.b[self.i..]) };
            let ch = rest.chars().next().ok_or_else(|| "JSON 截断".to_string())?;
            out.push(ch);
            self.i += ch.len_utf8();
        }
        Err("字符串未结束".to_string())
    }
    fn parse_value(&mut self) -> Result<(), String> {
        self.skip_ws();
        match self.peek() {
            Some(b'"') => {
                self.parse_string()?;
                Ok(())
            }
            Some(b'{') => {
                self.i += 1;
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.i += 1;
                    return Ok(());
                }
                loop {
                    self.skip_ws();
                    self.parse_string()?;
                    self.skip_ws();
                    if self.peek() != Some(b':') {
                        return Err("缺少 :".to_string());
                    }
                    self.i += 1;
                    self.parse_value()?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            return Ok(());
                        }
                        _ => return Err("对象未结束".to_string()),
                    }
                }
            }
            Some(b'[') => {
                self.i += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.i += 1;
                    return Ok(());
                }
                loop {
                    self.parse_value()?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Ok(());
                        }
                        _ => return Err("数组未结束".to_string()),
                    }
                }
            }
            Some(_) => {
                while let Some(c) = self.peek() {
                    if matches!(c, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n') {
                        break;
                    }
                    self.i += 1;
                }
                Ok(())
            }
            None => Err("JSON 为空".to_string()),
        }
    }
    fn parse_paths(&mut self) -> Result<Vec<String>, String> {
        self.skip_ws();
        if self.peek() != Some(b'{') {
            return Err("顶层必须是对象".to_string());
        }
        self.i += 1;
        let mut paths: Option<Vec<String>> = None;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.i += 1;
            return Ok(Vec::new());
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err("缺少 :".to_string());
            }
            self.i += 1;
            self.skip_ws();
            if key == "paths" {
                if self.peek() != Some(b'[') {
                    return Err("paths 必须是字符串数组".to_string());
                }
                self.i += 1;
                let mut list: Vec<String> = Vec::new();
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.i += 1;
                    paths = Some(list);
                } else {
                    loop {
                        self.skip_ws();
                        let s = self
                            .parse_string()
                            .map_err(|_| "paths 必须是字符串数组".to_string())?;
                        list.push(s);
                        self.skip_ws();
                        match self.peek() {
                            Some(b',') => self.i += 1,
                            Some(b']') => {
                                self.i += 1;
                                break;
                            }
                            _ => return Err("paths 必须是字符串数组".to_string()),
                        }
                    }
                    paths = Some(list);
                }
            } else {
                self.parse_value()?;
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b'}') => {
                    self.i += 1;
                    break;
                }
                _ => return Err("对象未结束".to_string()),
            }
        }
        match paths {
            Some(p) => Ok(p),
            None => Err("paths 必须是字符串数组".to_string()),
        }
    }
}

fn parse_paths_json(raw: &[u8]) -> Result<Vec<String>, String> {
    let s = std::str::from_utf8(raw).map_err(|_| "请求体不是有效 UTF-8".to_string())?;
    let mut p = JsonParser {
        b: s.as_bytes(),
        i: 0,
    };
    let res = p.parse_paths();
    if res.is_ok() {
        p.skip_ws();
        if p.i != s.len() {
            return Err("JSON 末尾有多余内容".to_string());
        }
    }
    res
}

// ---------------------------------------------------------------------------

fn handle_connection(mut stream: TcpStream, cfg: Arc<ServerConfig>) {
    let req = match read_request(&mut stream) {
        Some(r) => r,
        None => return,
    };
    let supplied: Option<String> = req
        .header("x-token")
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| {
            cookie_value(req.header("cookie"), "clingx_token").filter(|s| !s.is_empty())
        });
    let authorized = cfg.no_token
        || match &supplied {
            Some(t) => constant_time_eq(t, &cfg.token),
            None => false,
        };

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/healthz") => {
            let body = format!(
                "{{\"ok\": true, \"name\": \"clingx\", \"version\": {}}}",
                json::quote(crate::cli::VERSION)
            );
            send_json(&mut stream, 200, &body);
        }
        ("GET", "/") => {
            // 静态页面本身不含令牌或数据；令牌通过 URL fragment 交给页面脚本，
            // 再由 POST /api/auth 换成 HttpOnly cookie（fragment 不会发送到服务器）。
            let mut extra: Vec<(String, String)> = vec![(
                "Cache-Control".to_string(),
                "no-store".to_string(),
            )];
            if authorized && !cfg.no_token {
                extra.push((
                    "Set-Cookie".to_string(),
                    format!("clingx_token={}; Path=/; HttpOnly; SameSite=Lax", cfg.token),
                ));
            }
            send_bytes(
                &mut stream,
                200,
                "text/html; charset=utf-8",
                PAGE.as_bytes(),
                &extra,
            );
        }
        ("POST", "/api/auth") => {
            if !authorized {
                send_text(&mut stream, 403, DENY);
                return;
            }
            let mut extra: Vec<(String, String)> = Vec::new();
            if !cfg.no_token {
                extra.push((
                    "Set-Cookie".to_string(),
                    format!("clingx_token={}; Path=/; HttpOnly; SameSite=Lax", cfg.token),
                ));
            }
            send_bytes(
                &mut stream,
                200,
                "application/json; charset=utf-8",
                b"{\"ok\": true}",
                &extra,
            );
        }
        ("GET", "/api/search") => {
            if !authorized {
                send_text(&mut stream, 403, DENY);
                return;
            }
            let q = req.q("q").unwrap_or("").trim().to_string();
            let n = req
                .q("n")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(200)
                .clamp(1, 2000) as usize;
            if q.is_empty() {
                send_json(
                    &mut stream,
                    200,
                    "{\"query\": \"\", \"count\": 0, \"elapsedMs\": 0.0, \"results\": []}",
                );
                return;
            }
            match search(&q, n, cfg.db.as_deref(), cfg.deep) {
                Ok(res) => send_json(&mut stream, 200, &res.to_json()),
                Err(SearchError::IndexMissing(p)) => {
                    let msg = format!("索引不存在：{}。请先运行 clingx index build", p);
                    send_json(&mut stream, 500, &error_json(&msg));
                }
                Err(SearchError::IndexOpen(m)) => {
                    let msg = format!("搜索失败：{}", m);
                    send_json(&mut stream, 500, &error_json(&msg));
                }
            }
        }
        ("GET", "/download") => {
            if !authorized {
                send_text(&mut stream, 403, DENY);
                return;
            }
            let target = req.q("path").unwrap_or("").to_string();
            handle_download(&mut stream, &cfg, &target);
        }
        ("POST", "/api/zip") => {
            if !authorized {
                send_text(&mut stream, 403, DENY);
                return;
            }
            if req.body.is_empty() || req.body.len() > 4 * 1024 * 1024 {
                send_text(&mut stream, 400, "请求体无效\n");
                return;
            }
            let paths = match parse_paths_json(&req.body) {
                Ok(p) => p,
                Err(e) => {
                    send_text(&mut stream, 400, &format!("请求无效：{}\n", e));
                    return;
                }
            };
            if paths.len() > MAX_ZIP_ENTRIES {
                send_text(
                    &mut stream,
                    400,
                    &format!("一次最多打包 {} 个文件\n", MAX_ZIP_ENTRIES),
                );
                return;
            }
            let idx = match open_server_index(&cfg) {
                Ok(idx) => idx,
                Err(msg) => {
                    send_json(&mut stream, 500, &error_json(&msg));
                    return;
                }
            };
            let mut resolved: Vec<String> = Vec::with_capacity(paths.len());
            for p in &paths {
                match resolve_indexed_file(&idx, p) {
                    Ok(real) => resolved.push(real.to_string_lossy().to_string()),
                    Err(TargetError::BadRequest) => {
                        send_text(&mut stream, 400, "路径无效\n");
                        return;
                    }
                    Err(TargetError::NotFound) => {
                        send_text(&mut stream, 404, "文件不存在\n");
                        return;
                    }
                    Err(TargetError::Forbidden) => {
                        send_text(&mut stream, 403, "只能打包索引中的文件\n");
                        return;
                    }
                }
            }
            match build_zip(&resolved) {
                Ok((tmp, size)) => {
                    let mut f = match File::open(&tmp) {
                        Ok(f) => f,
                        Err(e) => {
                            let _ = fs::remove_file(&tmp);
                            let msg = format!("打包失败：{}", e);
                            send_json(&mut stream, 500, &error_json(&msg));
                            return;
                        }
                    };
                    let extra = vec![
                        (
                            "Content-Disposition".to_string(),
                            content_disposition("clingx-files.zip"),
                        ),
                        ("X-Content-Type-Options".to_string(), "nosniff".to_string()),
                    ];
                    if write_head(&mut stream, 200, "application/zip", size, &extra).is_ok() {
                        let _ = copy_file_to_stream(&mut f, &mut stream);
                    }
                    drop(f);
                    let _ = fs::remove_file(&tmp);
                }
                Err(e) => {
                    let msg = format!("打包失败：{}", e);
                    send_json(&mut stream, 500, &error_json(&msg));
                }
            }
        }
        _ => send_text(&mut stream, 404, "未找到\n"),
    }
}

pub fn serve(
    host: &str,
    port: u16,
    db: Option<String>,
    token: Option<String>,
    no_token: bool,
    deep: bool,
) -> i32 {
    let token_value = if no_token {
        String::new()
    } else {
        token
            .filter(|t| !t.is_empty())
            .unwrap_or_else(generate_token)
    };
    let cfg = Arc::new(ServerConfig {
        db,
        token: token_value,
        no_token,
        deep,
    });
    if !is_loopback_host(host) {
        eprintln!(
            "clingx serve: 文件服务器仅支持本机回环地址（127.0.0.1 / ::1 / localhost），拒绝监听 {}",
            host
        );
        return 1;
    }
    let bind_host = host.trim();
    let bind_host = bind_host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(bind_host)
        .to_string();
    let listener = match TcpListener::bind((bind_host.as_str(), port)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("启动失败：{}", e);
            return 1;
        }
    };
    let actual_port = match listener.local_addr() {
        Ok(a) => a.port(),
        Err(_) => port,
    };
    let suffix = if no_token {
        String::new()
    } else {
        format!("#token={}", cfg.token)
    };
    let shown_host = if bind_host.contains(':') && !bind_host.starts_with('[') {
        format!("[{}]", bind_host)
    } else {
        bind_host.clone()
    };
    println!("clingx 文件服务器已启动（仅本机），监听 {}:{}", host, actual_port);
    println!("  地址：http://{}:{}/{}", shown_host, actual_port, suffix);
    if no_token {
        println!("  警告：已用 --no-token 关闭访问令牌，任何能访问该端口的人都能读取索引中的文件。");
    }
    let _ = io::stdout().flush();
    let active = Arc::new(AtomicUsize::new(0));
    const MAX_LOCAL_CONNECTIONS: usize = 64;
    for stream in listener.incoming() {
        match stream {
            Ok(s) => {
                if active.fetch_add(1, Ordering::SeqCst) >= MAX_LOCAL_CONNECTIONS {
                    active.fetch_sub(1, Ordering::SeqCst);
                    drop(s);
                    continue;
                }
                let active_guard = Arc::clone(&active);
                let c = Arc::clone(&cfg);
                thread::spawn(move || {
                    handle_connection(s, c);
                    active_guard.fetch_sub(1, Ordering::SeqCst);
                });
            }
            Err(_) => continue,
        }
    }
    0
}

#[allow(dead_code)]
fn _unused_path(_: &Path) {}
