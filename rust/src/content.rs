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

#[derive(Clone)]
struct GlobRule {
    negated: bool,
    pattern: String,
    fold: bool,
}

struct DeepOptions {
    roots: Vec<std::path::PathBuf>,
    max_size: Option<u64>,
    globs: Vec<GlobRule>,
}

const DEFAULT_MAX_SIZE: u64 = 64 * 1024 * 1024;

fn parse_size(raw: &str) -> Option<u64> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let lower = t.to_ascii_lowercase();
    if matches!(lower.as_str(), "0" | "off" | "none" | "unlimited") {
        return Some(u64::MAX);
    }
    let mut num = String::new();
    let mut unit = String::new();
    for ch in t.chars() {
        if ch.is_ascii_digit() && unit.is_empty() {
            num.push(ch);
        } else if ch == '_' {
            continue;
        } else {
            unit.push(ch.to_ascii_lowercase());
        }
    }
    let v: u64 = num.parse().ok()?;
    let mult: u64 = match unit.as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024 * 1024,
        "g" | "gb" | "gib" => 1024 * 1024 * 1024,
        "t" | "tb" | "tib" => 1024u64 * 1024 * 1024 * 1024,
        _ => return None,
    };
    v.checked_mul(mult)
}

fn push_glob(raw: &str, fold: bool, out: &mut Vec<GlobRule>) {
    if raw.is_empty() {
        return;
    }
    let (negated, pattern) = if let Some(rest) = raw.strip_prefix('!') {
        (true, rest)
    } else {
        (false, raw)
    };
    if pattern.is_empty() {
        return;
    }
    out.push(GlobRule {
        negated,
        pattern: pattern.to_string(),
        fold,
    });
}

fn parse_rg_filesize(raw: &str) -> Option<Option<u64>> {
    let t = raw.trim();
    if t == "0" {
        // ripgrep 的 --max-filesize 0 表示 0 字节上限，而不是“无上限”。
        return Some(Some(0));
    }
    match parse_size(raw) {
        Some(u64::MAX) => Some(None),
        Some(n) => Some(Some(n)),
        None => None,
    }
}

fn deep_options(roots: Option<&[String]>) -> DeepOptions {
    let root_list: Vec<String> = match roots {
        Some(rs) if !rs.is_empty() => rs.to_vec(),
        _ => {
            let env_roots = env::var("CLINGX_DEEP_ROOTS")
                .ok()
                .map(|v| split_env_list(&v))
                .unwrap_or_default();
            if env_roots.is_empty() {
                vec![crate::index::home_dir()]
            } else {
                env_roots
            }
        }
    };
    let mut root_paths: Vec<std::path::PathBuf> = Vec::new();
    for r in root_list {
        let p = std::path::PathBuf::from(normalize_path(&crate::index::expand_user(&r)));
        if !root_paths.contains(&p) {
            root_paths.push(p);
        }
    }
    let mut max_size = match env_nonempty("CLINGX_DEEP_MAX_SIZE") {
        None => Some(DEFAULT_MAX_SIZE),
        Some(v) => match parse_size(&v) {
            Some(u64::MAX) => None,
            Some(n) => Some(n),
            None => Some(DEFAULT_MAX_SIZE),
        },
    };
    let mut globs: Vec<GlobRule> = Vec::new();
    if let Ok(extra) = env::var("CLINGX_RG_ARGS") {
        let args = split_env_args(&extra);
        let mut i = 0usize;
        while i < args.len() {
            let a = &args[i];
            if a == "--glob" || a == "-g" || a == "--iglob" {
                if i + 1 < args.len() {
                    i += 1;
                    push_glob(&args[i], a == "--iglob", &mut globs);
                }
            } else if let Some(v) = a.strip_prefix("--glob=") {
                push_glob(v, false, &mut globs);
            } else if let Some(v) = a.strip_prefix("--iglob=") {
                push_glob(v, true, &mut globs);
            } else if a.starts_with("-g") && a.len() > 2 {
                push_glob(&a[2..], false, &mut globs);
            } else if a == "--max-filesize" {
                if i + 1 < args.len() {
                    i += 1;
                    if let Some(v) = parse_rg_filesize(&args[i]) {
                        max_size = v;
                    }
                }
            } else if let Some(v) = a.strip_prefix("--max-filesize=") {
                if let Some(parsed) = parse_rg_filesize(v) {
                    max_size = parsed;
                }
            } else if matches!(
                a.as_str(),
                "-l" | "-0" | "-i" | "-F" | "--hidden" | "--no-ignore" | "--no-messages" | "-a" | "--text"
            ) {
                // 这些是默认行为
            } else {
                eprintln!("clingx: --deep 不支持该 rg 参数，已忽略：{}", a);
            }
            i += 1;
        }
    }
    DeepOptions {
        roots: root_paths,
        max_size,
        globs,
    }
}

