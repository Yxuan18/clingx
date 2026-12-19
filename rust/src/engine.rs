//! 持久搜索进程：stdin 逐行 JSON 请求，stdout 逐行 JSON 响应。
//!
//! 设计要点（第一性原理）：
//! - 索引 mmap 只打开一次；索引文件变化（inode/大小/mtime）时自动重开并清空去重表缓存。
//! - 去重表按模式缓存（打包 u32 槽位，约 8 MB/张），避免每次 `dupe:` 查询重新扫描 120 万条目。
//! - 内容查询（`[词]`/`content:`）由 helper 路由到一次性 CLI 进程，不阻塞引擎队列。
//! - 协议只走 stdout；解析/打开失败都变成一行错误 JSON，不因坏请求或坏索引退出。
//!
//! 请求：{"cmd":"search","query":"…","limit":100,"deep":false}
//!       {"cmd":"recent","limit":200} / {"cmd":"stats"} / {"cmd":"ping"} / {"cmd":"shutdown"}
//! 响应：搜索成功为 SearchResult 同款 JSON；失败为 {"ok":false,"code":2,"error":"…"}。

use std::fs;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::os::unix::fs::MetadataExt;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::index::{self, Index};
use crate::json;
use crate::search::{execute_search_all, execute_search_offset, recent_files, DupeCache};

const MAX_LINE_BYTES: usize = 1_048_576;

#[derive(Clone, Copy, PartialEq, Eq)]
struct IndexStamp {
    dev: u64,
    ino: u64,
    len: u64,
    mtime: i64,
    mtime_nsec: i64,
}

fn file_stamp(path: &str) -> Option<IndexStamp> {
    let md = fs::metadata(path).ok()?;
    if !md.is_file() {
        return None;
    }
    Some(IndexStamp {
        dev: md.dev(),
        ino: md.ino(),
        len: md.len(),
        mtime: md.mtime(),
        mtime_nsec: md.mtime_nsec(),
    })
}

fn error_json(code: i32, msg: &str) -> String {
    format!(
        "{{\"ok\": false, \"code\": {}, \"error\": {}}}",
        code,
        json::quote(msg)
    )
}

