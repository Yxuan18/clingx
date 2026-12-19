//! 查询解析：兼容 Windows Everything 的核心语法，并保留 clingx 扩展
//! （[内容]、in:、fuzzy: 等）。与 Python 参考实现 clingx/query.py 语义保持一致。
//!
//! Everything 兼容语法：
//! - 空格 = AND，`|` = OR，`!` = NOT，`<...>` = 分组，`"..."` = 字面短语
//! - 普通词 = 名称子串匹配（大小写不敏感）；含 `*` / `?` 时整名通配
//! - 词里含 `/` 或 `\` = 匹配完整路径（子串；含通配符时整路径通配）
//! - 函数：ext: file: folder: type: size: dm:/dc:/da: regex: dupe:/sizedupe:/unique:
//!   case:/nocase: startwith: endwith: empty: attrib: path: wfn: content: in: fuzzy:
//! - 未支持的 Everything 函数（runcount: nopath: parent: 等）产生警告并永不匹配

use std::env;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use fancy_regex::Regex as FancyRegex;
use regex::{Regex, RegexBuilder};

#[derive(Debug, Clone, Default)]
pub struct ContentGroup {
    pub alternatives: Vec<Vec<String>>,
}

#[derive(Debug, Clone, Copy)]
pub struct SizeRange {
    pub lo: u64,
    pub hi: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
pub struct TimeRange {
    pub lo: f64,
    pub hi: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DupeMode {
    NameSizeTime,
    Name,
    Size,
}

#[derive(Debug, Clone)]
pub enum MatchNode {
    And(Vec<MatchNode>),
    Or(Vec<MatchNode>),
    Not(Box<MatchNode>),
    NameContains(String),
    NameExact(String),
    NameGlob(String),
    NameStartsWith(String),
    NameEndsWith(String),
    Fuzzy(String),
    CaseSensitive(Box<MatchNode>),
    PathContains(String),
    PathGlob(String),
    Ext(Vec<String>),
    FilesOnly,
    DirsOnly,
    Size(SizeRange),
    DateMod(TimeRange),
    DateCreated(TimeRange),
    DateAccessed(TimeRange),
    Regex { re: Regex, on_path: bool },
    RegexFancy { re: FancyRegex, on_path: bool },
    Dupe(DupeMode),
    Unique(DupeMode),
    Empty,
    Attrib { require_dir: Option<bool>, require_hidden: Option<bool> },
    InDirs(Vec<String>),
    Content(usize),
    Never,
}

impl Default for MatchNode {
    fn default() -> Self {
        MatchNode::And(Vec::new())
    }
}

#[derive(Debug, Clone, Default)]
pub struct Query {
    #[allow(dead_code)]
    pub raw: String,
    pub ast: MatchNode,
    pub content_groups: Vec<ContentGroup>,
    pub warnings: Vec<String>,
}

fn is_empty_and(node: &MatchNode) -> bool {
    matches!(node, MatchNode::And(v) if v.is_empty())
}

fn has_name_filter_node(node: &MatchNode) -> bool {
    match node {
        MatchNode::And(c) | MatchNode::Or(c) => c.iter().any(has_name_filter_node),
        MatchNode::Not(c) | MatchNode::CaseSensitive(c) => has_name_filter_node(c),
        MatchNode::Content(_) | MatchNode::InDirs(_) => false,
        _ => true,
    }
}

fn collect_direct_in_dirs(node: &MatchNode, out: &mut Vec<Vec<String>>) {
    match node {
        MatchNode::And(c) => {
            for child in c {
                collect_direct_in_dirs(child, out);
            }
        }
        MatchNode::InDirs(d) => out.push(d.clone()),
        _ => {}
    }
}

fn collect_required_content(node: &MatchNode, out: &mut Vec<usize>) {
    match node {
        MatchNode::And(c) => {
            for child in c {
                collect_required_content(child, out);
            }
        }
        MatchNode::Content(i) => out.push(*i),
        _ => {}
    }
}

impl Query {
    pub fn has_content(&self) -> bool {
        !self.content_groups.is_empty()
    }

    pub fn has_name_filters(&self) -> bool {
        has_name_filter_node(&self.ast)
    }

    /// 顶层 AND 中所有 `in:` 条件的并集（仅用于收窄内容搜索根目录；结果仍由 AST 精确过滤）
    pub fn conjunctive_in_dirs(&self) -> Option<Vec<String>> {
        let mut lists: Vec<Vec<String>> = Vec::new();
        collect_direct_in_dirs(&self.ast, &mut lists);
        if lists.is_empty() {
            return None;
        }
        let mut out: Vec<String> = Vec::new();
        for l in lists {
            for d in l {
                if !out.contains(&d) {
                    out.push(d);
                }
            }
        }
        Some(out)
    }

    /// 顶层 AND 中必需的 Content 下标
    pub fn required_content_indices(&self) -> Vec<usize> {
        let mut out = Vec::new();
        collect_required_content(&self.ast, &mut out);
        out
    }