fn glob_match_text(pattern: &str, text: &str, fold: bool) -> bool {
    fn eqc(a: char, b: char, fold: bool) -> bool {
        if fold {
            a.to_lowercase().eq(b.to_lowercase())
        } else {
            a == b
        }
    }
    fn class_match(p: &[char], c: char, fold: bool) -> Option<(bool, usize)> {
        let mut i = 0usize;
        let mut neg = false;
        if i < p.len() && (p[i] == '!' || p[i] == '^') {
            neg = true;
            i += 1;
        }
        let mut matched = false;
        let mut first = true;
        while i < p.len() {
            if p[i] == ']' && !first {
                return Some((if neg { !matched } else { matched }, i + 1));
            }
            first = false;
            if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
                let lo = p[i];
                let hi = p[i + 2];
                let cc = if fold { c.to_lowercase().next().unwrap_or(c) } else { c };
                let lo = if fold { lo.to_lowercase().next().unwrap_or(lo) } else { lo };
                let hi = if fold { hi.to_lowercase().next().unwrap_or(hi) } else { hi };
                if lo <= cc && cc <= hi {
                    matched = true;
                }
                i += 3;
            } else {
                if eqc(p[i], c, fold) {
                    matched = true;
                }
                i += 1;
            }
        }
        None
    }
    fn rec(p: &[char], t: &[char], fold: bool) -> bool {
        if p.is_empty() {
            return t.is_empty();
        }
        match p[0] {
            '*' => {
                let mut pi = 1;
                while pi < p.len() && p[pi] == '*' {
                    pi += 1;
                }
                if pi > 1 {
                    // `**` 可以跨目录分隔符（与 ripgrep 一致）。
                    for k in 0..=t.len() {
                        if rec(&p[pi..], &t[k..], fold) {
                            return true;
                        }
                    }
                } else {
                    // 单个 `*` 不跨越 `/`。
                    let max = t.iter().position(|&c| c == '/').unwrap_or(t.len());
                    for k in 0..=max {
                        if rec(&p[pi..], &t[k..], fold) {
                            return true;
                        }
                    }
                }
                false
            }
            '?' => !t.is_empty() && t[0] != '/' && rec(&p[1..], &t[1..], fold),
            '[' => {
                if t.is_empty() || t[0] == '/' {
                    return false;
                }
                if let Some((ok, consumed)) = class_match(&p[1..], t[0], fold) {
                    ok && rec(&p[1 + consumed..], &t[1..], fold)
                } else {
                    eqc('[', t[0], fold) && rec(&p[1..], &t[1..], fold)
                }
            }
            '\\' => {
                if p.len() < 2 {
                    return false;
                }
                !t.is_empty() && eqc(p[1], t[0], fold) && rec(&p[2..], &t[1..], fold)
            }
            c => !t.is_empty() && eqc(c, t[0], fold) && rec(&p[1..], &t[1..], fold),
        }
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    rec(&p, &t, fold)
}

impl GlobRule {
    fn matches(&self, path: &Path) -> bool {
        let target = if self.pattern.contains('/') {
            path.to_string_lossy().to_string()
        } else {
            path.file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default()
        };
        glob_match_text(&self.pattern, &target, self.fold)
    }
}

fn glob_allows(globs: &[GlobRule], path: &Path) -> bool {
    if globs.is_empty() {
        return true;
    }
    // ripgrep 语义：路径按顺序经过所有 glob，最后一个匹配的规则决定结果
    // （包含或排除）；没有任何规则匹配时，存在包含规则则排除，否则包含。
    let mut has_include = false;
    let mut decision: Option<bool> = None;
    for g in globs {
        if !g.negated {
            has_include = true;
        }
        if g.matches(path) {
            decision = Some(!g.negated);
        }
    }
    match decision {
        Some(v) => v,
        None => !has_include,
    }
}