struct Request {
    cmd: String,
    query: String,
    limit: usize,
    offset: usize,
    deep: bool,
    all: bool,
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Parser<'a> {
    fn new(s: &'a str) -> Self {
        Parser {
            b: s.as_bytes(),
            i: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(c) = self.peek() {
            if c == b' ' || c == b'\t' || c == b'\n' || c == b'\r' {
                self.i += 1;
            } else {
                break;
            }
        }
    }

    fn expect(&mut self, c: u8) -> Result<(), String> {
        if self.peek() == Some(c) {
            self.i += 1;
            Ok(())
        } else {
            Err(format!("期望 '{}'", c as char))
        }
    }

    fn parse_hex4(&mut self) -> Result<u32, String> {
        let mut v = 0u32;
        for _ in 0..4 {
            let c = self.peek().ok_or_else(|| "\\u 转义不完整".to_string())?;
            self.i += 1;
            let d = match c {
                b'0'..=b'9' => (c - b'0') as u32,
                b'a'..=b'f' => (c - b'a' + 10) as u32,
                b'A'..=b'F' => (c - b'A' + 10) as u32,
                _ => return Err("\\u 转义无效".to_string()),
            };
            v = (v << 4) | d;
        }
        Ok(v)
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let c = self.peek().ok_or_else(|| "字符串未结束".to_string())?;
            self.i += 1;
            match c {
                b'"' => break,
                b'\\' => {
                    let e = self.peek().ok_or_else(|| "转义不完整".to_string())?;
                    self.i += 1;
                    match e {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0c),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let cp = self.parse_hex4()?;
                            let ch = if (0xD800..=0xDBFF).contains(&cp) {
                                if self.peek() != Some(b'\\') {
                                    return Err("未配对的代理项".to_string());
                                }
                                self.i += 1;
                                if self.peek() != Some(b'u') {
                                    return Err("无效的代理对".to_string());
                                }
                                self.i += 1;
                                let lo = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&lo) {
                                    return Err("无效的代理对".to_string());
                                }
                                let full = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                                char::from_u32(full)
                                    .ok_or_else(|| "无效的 Unicode 码点".to_string())?
                            } else if (0xDC00..=0xDFFF).contains(&cp) {
                                return Err("未配对的代理项".to_string());
                            } else {
                                char::from_u32(cp)
                                    .ok_or_else(|| "无效的 Unicode 码点".to_string())?
                            };
                            let mut tmp = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut tmp).as_bytes());
                        }
                        _ => return Err("未知转义".to_string()),
                    }
                }
                0x00..=0x1f => return Err("字符串中有未转义的控制字符".to_string()),
                _ => out.push(c),
            }
        }
        String::from_utf8(out).map_err(|_| "字符串不是有效 UTF-8".to_string())
    }

    fn parse_number_token(&mut self) -> Result<&'a str, String> {
        let start = self.i;
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        let int_start = self.i;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.i += 1;
        }
        if self.i == int_start {
            return Err("无效数字".to_string());
        }
        if self.peek() == Some(b'.') {
            self.i += 1;
            let frac_start = self.i;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.i += 1;
            }
            if self.i == frac_start {
                return Err("无效数字".to_string());
            }
        }
        if matches!(self.peek(), Some(b'e') | Some(b'E')) {
            self.i += 1;
            if matches!(self.peek(), Some(b'+') | Some(b'-')) {
                self.i += 1;
            }
            let exp_start = self.i;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.i += 1;
            }
            if self.i == exp_start {
                return Err("无效数字".to_string());
            }
        }
        std::str::from_utf8(&self.b[start..self.i]).map_err(|_| "无效数字".to_string())
    }

    fn parse_bool(&mut self) -> Result<bool, String> {
        if self
            .b
            .get(self.i..)
            .map_or(false, |s| s.starts_with(b"true"))
        {
            self.i += 4;
            Ok(true)
        } else if self
            .b
            .get(self.i..)
            .map_or(false, |s| s.starts_with(b"false"))
        {
            self.i += 5;
            Ok(false)
        } else {
            Err("期望 true 或 false".to_string())
        }
    }

    fn skip_value(&mut self, depth: usize) -> Result<(), String> {
        if depth > 64 {
            return Err("JSON 嵌套过深".to_string());
        }
        self.skip_ws();
        match self.peek().ok_or_else(|| "JSON 值不完整".to_string())? {
            b'"' => {
                self.parse_string()?;
                Ok(())
            }
            b'{' => {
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
                    self.expect(b':')?;
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            break;
                        }
                        _ => return Err("对象语法错误".to_string()),
                    }
                }
                Ok(())
            }
            b'[' => {
                self.i += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.i += 1;
                    return Ok(());
                }
                loop {
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            break;
                        }
                        _ => return Err("数组语法错误".to_string()),
                    }
                }
                Ok(())
            }
            b't' | b'f' => {
                self.parse_bool()?;
                Ok(())
            }
            b'n' => {
                if self
                    .b
                    .get(self.i..)
                    .map_or(false, |s| s.starts_with(b"null"))
                {
                    self.i += 4;
                    Ok(())
                } else {
                    Err("无法识别的 JSON 值".to_string())
                }
            }
            b'-' | b'0'..=b'9' => {
                self.parse_number_token()?;
                Ok(())
            }
            _ => Err("无法识别的 JSON 值".to_string()),
        }
    }
}

