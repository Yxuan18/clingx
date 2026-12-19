//! 内容搜索：[text] 子句。
//! 默认走 Spotlight（mdfind），--deep 走 ripgrep。与 clingx/content.py 语义一致。

use std::collections::{HashMap, HashSet};
use std::env;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use crate::query::{normalize_path, ContentGroup};

fn quote_find_string(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn md_term(term: &str) -> String {
    format!(
        "(kMDItemTextContent == \"*{}*\"cd)",
        quote_find_string(term)
    )
}

/// 单个内容分组（alternatives OR，组内词 AND）对应的 Spotlight 表达式。
pub fn group_expression(group: &ContentGroup) -> String {
    let mut alts: Vec<String> = Vec::new();
    for terms in &group.alternatives {
        let parts: Vec<String> = terms.iter().map(|t| md_term(t)).collect();
        alts.push(format!("({})", parts.join(" && ")));
    }
    format!("({})", alts.join(" || "))
}

fn is_executable(p: &Path) -> bool {
    match std::fs::metadata(p) {
        Ok(m) => m.is_file() && (m.permissions().mode() & 0o111 != 0),
        Err(_) => false,
    }
}

fn find_in_path(name: &str) -> Option<String> {
    if let Ok(path) = env::var("PATH") {
        for dir in path.split(':') {
            if dir.is_empty() {
                continue;
            }
            let p = Path::new(dir).join(name);
            if is_executable(&p) {
                return Some(p.to_string_lossy().to_string());
            }
        }
    }
    None
}

fn mdfind_path() -> Option<String> {
    find_in_path("mdfind").or_else(|| {
        let p = Path::new("/usr/bin/mdfind");
        if is_executable(p) {
            Some("/usr/bin/mdfind".to_string())
        } else {
            None
        }
    })
}

fn rg_path() -> Option<String> {
    find_in_path("rg").or_else(|| {
        let p = Path::new("/opt/homebrew/bin/rg");
        if is_executable(p) {
            Some(p.to_string_lossy().to_string())
        } else {
            None
        }
    })
}

pub fn rg_available() -> bool {
    rg_path().is_some()
}

fn parse_nul_set(bytes: &[u8]) -> HashSet<String> {
    let mut set = HashSet::new();
    for chunk in bytes.split(|&b| b == 0) {
        if chunk.is_empty() {
            continue;
        }
        set.insert(String::from_utf8_lossy(chunk).to_string());
    }
    set
}

pub fn spotlight_group(group: &ContentGroup, roots: Option<&[String]>) -> HashSet<String> {
    let exe = match mdfind_path() {
        Some(e) => e,
        None => return HashSet::new(),
    };
    let expr = group_expression(group);
    if expr.is_empty() {
        return HashSet::new();
    }
    let mut cmd = Command::new(&exe);
    cmd.arg("-0");
    if let Some(rs) = roots {
        for root in rs {
            cmd.arg("-onlyin").arg(root);
        }
    }
    cmd.arg(&expr);
    let out = match cmd.output() {
        Ok(o) => o,
        Err(_) => return HashSet::new(),
    };
    if !out.status.success() {
        return HashSet::new();
    }
    parse_nul_set(&out.stdout)
}

fn env_nonempty(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// 环境变量列表：内部用 \x1e 分隔（CLI 传入）；否则按换行或冒号分隔。
fn split_env_list(value: &str) -> Vec<String> {
    let parts: Vec<&str> = if value.contains('\u{1e}') {
        value.split('\u{1e}').collect()
    } else if value.contains('\n') {
        value.split('\n').collect()
    } else {
        value.split(':').collect()
    };
    parts
        .into_iter()
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .map(|p| crate::query::normalize_path(&crate::index::expand_user(p)))
        .collect()
}

/// ripgrep 额外参数：\x1e 分隔或按行（CLI）；否则按 shell 引号拆分。
fn split_env_args(value: &str) -> Vec<String> {
    if value.is_empty() {
        return Vec::new();
    }
    if value.contains('\u{1e}') {
        return value
            .split('\u{1e}')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect();
    }
    if value.contains('\n') {
        return value
            .lines()
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect();
    }
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = value.chars().peekable();
    let mut has_token = false;
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else if c == '\\' && q == '"' {
                    if let Some(n) = chars.next() {
                        cur.push(n);
                    }
                } else {
                    cur.push(c);
                }
            }
            None => {
                if c == '\'' || c == '"' {
                    quote = Some(c);
                    has_token = true;
                } else if c == '\\' {
                    if let Some(n) = chars.next() {
                        cur.push(n);
                        has_token = true;
                    }
                } else if c.is_whitespace() {
                    if has_token || !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                        has_token = false;
                    }
                } else {
                    cur.push(c);
                    has_token = true;
                }
            }
        }
    }
    if has_token || !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn rg_files(term: &str, roots: &[String], rg: &str) -> HashSet<String> {
    let mut cmd = Command::new(rg);
    cmd.args([
        "-l",
        "-0",
        "-i",
        "-F",
        "--hidden",
        "--no-ignore",
        "--no-messages",
    ]);
    let max_size = env_nonempty("CLINGX_DEEP_MAX_SIZE").unwrap_or_else(|| "64M".to_string());
    let lower = max_size.to_ascii_lowercase();
    if !matches!(lower.as_str(), "0" | "off" | "none" | "unlimited") {
        cmd.arg("--max-filesize").arg(&max_size);
    }
    if let Ok(extra) = env::var("CLINGX_RG_ARGS") {
        for arg in split_env_args(&extra) {
            cmd.arg(arg);
        }
    }
    cmd.arg("-e").arg(term).arg("--");
    if roots.is_empty() {
        let env_roots = env::var("CLINGX_DEEP_ROOTS")
            .ok()
            .map(|v| split_env_list(&v))
            .unwrap_or_default();
        if env_roots.is_empty() {
            cmd.arg(crate::index::home_dir());
        } else {
            for r in env_roots {
                cmd.arg(r);
            }
        }
    } else {
        for r in roots {
            cmd.arg(r);
        }
    }
    let out = match cmd.output() {
        Ok(o) => o,
        Err(_) => return HashSet::new(),
    };
    let mut set = HashSet::new();
    for chunk in out.stdout.split(|&b| b == 0) {
        if chunk.is_empty() {
            continue;
        }
        let raw = String::from_utf8_lossy(chunk);
        set.insert(normalize_path(&raw));
    }
    set
}

