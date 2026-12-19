//! 搜索入口：Everything 兼容的 AST 求值 + 紧凑索引扫描 + 内容过滤（Spotlight / ripgrep）。

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::time::Instant;

use crate::content;
use crate::index::{db_path, Index};
use crate::json;
use crate::query::{fuzzy_match, glob_match, glob_match_ci, parse_query, DupeMode, MatchNode, Query};

pub struct ResultRow {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime: f64,
}

pub struct SearchResult {
    pub query: String,
    pub count: usize,
    /// 匹配总数（可能大于 count；count 是本次 limit 截断后返回的条数）。
    pub total: usize,
    pub elapsed_ms: f64,
    pub results: Vec<ResultRow>,
    pub warnings: Vec<String>,
}

pub enum SearchError {
    IndexMissing(String),
    IndexOpen(String),
}

impl SearchResult {
    pub fn to_json(&self) -> String {
        let mut out = String::new();
        out.push_str("{\"query\": ");
        out.push_str(&json::quote(&self.query));
        out.push_str(", \"count\": ");
        out.push_str(&self.count.to_string());
        out.push_str(", \"total\": ");
        out.push_str(&self.total.to_string());
        out.push_str(", \"elapsedMs\": ");
        out.push_str(&json::fmt_f64(self.elapsed_ms));
        if !self.warnings.is_empty() {
            out.push_str(", \"warnings\": [");
            for (i, w) in self.warnings.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&json::quote(w));
            }
            out.push(']');
        }
        out.push_str(", \"results\": [");
        for (i, r) in self.results.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            out.push_str("{\"path\": ");
            out.push_str(&json::quote(&r.path));
            out.push_str(", \"name\": ");
            out.push_str(&json::quote(&r.name));
            out.push_str(", \"is_dir\": ");
            out.push_str(if r.is_dir { "true" } else { "false" });
            out.push_str(", \"size\": ");
            out.push_str(&r.size.to_string());
            out.push_str(", \"mtime\": ");
            out.push_str(&json::fmt_f64(r.mtime));
            out.push('}');
        }
        out.push_str("]}");
        out
    }
}

fn normalize_one(p: &str) -> String {
    match p.strip_prefix("/System/Volumes/Data/") {
        Some(rest) => format!("/{}", rest),
        None => p.to_string(),
    }
}

fn normalize_set(set: &mut HashSet<String>) {
    if !set.iter().any(|p| p.starts_with("/System/Volumes/Data/")) {
        return;
    }
    let normalized: HashSet<String> = set.iter().map(|p| normalize_one(p)).collect();
    *set = normalized;
}

fn ext_matches(name_lower_bytes: &[u8], exts: &[String]) -> bool {
    let pos = match name_lower_bytes.iter().rposition(|&b| b == b'.') {
        Some(p) => p,
        None => return false,
    };
    if pos == 0 || pos + 1 >= name_lower_bytes.len() {
        return false;
    }
    let ext = &name_lower_bytes[pos + 1..];
    exts.iter().any(|e| e.as_bytes() == ext)
}

fn in_dirs_match(path: &str, dirs: &[String]) -> bool {
    if dirs.is_empty() {
        return true;
    }
    for d in dirs {
        if d == "/" {
            return true;
        }
        if path.starts_with(d.as_str()) && path.as_bytes().get(d.len()) == Some(&b'/') {
            return true;
        }
    }
    false
}