fn parse_request(line: &str) -> Result<Request, String> {
    let mut p = Parser::new(line);
    p.skip_ws();
    p.expect(b'{')?;
    let mut req = Request {
        cmd: String::new(),
        query: String::new(),
        limit: 200,
        offset: 0,
        deep: false,
        all: false,
    };
    let mut seen_cmd = false;
    p.skip_ws();
    if p.peek() == Some(b'}') {
        p.i += 1;
    } else {
        loop {
            p.skip_ws();
            let key = p.parse_string()?;
            p.skip_ws();
            p.expect(b':')?;
            p.skip_ws();
            match key.as_str() {
                "cmd" => {
                    if p.peek() != Some(b'"') {
                        return Err("cmd 必须是字符串".to_string());
                    }
                    req.cmd = p.parse_string()?;
                    seen_cmd = true;
                }
                "query" => {
                    if p.peek() != Some(b'"') {
                        return Err("query 必须是字符串".to_string());
                    }
                    req.query = p.parse_string()?;
                }
                "limit" => {
                    let tok = p.parse_number_token()?;
                    let v: f64 = tok.parse().map_err(|_| "limit 必须是数字".to_string())?;
                    if !v.is_finite() || v < 0.0 {
                        return Err("limit 必须是非负数".to_string());
                    }
                    req.limit = if v < 1.0 {
                        200
                    } else if v > 1_000_000.0 {
                        1_000_000
                    } else {
                        v as usize
                    };
                }
                "offset" => {
                    let tok = p.parse_number_token()?;
                    let v: f64 = tok.parse().map_err(|_| "offset 必须是数字".to_string())?;
                    if !v.is_finite() || v < 0.0 {
                        return Err("offset 必须是非负数".to_string());
                    }
                    req.offset = if v > 1_000_000.0 { 1_000_000 } else { v as usize };
                }
                "deep" => {
                    req.deep = p.parse_bool()?;
                }
                "all" => {
                    req.all = p.parse_bool()?;
                }
                _ => {
                    p.skip_value(0)?;
                }
            }
            p.skip_ws();
            match p.peek() {
                Some(b',') => p.i += 1,
                Some(b'}') => {
                    p.i += 1;
                    break;
                }
                _ => return Err("对象语法错误".to_string()),
            }
        }
    }
    p.skip_ws();
    if p.i != p.b.len() {
        return Err("请求末尾有多余内容".to_string());
    }
    if !seen_cmd {
        return Err("缺少 cmd".to_string());
    }
    Ok(req)
}

pub struct Engine {
    db_path: String,
    index: Option<Index>,
    stamp: Option<IndexStamp>,
    dupe_cache: DupeCache,
}

impl Engine {
    fn new(db_path: String) -> Self {
        Engine {
            db_path,
            index: None,
            stamp: None,
            dupe_cache: DupeCache::default(),
        }
    }

    fn reset(&mut self) {
        self.index = None;
        self.stamp = None;
        self.dupe_cache.clear();
    }

    fn search_response(
        &mut self,
        query: &str,
        limit: usize,
        offset: usize,
        deep: bool,
        all: bool,
    ) -> String {
        let current = file_stamp(&self.db_path);
        if current != self.stamp {
            self.reset();
            match current {
                None => {
                    return error_json(2, &format!("索引不存在：{}", self.db_path));
                }
                Some(stamp) => match Index::open(&self.db_path) {
                    Ok(idx) => {
                        self.index = Some(idx);
                        self.stamp = Some(stamp);
                    }
                    Err(e) => {
                        return error_json(
                            2,
                            &format!("无法打开索引 {}：{}", self.db_path, e),
                        );
                    }
                },
            }
        }
        let idx = match self.index.as_ref() {
            Some(i) => i,
            None => return error_json(2, &format!("索引不存在：{}", self.db_path)),
        };
        let cache = &mut self.dupe_cache;
        let res = std::panic::catch_unwind(AssertUnwindSafe(|| {
            if all {
                execute_search_all(query, offset, deep, idx, cache)
            } else {
                execute_search_offset(query, limit, offset, deep, idx, cache)
            }
        }));
        match res {
            Ok(r) => r.to_json(),
            Err(_) => {
                self.reset();
                error_json(2, "搜索引擎内部错误，已重置索引状态")
            }
        }
    }

    fn recent_response(&mut self, limit: usize) -> String {
        let current = file_stamp(&self.db_path);
        if current != self.stamp {
            self.reset();
            match current {
                None => return error_json(2, &format!("索引不存在：{}", self.db_path)),
                Some(stamp) => match Index::open(&self.db_path) {
                    Ok(idx) => {
                        self.index = Some(idx);
                        self.stamp = Some(stamp);
                    }
                    Err(e) => {
                        return error_json(2, &format!("无法打开索引 {}：{}", self.db_path, e));
                    }
                },
            }
        }
        let idx = match self.index.as_ref() {
            Some(i) => i,
            None => return error_json(2, &format!("索引不存在：{}", self.db_path)),
        };
        let res = std::panic::catch_unwind(AssertUnwindSafe(|| recent_files(limit, idx)));
        match res {
            Ok(r) => r.to_json(),
            Err(_) => {
                self.reset();
                error_json(2, "最近文件查询内部错误，已重置索引状态")
            }
        }
    }