fn contains_bytes_ci(hay: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > hay.len() {
        return false;
    }
    let nlen = needle.len();
    let first = needle[0];
    let first_lower = first.to_ascii_lowercase();
    let first_alpha = first.is_ascii_alphabetic();
    let mut i = 0usize;
    while i + nlen <= hay.len() {
        let h = hay[i];
        if h == first
            || (first_alpha && h.is_ascii_alphabetic() && h.to_ascii_lowercase() == first_lower)
        {
            let mut j = 1usize;
            while j < nlen {
                let a = hay[i + j];
                let b = needle[j];
                if !(a == b
                    || (a.is_ascii_alphabetic()
                        && b.is_ascii_alphabetic()
                        && a.to_ascii_lowercase() == b.to_ascii_lowercase()))
                {
                    break;
                }
                j += 1;
            }
            if j == nlen {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// 字面量、大小写不敏感匹配（等价于 `rg -i -F` 的常见语义）。
fn contains_literal(hay: &[u8], needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let needs_unicode_fold = needle.chars().any(|c| {
        if c.is_ascii() {
            return false;
        }
        let up: String = c.to_uppercase().collect();
        let lo: String = c.to_lowercase().collect();
        let s = c.to_string();
        up != s || lo != s
    });
    if needs_unicode_fold {
        let lowered = String::from_utf8_lossy(hay).to_lowercase();
        lowered.contains(needle)
    } else {
        contains_bytes_ci(hay, needle.as_bytes())
    }
}

fn scan_file(path: &Path, term_lower: &str, opts: &DeepOptions) -> Option<String> {
    if !glob_allows(&opts.globs, path) {
        return None;
    }
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    if let Some(max) = opts.max_size {
        if meta.len() > max {
            return None;
        }
    }
    let mut f = std::fs::File::open(path).ok()?;
    let limit = opts.max_size.map(|m| m.saturating_add(1)).unwrap_or(u64::MAX);
    let mut buf: Vec<u8> = Vec::with_capacity(meta.len().min(256 * 1024) as usize);
    {
        use std::io::Read;
        let mut limited = f.by_ref().take(limit);
        limited.read_to_end(&mut buf).ok()?;
    }
    if buf.is_empty() {
        return None;
    }
    // ripgrep 默认跳过二进制文件（前 64 KB 出现 NUL 即视为二进制）。
    if buf[..buf.len().min(64 * 1024)].contains(&0) {
        return None;
    }
    if !contains_literal(&buf, term_lower) {
        return None;
    }
    Some(normalize_path(&path.to_string_lossy()))
}

struct WalkState {
    queue: std::collections::VecDeque<std::path::PathBuf>,
    active: usize,
}

fn search_term(term_lower: &str, opts: std::sync::Arc<DeepOptions>) -> HashSet<String> {
    let mut found: HashSet<String> = HashSet::new();
    if term_lower.is_empty() || opts.roots.is_empty() {
        return found;
    }
    let mut initial: std::collections::VecDeque<std::path::PathBuf> =
        std::collections::VecDeque::new();
    for root in &opts.roots {
        let meta = match std::fs::metadata(root) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.is_dir() {
            initial.push_back(root.clone());
        } else if meta.is_file() {
            if let Some(hit) = scan_file(root, term_lower, &opts) {
                found.insert(hit);
            }
        }
    }
    if initial.is_empty() {
        return found;
    }
    let state = std::sync::Arc::new((
        std::sync::Mutex::new(WalkState {
            queue: initial,
            active: 0,
        }),
        std::sync::Condvar::new(),
    ));
    let results = std::sync::Arc::new(std::sync::Mutex::new(found));
    let term_arc = std::sync::Arc::new(term_lower.to_string());
    let nthreads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 8);
    let mut handles = Vec::new();
    for _ in 0..nthreads {
        let state = std::sync::Arc::clone(&state);
        let results = std::sync::Arc::clone(&results);
        let opts = std::sync::Arc::clone(&opts);
        let term = std::sync::Arc::clone(&term_arc);
        handles.push(std::thread::spawn(move || loop {
            let dir = {
                let (lock, cv) = &*state;
                let mut st = lock.lock().unwrap_or_else(|p| p.into_inner());
                loop {
                    if let Some(d) = st.queue.pop_front() {
                        st.active += 1;
                        break d;
                    }
                    if st.active == 0 {
                        cv.notify_all();
                        return;
                    }
                    st = cv.wait(st).unwrap_or_else(|p| p.into_inner());
                }
            };
            let mut subdirs: Vec<std::path::PathBuf> = Vec::new();
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for ent in rd.flatten() {
                    let path = ent.path();
                    let meta = match std::fs::symlink_metadata(&path) {
                        Ok(m) => m,
                        Err(_) => continue,
                    };
                    if meta.is_dir() {
                        subdirs.push(path);
                    } else if meta.is_file() {
                        if let Some(hit) = scan_file(&path, &term, &opts) {
                            results
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .insert(hit);
                        }
                    }
                }
            }
            {
                let (lock, cv) = &*state;
                let mut st = lock.lock().unwrap_or_else(|p| p.into_inner());
                st.active -= 1;
                for d in subdirs {
                    st.queue.push_back(d);
                }
                cv.notify_all();
            }
        }));
    }
    for h in handles {
        let _ = h.join();
    }
    std::sync::Arc::try_unwrap(results)
        .ok()
        .map(|m| m.into_inner().unwrap_or_else(|p| p.into_inner()))
        .unwrap_or_default()
}

pub fn deep_group(group: &ContentGroup, roots: Option<&[String]>) -> HashSet<String> {
    let opts = std::sync::Arc::new(deep_options(roots));
    let mut cache: HashMap<String, HashSet<String>> = HashMap::new();
    let mut get = |term: &str| -> HashSet<String> {
        let key = term.to_lowercase();
        if key.is_empty() {
            return HashSet::new();
        }
        if !cache.contains_key(&key) {
            let set = search_term(&key, std::sync::Arc::clone(&opts));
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
