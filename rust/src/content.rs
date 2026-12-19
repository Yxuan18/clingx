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
        "--max-filesize",
        "64M",
        "-e",
        term,
        "--",
    ]);
    if roots.is_empty() {
        cmd.arg(crate::index::home_dir());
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