pub fn deep_group(group: &ContentGroup, roots: Option<&[String]>) -> HashSet<String> {
    let rg = match rg_path() {
        Some(r) => r,
        None => return HashSet::new(),
    };
    let root_list: Vec<String> = roots.map(|r| r.to_vec()).unwrap_or_default();
    let mut cache: HashMap<String, HashSet<String>> = HashMap::new();
    let mut get = |term: &str| -> HashSet<String> {
        let key = term.to_lowercase();
        if !cache.contains_key(&key) {
            let set = rg_files(&key, &root_list, &rg);
            cache.insert(key.clone(), set);
        }
        cache[&key].clone()
    };
    let mut group_set: HashSet<String> = HashSet::new();
    for alt in &group.alternatives {
        let mut alt_set: Option<HashSet<String>> = None;
        for term in alt {
            let hit = get(term);
            alt_set = Some(match alt_set {
                None => hit,
                Some(prev) => prev.intersection(&hit).cloned().collect(),
            });
            if alt_set.as_ref().map(|s| s.is_empty()).unwrap_or(false) {
                break;
            }
        }
        if let Some(s) = alt_set {
            group_set.extend(s);
        }
    }
    group_set
}

pub fn search_group(group: &ContentGroup, roots: Option<&[String]>, deep: bool) -> HashSet<String> {
    if deep {
        deep_group(group, roots)
    } else {
        spotlight_group(group, roots)
    }
}