fn fuzzy_match_case_sensitive(term: &str, text: &str) -> bool {
    let mut it = text.chars();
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

fn path_is_hidden(p: &str) -> bool {
    p.split('/').any(|c| {
        !c.is_empty() && c != "." && c != ".." && c.starts_with('.')
    })
}

fn dupe_count(ctx: &EvalCtx, mode: DupeMode, i: usize) -> Option<u32> {
    let idx = ctx.idx;
    let d = ctx.dupes;
    match mode {
        DupeMode::NameSizeTime => {
            let mt = idx.mtime(i).floor() as i64;
            let h = hash_default(idx.name_lower(i), idx.size(i), mt);
            d.get(DupeMode::NameSizeTime)
                .and_then(|t| t.find(h, |rep| same_default(idx, rep as usize, i)))
                .map(|raw| raw & SLOT_COUNT_MASK)
        }
        DupeMode::Name => {
            let h = hash_name(idx.name_lower(i));
            d.get(DupeMode::Name)
                .and_then(|t| t.find(h, |rep| same_name(idx, rep as usize, i)))
                .map(|raw| raw & SLOT_COUNT_MASK)
        }
        DupeMode::Size => {
            let h = hash_size(idx.size(i));
            d.get(DupeMode::Size)
                .and_then(|t| t.find(h, |rep| same_size(idx, rep as usize, i)))
                .map(|raw| raw & SLOT_COUNT_MASK)
        }
    }
}

fn contains_ci(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if needle_lower.is_ascii() {
        let h = haystack.as_bytes();
        let n = needle_lower.as_bytes();
        if n.len() > h.len() {
            return false;
        }
        let first = n[0];
        for start in 0..=(h.len() - n.len()) {
            if h[start].to_ascii_lowercase() != first {
                continue;
            }
            let mut ok = true;
            for k in 1..n.len() {
                if h[start + k].to_ascii_lowercase() != n[k] {
                    ok = false;
                    break;
                }
            }
            if ok {
                return true;
            }
        }
        false
    } else {
        haystack.to_lowercase().contains(needle_lower)
    }
}

fn has_hidden_component(p: &str) -> bool {
    let b = p.as_bytes();
    let n = b.len();
    let mut i = 0usize;
    while i < n {
        while i < n && b[i] == b'/' {
            i += 1;
        }
        if i >= n {
            break;
        }
        if b[i] == b'.' {
            return true;
        }
        while i < n && b[i] != b'/' {
            i += 1;
        }
    }
    false
}

fn tier_for(path: &str, home_prefix: &str) -> u8 {
    if has_hidden_component(path) {
        2
    } else if let Some(rel) = path.strip_prefix(home_prefix) {
        if rel.starts_with("Library/") {
            1
        } else {
            0
        }
    } else {
        1
    }
}

/// 槽位打包成 u32：0 = 空；低位 2 bit 存计数（上限 2，表示 >=2 即可），高位存代表条目下标 + 1。
/// 2^21 槽位只需 8 MB（原先 struct 两个 u32 是 16 MB）。
const SLOT_EMPTY: u32 = 0;
const SLOT_COUNT_MASK: u32 = 3;

#[inline]
fn slot_pack(rep: u32, count: u32) -> u32 {
    ((rep + 1) << 2) | count.min(2)
}

#[inline]
fn slot_rep(raw: u32) -> u32 {
    (raw >> 2) - 1
}

/// 开放寻址的扁平去重计数表：槽位只存打包的代表条目下标 + 计数，键比较直接读 mmap 索引，
/// 避免为 120 万文件逐个分配 String / 内层 HashMap。
struct FlatDupeTable {
    slots: Vec<u32>,
    mask: usize,
}

impl FlatDupeTable {
    fn with_files(files: usize) -> Self {
        let target = (files.saturating_mul(3) / 2 + 16).max(16);
        let cap = target.next_power_of_two();
        FlatDupeTable {
            slots: vec![SLOT_EMPTY; cap],
            mask: cap - 1,
        }
    }

    #[inline]
    fn find<F: Fn(u32) -> bool>(&self, hash: u64, eq: F) -> Option<u32> {
        let mut idx = (hash as usize) & self.mask;
        loop {
            let raw = self.slots[idx];
            if raw == SLOT_EMPTY {
                return None;
            }
            if eq(slot_rep(raw)) {
                return Some(raw);
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[inline]
    fn insert_or_inc<F: Fn(u32) -> bool>(&mut self, hash: u64, rep: u32, eq: F) {
        let mut idx = (hash as usize) & self.mask;
        loop {
            let raw = self.slots[idx];
            if raw == SLOT_EMPTY {
                self.slots[idx] = slot_pack(rep, 1);
                return;
            }
            if eq(slot_rep(raw)) {
                let c = raw & SLOT_COUNT_MASK;
                if c < 2 {
                    self.slots[idx] = (raw & !SLOT_COUNT_MASK) | (c + 1);
                }
                return;
            }
            idx = (idx + 1) & self.mask;
        }
    }
}

#[inline]
fn mix64(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51afd7ed558ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ceb9fe1a85ec53);
    x ^ (x >> 33)
}

#[inline]
fn hash_bytes(bytes: &[u8]) -> u64 {
    const K: u64 = 0x517cc1b727220a95;
    let mut h: u64 = bytes.len() as u64;
    let mut i = 0usize;
    while i + 8 <= bytes.len() {
        let v = u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
        h = (h.rotate_left(5) ^ v).wrapping_mul(K);
        i += 8;
    }
    if i < bytes.len() {
        let mut tail = [0u8; 8];
        tail[..bytes.len() - i].copy_from_slice(&bytes[i..]);
        let v = u64::from_le_bytes(tail);
        h = (h.rotate_left(5) ^ v).wrapping_mul(K);
    }
    h
}

#[inline]
fn hash_default(name: &str, size: u64, mt: i64) -> u64 {
    let mut h = hash_bytes(name.as_bytes());
    h ^= size.wrapping_mul(0x9e3779b97f4a7c15);
    h = h.wrapping_mul(0x9e3779b97f4a7c15);
    h ^= (mt as u64).wrapping_mul(0xbf58476d1ce4e5b9);
    mix64(h)
}

#[inline]
fn hash_name(name: &str) -> u64 {
    mix64(hash_bytes(name.as_bytes()))
}

#[inline]
fn hash_size(size: u64) -> u64 {
    mix64(size.wrapping_mul(0x9e3779b97f4a7c15))
}

#[inline]
fn same_default(idx: &Index, a: usize, b: usize) -> bool {
    idx.size(a) == idx.size(b)
        && (idx.mtime(a).floor() as i64) == (idx.mtime(b).floor() as i64)
        && idx.name_lower(a) == idx.name_lower(b)
}

#[inline]
fn same_name(idx: &Index, a: usize, b: usize) -> bool {
    idx.name_lower(a) == idx.name_lower(b)
}

#[inline]
fn same_size(idx: &Index, a: usize, b: usize) -> bool {
    idx.size(a) == idx.size(b)
}

/// 持久引擎可复用：按模式分别建表，只建当前查询缺的表；索引重建时整体 clear。
#[derive(Default)]
pub struct DupeCache {
    tables: HashMap<DupeMode, FlatDupeTable>,
}

impl DupeCache {
    pub fn clear(&mut self) {
        self.tables.clear();
    }

    fn ensure(&mut self, idx: &Index, modes: &[DupeMode]) {
        for &mode in modes {
            if !self.tables.contains_key(&mode) {
                let t = build_dupe_table(idx, mode);
                self.tables.insert(mode, t);
            }
        }
    }

    #[inline]
    fn get(&self, mode: DupeMode) -> Option<&FlatDupeTable> {
        self.tables.get(&mode)
    }
}

fn build_dupe_table(idx: &Index, mode: DupeMode) -> FlatDupeTable {
    let mut files = 0usize;
    for i in 0..idx.count() {
        if !idx.is_dir(i) {
            files += 1;
        }
    }
    let mut t = FlatDupeTable::with_files(files);
    for i in 0..idx.count() {
        if idx.is_dir(i) {
            continue;
        }
        match mode {
            DupeMode::NameSizeTime => {
                let mt = idx.mtime(i).floor() as i64;
                let h = hash_default(idx.name_lower(i), idx.size(i), mt);
                t.insert_or_inc(h, i as u32, |rep| same_default(idx, rep as usize, i));
            }
            DupeMode::Name => {
                let h = hash_name(idx.name_lower(i));
                t.insert_or_inc(h, i as u32, |rep| same_name(idx, rep as usize, i));
            }
            DupeMode::Size => {
                let h = hash_size(idx.size(i));
                t.insert_or_inc(h, i as u32, |rep| same_size(idx, rep as usize, i));
            }
        }
    }
    t
}

#[derive(Clone, Copy)]
struct EvalCtx<'a> {
    idx: &'a Index,
    ast: &'a MatchNode,
    content_sets: &'a [HashSet<String>],
    home_prefix: &'a str,
    dupes: &'a DupeCache,
}

fn eval_atom(node: &MatchNode, ctx: &EvalCtx, i: usize, scoring: bool, cs: bool) -> Option<i64> {
    let idx = ctx.idx;
    match node {
        MatchNode::NameContains(s) => {
            let name = if cs { idx.name(i) } else { idx.name_lower(i) };
            if name.contains(s.as_str()) {
                if scoring {
                    let w = if name == s.as_str() {
                        0
                    } else if name.starts_with(s.as_str()) {
                        1
                    } else {
                        2
                    };
                    Some(w)
                } else {
                    Some(0)
                }
            } else {
                None
            }
        }
        MatchNode::NameExact(s) => {
            let name = if cs { idx.name(i) } else { idx.name_lower(i) };
            if name == s.as_str() {
                Some(0)
            } else {
                None
            }
        }
        MatchNode::NameGlob(pat) => {
            let name = if cs { idx.name(i) } else { idx.name_lower(i) };
            if glob_match(pat, name) {
                Some(if scoring { 3 } else { 0 })
            } else {
                None
            }
        }
        MatchNode::NameStartsWith(prefix) => {
            let name = if cs { idx.name(i) } else { idx.name_lower(i) };
            if name.starts_with(prefix.as_str()) {
                Some(if scoring { 1 } else { 0 })
            } else {
                None
            }
        }
        MatchNode::NameEndsWith(suffix) => {
            let name = if cs { idx.name(i) } else { idx.name_lower(i) };
            if name.ends_with(suffix.as_str()) {
                Some(if scoring { 2 } else { 0 })
            } else {
                None
            }
        }
        MatchNode::Fuzzy(term) => {
            let hit = if cs {
                fuzzy_match_case_sensitive(term, idx.name(i))
            } else {
                fuzzy_match(term, idx.name_lower(i))
            };
            if hit {
                Some(if scoring { 4 } else { 0 })
            } else {
                None
            }
        }
        MatchNode::PathContains(s) => {
            let hit = if cs {
                idx.path(i).contains(s.as_str())
            } else {
                contains_ci(idx.path(i), s)
            };
            if hit {
                Some(0)
            } else {
                None
            }
        }
        MatchNode::PathGlob(pat) => {
            let path = idx.path(i);
            let hit = if cs {
                glob_match(pat, path)
            } else if path.is_ascii() {
                glob_match_ci(pat, path)
            } else {
                glob_match(pat, &path.to_lowercase())
            };
            if hit {
                Some(0)
            } else {
                None
            }
        }
        MatchNode::Ext(exts) => {
            if idx.is_dir(i) {
                None
            } else if ext_matches(idx.name_lower_bytes(i), exts) {
                Some(0)
            } else {
                None
            }
        }
        MatchNode::FilesOnly => {
            if idx.is_dir(i) {
                None
            } else {
                Some(0)
            }
        }
        MatchNode::DirsOnly => {
            if idx.is_dir(i) {
                Some(0)
            } else {
                None
            }
        }
        MatchNode::Size(r) => {
            let size = idx.size(i);
            if size >= r.lo && r.hi.map(|h| size < h).unwrap_or(true) {
                Some(0)
            } else {
                None
            }
        }
        MatchNode::DateMod(r) => {
            let m = idx.mtime(i);
            if m >= r.lo && m < r.hi {
                Some(0)
            } else {
                None
            }
        }
        MatchNode::DateCreated(r) => match idx.btime(i) {
            Some(m) if m >= r.lo && m < r.hi => Some(0),
            _ => None,
        },
        MatchNode::DateAccessed(r) => match idx.atime(i) {
            Some(m) if m >= r.lo && m < r.hi => Some(0),
            _ => None,
        },
        MatchNode::Regex { re, on_path } => {
            let text = if *on_path {
                idx.path(i)
            } else if cs {
                idx.name(i)
            } else {
                idx.name_lower(i)
            };
            if re.is_match(text) {
                Some(0)
            } else {
                None
            }
        }
        MatchNode::RegexFancy { re, on_path } => {
            let text = if *on_path {
                idx.path(i)
            } else if cs {
                idx.name(i)
            } else {
                idx.name_lower(i)
            };
            if re.is_match(text).unwrap_or(false) {
                Some(0)
            } else {
                None
            }
        }
        MatchNode::Dupe(mode) => {
            if idx.is_dir(i) {
                return None;
            }
            if dupe_count(ctx, *mode, i).map_or(false, |c| c > 1) {
                Some(0)
            } else {
                None
            }
        }
        MatchNode::Unique(mode) => {
            if idx.is_dir(i) {
                return None;
            }
            if dupe_count(ctx, *mode, i).map_or(false, |c| c <= 1) {
                Some(0)
            } else {
                None
            }
        }
        MatchNode::Empty => {
            if idx.is_dir(i) {
                if !idx.dir_has_children(i) {
                    Some(0)
                } else {
                    None
                }
            } else if idx.size(i) == 0 {
                Some(0)
            } else {
                None
            }
        }
        MatchNode::Attrib {
            require_dir,
            require_hidden,
        } => {
            if let Some(req) = require_dir {
                if idx.is_dir(i) != *req {
                    return None;
                }
            }
            if let Some(req) = require_hidden {
                if path_is_hidden(idx.path(i)) != *req {
                    return None;
                }
            }
            Some(0)
        }
        MatchNode::InDirs(dirs) => {
            if in_dirs_match(idx.path(i), dirs) {
                Some(0)
            } else {
                None
            }
        }
        MatchNode::Content(ci) => match ctx.content_sets.get(*ci) {
            Some(set) if set.contains(idx.path(i)) => Some(0),
            _ => None,
        },
        MatchNode::Never => None,
        _ => None,
    }
}

fn eval_node(node: &MatchNode, ctx: &EvalCtx, i: usize, scoring: bool, cs: bool) -> Option<i64> {
    match node {
        MatchNode::And(children) => {
            let mut total = 0i64;
            for child in children {
                total += eval_node(child, ctx, i, scoring, cs)?;
            }
            Some(total)
        }
        MatchNode::Or(children) => {
            let mut best: Option<i64> = None;
            for child in children {
                if let Some(s) = eval_node(child, ctx, i, scoring, cs) {
                    best = Some(match best {
                        None => s,
                        Some(b) => b.min(s),
                    });
                }
            }
            best
        }
        MatchNode::Not(child) => {
            if eval_node(child, ctx, i, false, cs).is_none() {
                Some(0)
            } else {
                None
            }
        }
        MatchNode::CaseSensitive(child) => eval_node(child, ctx, i, scoring, true),
        atom => eval_atom(atom, ctx, i, scoring, cs),
    }
}

fn eval_entry(ctx: &EvalCtx, i: usize) -> Option<(i64, u8, usize)> {
    let score = eval_node(ctx.ast, ctx, i, true, false)?;
    let path = ctx.idx.path(i);
    let tier = tier_for(path, ctx.home_prefix);
    let name = ctx.idx.name_lower(i);
    let name_len = if name.is_ascii() {
        name.len()
    } else {
        name.chars().count()
    };
    Some((score, tier, name_len))
}

struct HeapItem {
    score: i64,
    home_tier: u8,
    name_len: usize,
    path: String,
    idx: usize,
}

impl PartialEq for HeapItem {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for HeapItem {}
impl PartialOrd for HeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for HeapItem {
    fn cmp(&self, other: &Self) -> Ordering {
        self.score
            .cmp(&other.score)
            .then(self.home_tier.cmp(&other.home_tier))
            .then(self.name_len.cmp(&other.name_len))
            .then(self.path.as_bytes().cmp(other.path.as_bytes()))
    }
}

#[derive(Clone, Copy)]
enum Limit {
    Top(usize),
    All,
}

fn normalize_limit(limit: usize) -> Limit {
    Limit::Top(if limit == 0 { 200 } else { limit })
}

enum CollectMode {
    Top {
        heap: BinaryHeap<HeapItem>,
        limit: usize,
    },
    All(Vec<HeapItem>),
}

/// 收集匹配项：Top 模式用最大堆保留前 limit 个；All 模式直接收集全部并排序。
/// matched 始终统计全部匹配数（包含被 limit 截断掉的），供 total 字段和 UI 判断使用。
struct Collector {
    mode: CollectMode,
    matched: usize,
}

impl Collector {
    fn new(limit: Limit) -> Self {
        let mode = match limit {
            Limit::Top(n) => CollectMode::Top {
                heap: BinaryHeap::with_capacity(n + 1),
                limit: n,
            },
            Limit::All => CollectMode::All(Vec::new()),
        };
        Collector { mode, matched: 0 }
    }

    fn consider(&mut self, idx: usize, score: i64, home_tier: u8, name_len: usize, path: &str) {
        self.matched += 1;
        match &mut self.mode {
            CollectMode::All(v) => v.push(HeapItem {
                score,
                home_tier,
                name_len,
                path: path.to_string(),
                idx,
            }),
            CollectMode::Top { heap, limit } => {
                if *limit == 0 {
                    return;
                }
                let better_than = |worst: &HeapItem| {
                    (score, home_tier, name_len) < (worst.score, worst.home_tier, worst.name_len)
                        || ((score, home_tier, name_len)
                            == (worst.score, worst.home_tier, worst.name_len)
                            && path.as_bytes() < worst.path.as_bytes())
                };
                if heap.len() < *limit {
                    heap.push(HeapItem {
                        score,
                        home_tier,
                        name_len,
                        path: path.to_string(),
                        idx,
                    });
                    return;
                }
                if let Some(worst) = heap.peek() {
                    if better_than(worst) {
                        heap.pop();
                        heap.push(HeapItem {
                            score,
                            home_tier,
                            name_len,
                            path: path.to_string(),
                            idx,
                        });
                    }
                }
            }
        }
    }

    fn into_sorted(self) -> (Vec<HeapItem>, usize) {
        let matched = self.matched;
        let mut v = match self.mode {
            CollectMode::Top { heap, .. } => heap.into_vec(),
            CollectMode::All(v) => v,
        };
        v.sort();
        (v, matched)
    }
}

fn scan_chunk(ctx: &EvalCtx, lo: usize, hi: usize, limit: Limit) -> (Vec<HeapItem>, usize) {
    let mut collector = Collector::new(limit);
    for i in lo..hi {
        if let Some((score, home_tier, name_len)) = eval_entry(ctx, i) {
            collector.consider(i, score, home_tier, name_len, ctx.idx.path(i));
        }
    }
    collector.into_sorted()
}

fn scan_ranges(ctx: &EvalCtx, ranges: &[(usize, usize)], limit: Limit) -> (Vec<HeapItem>, usize) {
    let total: usize = ranges.iter().map(|(a, b)| b - a).sum();
    if total > 150_000 {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8);
        if workers > 1 {
            let target = (total / workers).max(50_000);
            let mut jobs: Vec<(usize, usize)> = Vec::new();
            for &(lo, hi) in ranges {
                let mut a = lo;
                while a < hi {
                    let b = (a + target).min(hi);
                    jobs.push((a, b));
                    a = b;
                }
            }
            let results: Vec<(Vec<HeapItem>, usize)> = std::thread::scope(|s| {
                let mut handles = Vec::new();
                for (lo, hi) in jobs {
                    let c = *ctx;
                    handles.push(s.spawn(move || scan_chunk(&c, lo, hi, limit)));
                }
                handles
                    .into_iter()
                    .map(|h| h.join().unwrap_or_else(|_| (Vec::new(), 0)))
                    .collect()
            });
            let matched: usize = results.iter().map(|(_, m)| *m).sum();
            let mut all: Vec<HeapItem> = results.into_iter().flat_map(|(v, _)| v).collect();
            all.sort();
            if let Limit::Top(n) = limit {
                all.truncate(n);
            }
            return (all, matched);
        }
    }
    let mut collector = Collector::new(limit);
    for &(lo, hi) in ranges {
        for i in lo..hi {
            if let Some((score, home_tier, name_len)) = eval_entry(ctx, i) {
                collector.consider(i, score, home_tier, name_len, ctx.idx.path(i));
            }
        }
    }
    collector.into_sorted()
}

fn dir_ranges(idx: &Index, dirs: &[String]) -> Vec<(usize, usize)> {
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for d in dirs {
        if d == "/" {
            if idx.count() > 0 {
                ranges.push((0, idx.count()));
            }
            continue;
        }
        let prefix = format!("{}/", d);
        let lo = idx.lower_bound_path(&prefix);
        if lo >= idx.count() || !idx.path_bytes(lo).starts_with(prefix.as_bytes()) {
            continue;
        }
        let (mut a, mut b) = (lo, idx.count());
        while a < b {
            let mid = (a + b) / 2;
            if idx.path_bytes(mid).starts_with(prefix.as_bytes()) {
                a = mid + 1;
            } else {
                b = mid;
            }
        }
        ranges.push((lo, a));
    }
    ranges.sort();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (lo, hi) in ranges {
        if let Some(last) = merged.last_mut() {
            if lo <= last.1 {
                if hi > last.1 {
                    last.1 = hi;
                }
                continue;
            }
        }
        merged.push((lo, hi));
    }
    merged
}

fn required_candidates(q: &Query, content_sets: &[HashSet<String>]) -> Option<HashSet<String>> {
    let required = q.required_content_indices();
    if required.is_empty() {
        return None;
    }
    let mut it = required.iter();
    let first = match it.next() {
        Some(f) => *f,
        None => return None,
    };
    let mut set = content_sets.get(first).cloned().unwrap_or_default();
    for idx in it {
        match content_sets.get(*idx) {
            Some(other) => set.retain(|p| other.contains(p)),
            None => set.clear(),
        }
        if set.is_empty() {
            break;
        }
    }
    Some(set)
}

fn ranges_for(q: &Query, idx: &Index) -> Vec<(usize, usize)> {
    if let Some(dirs) = q.single_in_dirs() {
        dir_ranges(idx, &dirs)
    } else if idx.count() > 0 {
        vec![(0, idx.count())]
    } else {
        Vec::new()
    }
}

/// 在已打开的索引上执行搜索；内容查询会同步跑 mdfind/rg。持久引擎调用这个入口，
/// 单次 CLI 的 `search()` 也走这里，保证二者结果完全一致。
#[allow(dead_code)]
pub fn execute_search(
    text: &str,
    limit: usize,
    deep: bool,
    idx: &Index,
    dupe_cache: &mut DupeCache,
) -> SearchResult {
    execute_search_offset(text, limit, 0, deep, idx, dupe_cache)
}

/// 分页窗口：返回排序后的第 offset 条开始的 limit 条；total 仍是全部匹配数。
pub fn execute_search_offset(
    text: &str,
    limit: usize,
    offset: usize,
    deep: bool,
    idx: &Index,
    dupe_cache: &mut DupeCache,
) -> SearchResult {
    let started = Instant::now();
    execute_search_with_started(
        text,
        normalize_limit(limit),
        offset,
        deep,
        idx,
        dupe_cache,
        started,
    )
}

/// 最近修改的文件：空查询时给首屏展示真实结果，按 mtime 降序、路径升序。
/// total 等于返回条数（不是全盘文件数），避免触发分页/自动拉全。
pub fn recent_files(limit: usize, idx: &Index) -> SearchResult {
    let started = Instant::now();
    let limit = if limit == 0 { 200 } else { limit };
    struct RecentKey {
        mtime: f64,
        path: String,
        idx: usize,
    }
    impl PartialEq for RecentKey {
        fn eq(&self, other: &Self) -> bool {
            self.cmp(other) == Ordering::Equal
        }
    }
    impl Eq for RecentKey {}
    impl PartialOrd for RecentKey {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }
    impl Ord for RecentKey {
        fn cmp(&self, other: &Self) -> Ordering {
            // 堆顶保留“最差”的保留项：更旧的时间更大；同时间更大的路径更大。
            other
                .mtime
                .partial_cmp(&self.mtime)
                .unwrap_or(Ordering::Equal)
                .then_with(|| self.path.as_bytes().cmp(other.path.as_bytes()))
                .then_with(|| self.idx.cmp(&other.idx))
        }
    }
    let mut heap: BinaryHeap<RecentKey> = BinaryHeap::with_capacity(limit + 1);
    for i in 0..idx.count() {
        if idx.is_dir(i) {
            continue;
        }
        let p = idx.path(i);
        // 最近文件首屏不展示 .DS_Store、隐藏目录里的缓存等，避免第一眼像垃圾列表。
        if path_is_hidden(p) {
            continue;
        }
        let path = p.to_string();
        let key = RecentKey {
            mtime: idx.mtime(i),
            path,
            idx: i,
        };
        if heap.len() < limit {
            heap.push(key);
        } else if let Some(worst) = heap.peek() {
            if key < *worst {
                heap.pop();
                heap.push(key);
            }
        }
    }
    let mut items: Vec<RecentKey> = heap.into_vec();
    items.sort_by(|a, b| {
        b.mtime
            .partial_cmp(&a.mtime)
            .unwrap_or(Ordering::Equal)
            .then_with(|| a.path.as_bytes().cmp(b.path.as_bytes()))
    });
    let results: Vec<ResultRow> = items
        .into_iter()
        .map(|k| ResultRow {
            path: idx.path(k.idx).to_string(),
            name: idx.name(k.idx).to_string(),
            is_dir: false,
            size: idx.size(k.idx),
            mtime: k.mtime,
        })
        .collect();
    let count = results.len();
    SearchResult {
        query: String::new(),
        count,
        total: count,
        elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
        results,
        warnings: Vec::new(),
    }
}

/// 不截断：从 offset 起返回全部匹配项，total 仍为全部匹配数。
pub fn execute_search_all(
    text: &str,
    offset: usize,
    deep: bool,
    idx: &Index,
    dupe_cache: &mut DupeCache,
) -> SearchResult {
    let started = Instant::now();
    execute_search_with_started(text, Limit::All, offset, deep, idx, dupe_cache, started)
}

fn execute_search_with_started(
    text: &str,
    limit: Limit,
    offset: usize,
    deep: bool,
    idx: &Index,
    dupe_cache: &mut DupeCache,
    started: Instant,
) -> SearchResult {
    let q = parse_query(text);

    let content_sets: Vec<HashSet<String>> = if q.has_content() {
        let roots = q.conjunctive_in_dirs();
        q.content_groups
            .iter()
            .map(|g| {
                let mut set = content::search_group(g, roots.as_deref(), deep);
                normalize_set(&mut set);
                set
            })
            .collect()
    } else {
        Vec::new()
    };

    let home = crate::index::home_dir();
    let home_prefix = if home == "/" {
        "/".to_string()
    } else if home.ends_with('/') {
        home
    } else {
        format!("{}/", home)
    };

    let mut warnings = q.warnings.clone();
    if q.needs_times() && !idx.has_times() {
        let w = "索引版本过旧（缺少创建/访问时间），请运行 clingx index build 重建索引".to_string();
        if !warnings.contains(&w) {
            warnings.push(w);
        }
    }
    let dupe_modes = q.dupe_modes();
    dupe_cache.ensure(idx, &dupe_modes);

    let candidates = required_candidates(&q, &content_sets);
    let ctx = EvalCtx {
        idx,
        ast: &q.ast,
        content_sets: &content_sets,
        home_prefix: &home_prefix,
        dupes: dupe_cache,
    };

    let effective_limit = match limit {
        Limit::Top(n) => Limit::Top(n.saturating_add(offset)),
        Limit::All => Limit::All,
    };
    let (mut items, total_matches): (Vec<HeapItem>, usize) = if let Some(cs) = &candidates {
        if cs.is_empty() {
            (Vec::new(), 0)
        } else if !q.has_name_filters() || cs.len() <= 50_000 {
            let mut items: Vec<HeapItem> = Vec::new();
            for p in cs {
                if let Some(i) = idx.find_by_path(p) {
                    if let Some((score, home_tier, name_len)) = eval_entry(&ctx, i) {
                        items.push(HeapItem {
                            score,
                            home_tier,
                            name_len,
                            path: idx.path(i).to_string(),
                            idx: i,
                        });
                    }
                }
            }
            items.sort();
            let matched = items.len();
            if let Limit::Top(n) = effective_limit {
                items.truncate(n);
            }
            (items, matched)
        } else {
            let ranges = ranges_for(&q, idx);
            scan_ranges(&ctx, &ranges, effective_limit)
        }
    } else {
        let ranges = ranges_for(&q, idx);
        scan_ranges(&ctx, &ranges, effective_limit)
    };
    if offset > 0 {
        if offset >= items.len() {
            items.clear();
        } else {
            items = items.split_off(offset);
        }
    }

    let results: Vec<ResultRow> = items
        .iter()
        .map(|it| {
            let i = it.idx;
            ResultRow {
                path: idx.path(i).to_string(),
                name: idx.name(i).to_string(),
                is_dir: idx.is_dir(i),
                size: idx.size(i),
                mtime: idx.mtime(i),
            }
        })
        .collect();
    let elapsed_ms = ((started.elapsed().as_secs_f64() * 1000.0) * 10.0).round() / 10.0;
    SearchResult {
        query: text.to_string(),
        count: results.len(),
        total: total_matches,
        elapsed_ms,
        results,
        warnings,
    }
}

fn search_mode(
    text: &str,
    limit: Limit,
    offset: usize,
    db: Option<&str>,
    deep: bool,
) -> Result<SearchResult, SearchError> {
    let started = Instant::now();

    let dbp = db_path(db);
    if !std::path::Path::new(&dbp).exists() {
        return Err(SearchError::IndexMissing(dbp));
    }
    let idx = Index::open(&dbp)
        .map_err(|e| SearchError::IndexOpen(format!("无法打开索引 {}：{}", dbp, e)))?;
    let mut dupe_cache = DupeCache::default();
    Ok(execute_search_with_started(
        text,
        limit,
        offset,
        deep,
        &idx,
        &mut dupe_cache,
        started,
    ))
}

pub fn search(
    text: &str,
    limit: usize,
    db: Option<&str>,
    deep: bool,
) -> Result<SearchResult, SearchError> {
    search_mode(text, normalize_limit(limit), 0, db, deep)
}

/// 分页窗口：返回第 offset 条起的 limit 条，total 仍为全部匹配数。
pub fn search_window(
    text: &str,
    limit: usize,
    offset: usize,
    db: Option<&str>,
    deep: bool,
) -> Result<SearchResult, SearchError> {
    search_mode(text, normalize_limit(limit), offset, db, deep)
}

/// 不截断：从 offset 起返回全部匹配项。
pub fn search_all(
    text: &str,
    offset: usize,
    db: Option<&str>,
    deep: bool,
) -> Result<SearchResult, SearchError> {
    search_mode(text, Limit::All, offset, db, deep)
}