    /// 顶层 AND 里恰好一个 in: 时返回它的目录列表（用于二分区间优化）
    pub fn single_in_dirs(&self) -> Option<Vec<String>> {
        let mut lists: Vec<Vec<String>> = Vec::new();
        collect_direct_in_dirs(&self.ast, &mut lists);
        if lists.len() == 1 {
            Some(lists.remove(0))
        } else {
            None
        }
    }

    pub fn dupe_modes(&self) -> Vec<DupeMode> {
        fn walk(node: &MatchNode, out: &mut Vec<DupeMode>) {
            match node {
                MatchNode::And(c) | MatchNode::Or(c) => {
                    for child in c {
                        walk(child, out);
                    }
                }
                MatchNode::Not(c) | MatchNode::CaseSensitive(c) => walk(c, out),
                MatchNode::Dupe(m) | MatchNode::Unique(m) => {
                    if !out.contains(m) {
                        out.push(*m);
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        walk(&self.ast, &mut out);
        out
    }

    pub fn needs_times(&self) -> bool {
        fn walk(node: &MatchNode) -> bool {
            match node {
                MatchNode::And(c) | MatchNode::Or(c) => c.iter().any(walk),
                MatchNode::Not(c) | MatchNode::CaseSensitive(c) => walk(c),
                MatchNode::DateCreated(_) | MatchNode::DateAccessed(_) => true,
                _ => false,
            }
        }
        walk(&self.ast)
    }
}

fn dir_alias(lower: &str) -> Option<&'static str> {
    match lower {
        "downloads" | "download" => Some("~/Downloads"),
        "desktop" => Some("~/Desktop"),
        "documents" | "docs" => Some("~/Documents"),
        "pictures" => Some("~/Pictures"),
        "music" => Some("~/Music"),
        "movies" => Some("~/Movies"),
        "home" => Some("~"),
        "applications" | "apps" => Some("/Applications"),
        "library" => Some("~/Library"),
        _ => None,
    }
}

pub fn unquote(token: &str) -> &str {
    if token.len() >= 2 && token.starts_with('"') && token.ends_with('"') {
        &token[1..token.len() - 1]
    } else if token.len() >= 2 && token.starts_with('\'') && token.ends_with('\'') {
        &token[1..token.len() - 1]
    } else {
        token
    }
}

enum Tok {
    Word(String),
    Quoted(String),
    Bracket(String),
    GroupOpen,
    GroupClose,
    Or,
    Not,
}

fn token_allows_angle(chars: &[char], start: usize) -> bool {
    let n = chars.len();
    let mut k = start;
    loop {
        let mut name = String::new();
        while k < n && name.len() < 12 && chars[k].is_ascii_alphanumeric() {
            name.push(chars[k]);
            k += 1;
        }
        if k >= n || chars[k] != ':' {
            return false;
        }
        let lower = name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "size" | "dm" | "datemodified" | "dc" | "datecreated" | "da" | "dateaccessed"
                | "regex" | "path" | "wfn" | "startwith" | "endwith"
        ) {
            return true;
        }
        if matches!(lower.as_str(), "case" | "nocase") {
            k += 1;
            continue;
        }
        return false;
    }
}

fn tokenize(text: &str) -> Vec<Tok> {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < n {
        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        match ch {
            '|' => {
                out.push(Tok::Or);
                i += 1;
                continue;
            }
            '<' => {
                out.push(Tok::GroupOpen);
                i += 1;
                continue;
            }
            '>' => {
                out.push(Tok::GroupClose);
                i += 1;
                continue;
            }
            '!' => {
                out.push(Tok::Not);
                i += 1;
                continue;
            }
            '[' => {
                let mut j = i + 1;
                let mut in_quotes = false;
                while j < n {
                    if chars[j] == '"' {
                        in_quotes = !in_quotes;
                    } else if chars[j] == ']' && !in_quotes {
                        break;
                    }
                    j += 1;
                }
                let inner: String = chars[i + 1..j].iter().collect();
                out.push(Tok::Bracket(inner));
                i = if j < n { j + 1 } else { n };
                continue;
            }
            '"' => {
                let mut j = i + 1;
                let mut buf = String::new();
                while j < n && chars[j] != '"' {
                    buf.push(chars[j]);
                    j += 1;
                }
                out.push(Tok::Quoted(buf));
                i = if j < n { j + 1 } else { n };
                continue;
            }
            _ => {}
        }
        // 普通词：遇到空白或 < > | 结束；引号内空白保留，引号本身留在词里。
        // size:/dm:/datemodified: 的参数允许以 < > 开头（比较符），不当作分组符。
        let allow_angle = token_allows_angle(&chars, i);
        let mut buf = String::new();
        let mut in_quotes = false;
        while i < n {
            let c = chars[i];
            if c == '"' {
                in_quotes = !in_quotes;
                buf.push(c);
                i += 1;
                continue;
            }
            if !in_quotes {
                if c.is_whitespace() || c == '|' {
                    break;
                }
                if c == '<' || c == '>' {
                    if !allow_angle {
                        break;
                    }
                    if c == '>' {
                        let closes_group = match chars.get(i + 1) {
                            None => true,
                            Some(next) => {
                                next.is_whitespace() || *next == '|' || *next == '<' || *next == '>'
                            }
                        };
                        if closes_group {
                            break;
                        }
                    }
                }
            }
            buf.push(c);
            i += 1;
        }
        if !buf.is_empty() {
            out.push(Tok::Word(buf));
        } else {
            i += 1;
        }
    }
    out
}

fn split_alternatives(inner: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut buf = String::new();
    let mut in_quotes = false;
    for ch in inner.chars() {
        if ch == '"' {
            in_quotes = !in_quotes;
        }
        if ch == '|' && !in_quotes {
            parts.push(std::mem::take(&mut buf));
        } else {
            buf.push(ch);
        }
    }
    parts.push(buf);
    parts
}

fn parse_content_terms(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut i = 0usize;
    let mut terms = Vec::new();
    while i < n {
        while i < n && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= n {
            break;
        }
        if chars[i] == '"' {
            let mut j = i + 1;
            let mut buf = String::new();
            while j < n && chars[j] != '"' {
                buf.push(chars[j]);
                j += 1;
            }
            if !buf.is_empty() {
                terms.push(buf);
            }
            i = if j < n { j + 1 } else { n };
            continue;
        }
        let mut buf = String::new();
        while i < n && !chars[i].is_whitespace() {
            buf.push(chars[i]);
            i += 1;
        }
        let w = unquote(&buf);
        if !w.is_empty() {
            terms.push(w.to_string());
        }
    }
    terms
}

fn home_dir() -> String {
    env::var("HOME").unwrap_or_else(|_| "~".to_string())
}

/// 词法规范化路径（等价于 Python os.path.normpath）。
pub fn normalize_path(p: &str) -> String {
    let absolute = p.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for comp in p.split('/') {
        match comp {
            "" | "." => {}
            ".." => {
                if let Some(&last) = parts.last() {
                    if last != ".." {
                        parts.pop();
                        continue;
                    }
                }
                if !absolute {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    if absolute {
        format!("/{}", joined)
    } else if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

pub fn expand_dir(value: &str) -> String {
    let mut value = unquote(value.trim()).to_string();
    let lowered = value.to_lowercase();
    if let Some(alias) = dir_alias(&lowered) {
        value = alias.to_string();
    }
    if value == "~" {
        value = home_dir();
    } else if let Some(rest) = value.strip_prefix("~/") {
        value = format!("{}/{}", home_dir(), rest);
    }
    let p = PathBuf::from(&value);
    let abs = if p.is_absolute() {
        p
    } else {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(p)
    };
    normalize_path(&abs.to_string_lossy())
}

// MARK: - 通配符与模糊匹配

fn glob_match_ascii(p: &[u8], t: &[u8], fold: bool) -> bool {
    let mut pi = 0usize;
    let mut ti = 0usize;
    let mut star: Option<usize> = None;
    let mut mark = 0usize;
    while ti < t.len() {
        let eq = pi < p.len()
            && p[pi] != b'*'
            && (p[pi] == b'?'
                || if fold {
                    p[pi].to_ascii_lowercase() == t[ti].to_ascii_lowercase()
                } else {
                    p[pi] == t[ti]
                });
        if eq {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = Some(pi);
            pi += 1;
            mark = ti;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

/// Everything 风格通配符：`*` 任意字符序列，`?` 任意单个字符，整串锚定。
pub fn glob_match(pattern: &str, text: &str) -> bool {
    if pattern.is_ascii() && text.is_ascii() {
        return glob_match_ascii(pattern.as_bytes(), text.as_bytes(), false);
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut mark = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            pi += 1;
            mark = ti;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// 大小写不敏感通配（用于路径：text 可能含大写，pattern 已 lower）。
pub fn glob_match_ci(pattern: &str, text: &str) -> bool {
    if pattern.is_ascii() && text.is_ascii() {
        return glob_match_ascii(pattern.as_bytes(), text.as_bytes(), true);
    }
    glob_match(pattern, &text.to_lowercase())
}

/// 子序列模糊匹配（clingx 扩展 fuzzy:）：term 的字符按顺序出现在 name_lower 中。
#[inline]
pub fn fuzzy_match(term: &str, name_lower: &str) -> bool {
    if term.is_empty() {
        return true;
    }
    if term.is_ascii() {
        let t = term.as_bytes();
        let mut j = 0usize;
        for &b in name_lower.as_bytes() {
            if b == t[j] {
                j += 1;
                if j == t.len() {
                    return true;
                }
            }
        }
        false
    } else {
        let mut it = name_lower.chars();
        for ch in term.chars() {
            let mut found = false;
            for x in it.by_ref() {
                if x == ch {
                    found = true;
                    break;
                }
            }
            if !found {
                return false;
            }
        }
        true
    }
}

// MARK: - size: / dm: 解析

fn parse_size_value(s: &str) -> Option<f64> {
    let s = s.trim().to_lowercase();
    if s.is_empty() {
        return None;
    }
    let mut num = String::new();
    let mut unit = String::new();
    for ch in s.chars() {
        if (ch.is_ascii_digit() || ch == '.') && unit.is_empty() {
            num.push(ch);
        } else {
            unit.push(ch);
        }
    }
    let v: f64 = num.parse().ok()?;
    let mult = match unit.trim() {
        "" | "b" => 1.0,
        "kb" | "k" => 1024.0,
        "mb" | "m" => 1_048_576.0,
        "gb" | "g" => 1_073_741_824.0,
        "tb" | "t" => 1_099_511_627_776.0,
        _ => return None,
    };
    Some(v * mult)
}

fn size_to_bytes(v: f64) -> u64 {
    if v.is_nan() || v <= 0.0 {
        0
    } else if v >= u64::MAX as f64 {
        u64::MAX
    } else {
        v.floor() as u64
    }
}

fn parse_size(arg: &str) -> Option<SizeRange> {
    let s = arg.trim().to_lowercase();
    if s.is_empty() {
        return None;
    }
    if let Some(pos) = s.find("..") {
        let a = parse_size_value(&s[..pos])?;
        let b = parse_size_value(&s[pos + 2..])?;
        let lo = size_to_bytes(a);
        let hi_b = size_to_bytes(b);
        let hi = if hi_b == u64::MAX { None } else { Some(hi_b + 1) };
        return Some(SizeRange { lo, hi });
    }
    let (op, rest) = if let Some(r) = s.strip_prefix(">=") {
        (">=", r)
    } else if let Some(r) = s.strip_prefix("<=") {
        ("<=", r)
    } else if let Some(r) = s.strip_prefix('>') {
        (">", r)
    } else if let Some(r) = s.strip_prefix('<') {
        ("<", r)
    } else if let Some(r) = s.strip_prefix('=') {
        ("=", r)
    } else {
        ("", s.as_str())
    };
    let v = size_to_bytes(parse_size_value(rest)?);
    let (lo, hi) = match op {
        "" | "=" => (v, Some(v.saturating_add(1))),
        ">=" => (v, None),
        ">" => (v.saturating_add(1), None),
        "<" => (0, Some(v)),
        "<=" => (0, Some(v.saturating_add(1))),
        _ => return None,
    };
    Some(SizeRange { lo, hi })
}

#[repr(C)]
struct Tm {
    tm_sec: i32,
    tm_min: i32,
    tm_hour: i32,
    tm_mday: i32,
    tm_mon: i32,
    tm_year: i32,
    tm_wday: i32,
    tm_yday: i32,
    tm_isdst: i32,
    tm_gmtoff: i64,
    tm_zone: *const i8,
}

extern "C" {
    fn localtime_r(timep: *const i64, result: *mut Tm) -> *mut Tm;
    fn mktime(tm: *mut Tm) -> i64;
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn make_ts(y: i32, mon0: i32, day: i32, hour: i32, min: i32, sec: i32) -> i64 {
    let mut tm = Tm {
        tm_sec: sec,
        tm_min: min,
        tm_hour: hour,
        tm_mday: day,
        tm_mon: mon0,
        tm_year: y - 1900,
        tm_wday: 0,
        tm_yday: 0,
        tm_isdst: -1,
        tm_gmtoff: 0,
        tm_zone: std::ptr::null(),
    };
    unsafe { mktime(&mut tm) as i64 }
}

fn local_parts(ts: i64) -> (i32, i32, i32, i32) {
    let mut tm: Tm = unsafe { std::mem::zeroed() };
    unsafe {
        localtime_r(&ts, &mut tm);
    }
    (tm.tm_year + 1900, tm.tm_mon, tm.tm_mday, tm.tm_wday)
}

fn day_range(y: i32, mon0: i32, day: i32) -> Option<(f64, f64)> {
    let start = make_ts(y, mon0, day, 0, 0, 0);
    let (yy, mm, dd, _) = local_parts(start);
    if yy != y || mm != mon0 || dd != day {
        return None;
    }
    let end = make_ts(y, mon0, day + 1, 0, 0, 0);
    if end <= start {
        return None;
    }
    Some((start as f64, end as f64))
}

fn parse_date_spec(spec: &str, now: i64) -> Option<(f64, f64)> {
    let (y, mon, day, wday) = local_parts(now);
    match spec {
        "today" => Some((make_ts(y, mon, day, 0, 0, 0) as f64, make_ts(y, mon, day + 1, 0, 0, 0) as f64)),
        "yesterday" => Some((make_ts(y, mon, day - 1, 0, 0, 0) as f64, make_ts(y, mon, day, 0, 0, 0) as f64)),
        "thisweek" => {
            let since_mon = (wday + 6) % 7;
            Some((
                make_ts(y, mon, day - since_mon, 0, 0, 0) as f64,
                make_ts(y, mon, day - since_mon + 7, 0, 0, 0) as f64,
            ))
        }
        "lastweek" => {
            let since_mon = (wday + 6) % 7;
            Some((
                make_ts(y, mon, day - since_mon - 7, 0, 0, 0) as f64,
                make_ts(y, mon, day - since_mon, 0, 0, 0) as f64,
            ))
        }
        "thismonth" => Some((make_ts(y, mon, 1, 0, 0, 0) as f64, make_ts(y, mon + 1, 1, 0, 0, 0) as f64)),
        "lastmonth" => Some((make_ts(y, mon - 1, 1, 0, 0, 0) as f64, make_ts(y, mon, 1, 0, 0, 0) as f64)),
        "thisyear" => Some((make_ts(y, 0, 1, 0, 0, 0) as f64, make_ts(y + 1, 0, 1, 0, 0, 0) as f64)),
        "lastyear" => Some((make_ts(y - 1, 0, 1, 0, 0, 0) as f64, make_ts(y, 0, 1, 0, 0, 0) as f64)),
        _ => {
            let nums: Vec<&str> = spec.split(|c| c == '-' || c == '/' || c == '.').collect();
            if nums.len() == 1 {
                let yy: i32 = nums[0].parse().ok()?;
                if yy < 1900 || yy > 9999 {
                    return None;
                }
                return Some((make_ts(yy, 0, 1, 0, 0, 0) as f64, make_ts(yy + 1, 0, 1, 0, 0, 0) as f64));
            }
            if nums.len() == 2 {
                let yy: i32 = nums[0].parse().ok()?;
                let mm: i32 = nums[1].parse().ok()?;
                if yy < 1900 || yy > 9999 || mm < 1 || mm > 12 {
                    return None;
                }
                return Some((
                    make_ts(yy, mm - 1, 1, 0, 0, 0) as f64,
                    make_ts(yy, mm, 1, 0, 0, 0) as f64,
                ));
            }
            if nums.len() == 3 {
                let yy: i32 = nums[0].parse().ok()?;
                let mm: i32 = nums[1].parse().ok()?;
                let dd: i32 = nums[2].parse().ok()?;
                if yy < 1900 || yy > 9999 || mm < 1 || mm > 12 || dd < 1 || dd > 31 {
                    return None;
                }
                return day_range(yy, mm - 1, dd);
            }
            None
        }
    }
}

fn parse_date(arg: &str) -> Option<TimeRange> {
    let s = arg.trim().to_lowercase();
    if s.is_empty() {
        return None;
    }
    let (op, rest) = if let Some(r) = s.strip_prefix(">=") {
        (">=", r)
    } else if let Some(r) = s.strip_prefix("<=") {
        ("<=", r)
    } else if let Some(r) = s.strip_prefix('>') {
        (">", r)
    } else if let Some(r) = s.strip_prefix('<') {
        ("<", r)
    } else if let Some(r) = s.strip_prefix('=') {
        ("=", r)
    } else {
        ("", s.as_str())
    };
    let (start, end) = parse_date_spec(rest.trim(), now_secs())?;
    let inf = f64::INFINITY;
    let (lo, hi) = match op {
        "" | "=" => (start, end),
        ">" => (end, inf),
        ">=" => (start, inf),
        "<" => (f64::NEG_INFINITY, start),
        "<=" => (f64::NEG_INFINITY, end),
        _ => return None,
    };
    Some(TimeRange { lo, hi })
}

// MARK: - 词项与函数解析

fn add_extension(list: &mut Vec<String>, value: &str) {
    let value = unquote(value);
    for part in value.split(|c| c == ';' || c == ',') {
        let part = part.trim().trim_start_matches('.').to_lowercase();
        if !part.is_empty() && !list.contains(&part) {
            list.push(part);
        }
    }
}

fn normalize_path_term(text: &str) -> String {
    text.replace('\\', "/").to_lowercase()
}

fn has_wildcard(s: &str) -> bool {
    s.contains('*') || s.contains('?')
}

fn path_glob_pattern(normalized_lower: &str) -> String {
    if normalized_lower.starts_with('/') || normalized_lower.starts_with('*') || normalized_lower.starts_with('?') {
        normalized_lower.to_string()
    } else {
        format!("*{}", normalized_lower)
    }
}

fn apply_case(node: MatchNode, case_sensitive: bool) -> MatchNode {
    if case_sensitive && !is_empty_and(&node) {
        MatchNode::CaseSensitive(Box::new(node))
    } else {
        node
    }
}

fn classify_term(raw_in: &str, allow_wildcards: bool, case_sensitive: bool) -> MatchNode {
    let raw = unquote(raw_in);
    if raw.is_empty() {
        return MatchNode::And(Vec::new());
    }
    let node = if raw.contains('/') || raw.contains('\\') {
        let norm = if case_sensitive {
            raw.replace('\\', "/")
        } else {
            normalize_path_term(raw)
        };
        if allow_wildcards && has_wildcard(&norm) {
            MatchNode::PathGlob(path_glob_pattern(&norm))
        } else {
            MatchNode::PathContains(norm)
        }
    } else if allow_wildcards && has_wildcard(raw) {
        let pat = if case_sensitive {
            raw.to_string()
        } else {
            raw.to_lowercase()
        };
        MatchNode::NameGlob(pat)
    } else {
        let text = if case_sensitive {
            raw.to_string()
        } else {
            raw.to_lowercase()
        };
        MatchNode::NameContains(text)
    };
    apply_case(node, case_sensitive)
}

fn arg_is_quoted(arg: &str) -> bool {
    let a = arg.trim();
    a.len() >= 2 && a.starts_with('"') && a.ends_with('"')
}

fn arg_term(arg: &str, case_sensitive: bool) -> MatchNode {
    if arg_is_quoted(arg) {
        classify_term(arg, false, case_sensitive)
    } else {
        classify_term(arg, true, case_sensitive)
    }
}

const UNSUPPORTED_FUNCS: &[&str] = &[
    "runcount", "nopath", "parent", "child", "depth", "len",
];

fn known_func(prefix: &str) -> bool {
    matches!(
        prefix,
        "ext" | "file" | "files" | "folder" | "folders" | "type" | "size"
            | "dm" | "datemodified" | "dc" | "datecreated" | "da" | "dateaccessed"
            | "path" | "wfn" | "content" | "in" | "fuzzy"
            | "regex" | "dupe" | "sizedupe"
            | "case" | "nocase" | "unique" | "distinct" | "empty" | "attrib"
            | "startwith" | "endwith"
    ) || UNSUPPORTED_FUNCS.contains(&prefix)
}

fn parse_attrib(arg: &str) -> Option<(Option<bool>, Option<bool>)> {
    let mut require_dir: Option<bool> = None;
    let mut require_hidden: Option<bool> = None;
    let mut neg = false;
    let mut saw = false;
    for ch in arg.trim().to_lowercase().chars() {
        match ch {
            ' ' | ',' | ';' => {
                neg = false;
            }
            '!' | '-' => {
                neg = !neg;
            }
            'd' => {
                require_dir = Some(!neg);
                saw = true;
                neg = false;
            }
            'h' => {
                require_hidden = Some(!neg);
                saw = true;
                neg = false;
            }
            _ => return None,
        }
    }
    if saw {
        Some((require_dir, require_hidden))
    } else {
        None
    }
}

struct Parser<'a> {
    toks: Vec<Tok>,
    pos: usize,
    query: &'a mut Query,
    case_sensitive: bool,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn next(&mut self) -> Option<Tok> {
        let tok = match self.toks.get(self.pos) {
            None => return None,
            Some(Tok::Word(s)) => Tok::Word(s.clone()),
            Some(Tok::Quoted(s)) => Tok::Quoted(s.clone()),
            Some(Tok::Bracket(s)) => Tok::Bracket(s.clone()),
            Some(Tok::GroupOpen) => Tok::GroupOpen,
            Some(Tok::GroupClose) => Tok::GroupClose,
            Some(Tok::Or) => Tok::Or,
            Some(Tok::Not) => Tok::Not,
        };
        self.pos += 1;
        Some(tok)
    }

    fn warn(&mut self, msg: String) {
        if !self.query.warnings.contains(&msg) {
            self.query.warnings.push(msg);
        }
    }

    fn parse_or(&mut self) -> MatchNode {
        let mut branches: Vec<MatchNode> = Vec::new();
        loop {
            let b = self.parse_and();
            if !is_empty_and(&b) {
                branches.push(b);
            }
            if matches!(self.peek(), Some(Tok::Or)) {
                self.pos += 1;
                continue;
            }
            break;
        }
        match branches.len() {
            0 => MatchNode::And(Vec::new()),
            1 => branches.pop().unwrap(),
            _ => MatchNode::Or(branches),
        }
    }

    fn parse_and(&mut self) -> MatchNode {
        let mut items: Vec<MatchNode> = Vec::new();
        loop {
            match self.peek() {
                None | Some(Tok::Or) | Some(Tok::GroupClose) => break,
                Some(Tok::Not) => {
                    let n = self.parse_unary();
                    if !is_empty_and(&n) {
                        items.push(n);
                    }
                }
                _ => {
                    let n = self.parse_primary();
                    if !is_empty_and(&n) {
                        items.push(n);
                    }
                }
            }
        }
        match items.len() {
            0 => MatchNode::And(Vec::new()),
            1 => items.pop().unwrap(),
            _ => MatchNode::And(items),
        }
    }

    fn parse_unary(&mut self) -> MatchNode {
        if matches!(self.peek(), Some(Tok::Not)) {
            self.pos += 1;
            let inner = self.parse_unary();
            MatchNode::Not(Box::new(inner))
        } else {
            self.parse_primary()
        }
    }

    fn parse_primary(&mut self) -> MatchNode {
        match self.next() {
            Some(Tok::Quoted(s)) => classify_term(&s, false, self.case_sensitive),
            Some(Tok::Word(w)) => self.word_node(&w),
            Some(Tok::Bracket(inner)) => self.bracket_node(&inner),
            Some(Tok::GroupOpen) => {
                let node = self.parse_or();
                if matches!(self.peek(), Some(Tok::GroupClose)) {
                    self.pos += 1;
                }
                node
            }
            Some(Tok::Not) => {
                let inner = self.parse_unary();
                MatchNode::Not(Box::new(inner))
            }
            Some(Tok::GroupClose) | Some(Tok::Or) => MatchNode::And(Vec::new()),
            None => MatchNode::And(Vec::new()),
        }
    }

    fn bracket_node(&mut self, inner: &str) -> MatchNode {
        let inner = inner.trim();
        if inner.is_empty() {
            return MatchNode::And(Vec::new());
        }
        let (neg, body) = if let Some(rest) = inner.strip_prefix('!') {
            (true, rest.trim())
        } else {
            (false, inner)
        };
        let alts: Vec<Vec<String>> = if neg {
            parse_content_terms(body)
                .into_iter()
                .map(|t| vec![t])
                .collect()
        } else {
            let mut out: Vec<Vec<String>> = Vec::new();
            for part in split_alternatives(body) {
                let terms = parse_content_terms(part.trim());
                if !terms.is_empty() {
                    out.push(terms);
                }
            }
            out
        };
        if alts.is_empty() {
            return MatchNode::And(Vec::new());
        }
        let idx = self.query.content_groups.len();
        self.query.content_groups.push(ContentGroup { alternatives: alts });
        let node = MatchNode::Content(idx);
        if neg {
            MatchNode::Not(Box::new(node))
        } else {
            node
        }
    }

    fn word_node(&mut self, w: &str) -> MatchNode {
        if let Some(rest) = w.strip_prefix('\'') {
            if rest.is_empty() {
                return MatchNode::And(Vec::new());
            }
            let term = if self.case_sensitive {
                rest.to_string()
            } else {
                rest.to_lowercase()
            };
            return apply_case(MatchNode::NameContains(term), self.case_sensitive);
        }
        let colon = match w.find(':') {
            Some(c) if c > 0 => c,
            _ => return classify_term(w, true, self.case_sensitive),
        };
        let prefix = w[..colon].to_lowercase();
        if !known_func(&prefix) {
            return classify_term(w, true, self.case_sensitive);
        }
        let arg = &w[colon + 1..];
        match prefix.as_str() {
            "case" | "nocase" => {
                let cs = prefix == "case";
                self.case_sensitive = cs;
                if arg.is_empty() {
                    MatchNode::And(Vec::new())
                } else if let Some(c) = arg.find(':') {
                    let sub = arg[..c].to_lowercase();
                    if c > 0 && known_func(&sub) {
                        self.word_node(arg)
                    } else {
                        classify_term(arg, true, cs)
                    }
                } else {
                    classify_term(arg, true, cs)
                }
            }
            "startwith" | "endwith" => {
                let a = unquote(arg);
                if a.is_empty() {
                    return MatchNode::And(Vec::new());
                }
                let text = if self.case_sensitive {
                    a.to_string()
                } else {
                    a.to_lowercase()
                };
                let node = if prefix == "startwith" {
                    MatchNode::NameStartsWith(text)
                } else {
                    MatchNode::NameEndsWith(text)
                };
                apply_case(node, self.case_sensitive)
            }
            "in" => {
                let mut dirs: Vec<String> = Vec::new();
                for part in unquote(arg).split(',') {
                    if !part.trim().is_empty() {
                        dirs.push(expand_dir(part));
                    }
                }
                if dirs.is_empty() {
                    MatchNode::And(Vec::new())
                } else {
                    MatchNode::InDirs(dirs)
                }
            }
            "ext" => {
                let mut exts: Vec<String> = Vec::new();
                add_extension(&mut exts, arg);
                if exts.is_empty() {
                    MatchNode::And(Vec::new())
                } else {
                    MatchNode::Ext(exts)
                }
            }
            "content" => {
                let term = unquote(arg).to_lowercase();
                if term.is_empty() {
                    return MatchNode::And(Vec::new());
                }
                let idx = self.query.content_groups.len();
                self.query.content_groups.push(ContentGroup {
                    alternatives: vec![vec![term]],
                });
                MatchNode::Content(idx)
            }
            "folder" | "folders" => {
                let mut items = vec![MatchNode::DirsOnly];
                if !arg.is_empty() {
                    let n = arg_term(arg, self.case_sensitive);
                    if !is_empty_and(&n) {
                        items.push(n);
                    }
                }
                MatchNode::And(items)
            }
            "file" | "files" => {
                let mut items = vec![MatchNode::FilesOnly];
                if !arg.is_empty() {
                    let n = arg_term(arg, self.case_sensitive);
                    if !is_empty_and(&n) {
                        items.push(n);
                    }
                }
                MatchNode::And(items)
            }
            "type" => {
                match unquote(arg).to_lowercase().as_str() {
                    "file" | "files" => MatchNode::FilesOnly,
                    "folder" | "folders" => MatchNode::DirsOnly,
                    _ => {
                        self.warn(format!("不支持的 type: {}（仅支持 file / folder）", arg));
                        MatchNode::Never
                    }
                }
            }
            "path" => {
                let a = unquote(arg);
                if a.is_empty() {
                    return MatchNode::And(Vec::new());
                }
                let norm = if self.case_sensitive {
                    a.replace('\\', "/")
                } else {
                    normalize_path_term(a)
                };
                let node = if has_wildcard(&norm) {
                    MatchNode::PathGlob(path_glob_pattern(&norm))
                } else {
                    MatchNode::PathContains(norm)
                };
                apply_case(node, self.case_sensitive)
            }
            "wfn" => {
                let a = if self.case_sensitive {
                    unquote(arg).to_string()
                } else {
                    unquote(arg).to_lowercase()
                };
                if a.is_empty() {
                    return MatchNode::And(Vec::new());
                }
                let node = if has_wildcard(&a) {
                    MatchNode::NameGlob(a)
                } else {
                    MatchNode::NameExact(a)
                };
                apply_case(node, self.case_sensitive)
            }
            "fuzzy" => {
                let a = if self.case_sensitive {
                    unquote(arg).to_string()
                } else {
                    unquote(arg).to_lowercase()
                };
                if a.is_empty() {
                    return MatchNode::And(Vec::new());
                }
                apply_case(MatchNode::Fuzzy(a), self.case_sensitive)
            }
            "size" => match parse_size(unquote(arg)) {
                Some(r) => MatchNode::Size(r),
                None => {
                    self.warn(format!("无法解析 size: {}", arg));
                    MatchNode::Never
                }
            },
            "dm" | "datemodified" => match parse_date(unquote(arg)) {
                Some(r) => MatchNode::DateMod(r),
                None => {
                    self.warn(format!("无法解析日期函数 {}: {}", prefix, arg));
                    MatchNode::Never
                }
            },
            "dc" | "datecreated" => match parse_date(unquote(arg)) {
                Some(r) => MatchNode::DateCreated(r),
                None => {
                    self.warn(format!("无法解析日期函数 {}: {}", prefix, arg));
                    MatchNode::Never
                }
            },
            "da" | "dateaccessed" => match parse_date(unquote(arg)) {
                Some(r) => MatchNode::DateAccessed(r),
                None => {
                    self.warn(format!("无法解析日期函数 {}: {}", prefix, arg));
                    MatchNode::Never
                }
            },
            "regex" => {
                let pat = unquote(arg);
                if pat.is_empty() {
                    return MatchNode::And(Vec::new());
                }
                let ci = !self.case_sensitive;
                match RegexBuilder::new(pat).case_insensitive(ci).build() {
                    Ok(re) => {
                        let node = MatchNode::Regex {
                            re,
                            on_path: pat.contains('/'),
                        };
                        apply_case(node, self.case_sensitive)
                    }
                    Err(_) => match fancy_regex::RegexBuilder::new(pat)
                        .case_insensitive(ci)
                        .build()
                    {
                        Ok(re) => {
                            let node = MatchNode::RegexFancy {
                                re,
                                on_path: pat.contains('/'),
                            };
                            apply_case(node, self.case_sensitive)
                        }
                        Err(_) => {
                            self.warn(format!("无法解析 regex: {}", pat));
                            MatchNode::Never
                        }
                    },
                }
            }
            "dupe" => {
                let a = unquote(arg).trim().to_lowercase();
                match a.as_str() {
                    "" => MatchNode::Dupe(DupeMode::NameSizeTime),
                    "name" => MatchNode::Dupe(DupeMode::Name),
                    "size" => MatchNode::Dupe(DupeMode::Size),
                    _ => {
                        self.warn(format!("不支持的 dupe: 参数 {}（支持 name / size）", a));
                        MatchNode::Never
                    }
                }
            }
            "unique" | "distinct" => {
                let a = unquote(arg).trim().to_lowercase();
                match a.as_str() {
                    "" => MatchNode::Unique(DupeMode::NameSizeTime),
                    "name" => MatchNode::Unique(DupeMode::Name),
                    "size" => MatchNode::Unique(DupeMode::Size),
                    _ => {
                        self.warn(format!("不支持的 {}: 参数 {}（支持 name / size）", prefix, a));
                        MatchNode::Never
                    }
                }
            }
            "empty" => MatchNode::Empty,
            "attrib" => match parse_attrib(arg) {
                Some((require_dir, require_hidden)) => MatchNode::Attrib {
                    require_dir,
                    require_hidden,
                },
                None => {
                    self.warn(format!("不支持的 attrib: {}（支持 d / h，可用 ! 取反）", arg));
                    MatchNode::Never
                }
            },
            "sizedupe" => MatchNode::Dupe(DupeMode::Size),
            other => {
                self.warn(format!("不支持函数 {}:", other));
                MatchNode::Never
            }
        }
    }
}

pub fn parse_query(text: &str) -> Query {
    let toks = tokenize(text);
    let mut query = Query {
        raw: text.to_string(),
        ast: MatchNode::And(Vec::new()),
        content_groups: Vec::new(),
        warnings: Vec::new(),
    };
    if toks.is_empty() {
        return query;
    }
    let mut p = Parser {
        toks,
        pos: 0,
        query: &mut query,
        case_sensitive: false,
    };
    let mut ast = p.parse_or();
    while p.pos < p.toks.len() {
        if matches!(p.toks[p.pos], Tok::GroupClose) {
            p.pos += 1;
            continue;
        }
        let extra = p.parse_or();
        if !is_empty_and(&extra) {
            ast = match ast {
                MatchNode::And(mut v) => {
                    v.push(extra);
                    MatchNode::And(v)
                }
                other => MatchNode::And(vec![other, extra]),
            };
        }
    }
    query.ast = ast;
    query
}