    /// 返回（响应行，是否退出）。
    fn handle_line(&mut self, line: &str) -> (String, bool) {
        let req = match parse_request(line) {
            Ok(r) => r,
            Err(e) => return (error_json(1, &format!("无效请求：{}", e)), false),
        };
        match req.cmd.as_str() {
            "search" => (
                self.search_response(&req.query, req.limit, req.offset, req.deep, req.all),
                false,
            ),
            "recent" => (self.recent_response(req.limit), false),
            "stats" => (
                index::stats_json(&index::stats(&self.db_path)),
                false,
            ),
            "ping" => ("{\"ok\": true}".to_string(), false),
            "shutdown" => ("{\"ok\": true}".to_string(), true),
            other => (
                error_json(1, &format!("未知命令：{}", other)),
                false,
            ),
        }
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn run(db: Option<&str>) -> i32 {
    let dbp = index::db_path(db);
    let mut engine = Engine::new(dbp);
    // 空闲自动退出：helper 不活跃时把引擎的 mmap 页与去重表缓存还给系统。
    // 默认 180 秒；CLINGX_ENGINE_IDLE_SECS=0 关闭（测试可设小值）。
    let idle_secs = std::env::var("CLINGX_ENGINE_IDLE_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(180);
    let last_activity = Arc::new(AtomicU64::new(now_secs()));
    if idle_secs > 0 {
        let last = Arc::clone(&last_activity);
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(1));
            let now = now_secs();
            if now.saturating_sub(last.load(Ordering::Relaxed)) >= idle_secs {
                std::process::exit(0);
            }
        });
    }
    let stdin = io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let stdout = io::stdout();
    let mut writer = BufWriter::new(stdout.lock());
    let mut buf: Vec<u8> = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        while matches!(buf.last(), Some(b'\n') | Some(b'\r')) {
            buf.pop();
        }
        if buf.is_empty() {
            continue;
        }
        last_activity.store(now_secs(), Ordering::Relaxed);
        let (response, stop) = if buf.len() > MAX_LINE_BYTES {
            (error_json(1, "请求过长"), false)
        } else {
            match std::str::from_utf8(&buf) {
                Ok(line) => engine.handle_line(line),
                Err(_) => (error_json(1, "请求不是有效 UTF-8"), false),
            }
        };
        if writer.write_all(response.as_bytes()).is_err() {
            break;
        }
        if writer.write_all(b"\n").is_err() {
            break;
        }
        if writer.flush().is_err() {
            break;
        }
        if stop {
            break;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic_request() {
        let r = parse_request(
            r#"{"cmd":"search","query":"report 中文 \"q\" \\ 😀","limit":50,"deep":true,"all":true}"#,
        )
        .unwrap();
        assert_eq!(r.cmd, "search");
        assert_eq!(r.query, "report 中文 \"q\" \\ 😀");
        assert_eq!(r.limit, 50);
        assert!(r.deep);
        assert!(r.all);
    }

    #[test]
    fn parses_unknown_fields_and_errors() {
        let r = parse_request(r#"{"cmd":"ping","x":{"a":[1,true,null]},"y":-1.5e2}"#).unwrap();
        assert_eq!(r.cmd, "ping");
        assert!(parse_request("").is_err());
        assert!(parse_request("{").is_err());
        assert!(parse_request(r#"{"cmd":1}"#).is_err());
        assert!(parse_request(r#"{"query":"x"}"#).is_err());
        assert!(parse_request(r#"{"cmd":"ping"} trailing"#).is_err());
        assert!(parse_request(r#"{"cmd":"ping","q":"\ud800"}"#).is_err());
    }
}
