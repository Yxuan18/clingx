//! 索引自动刷新守护进程：FSEvents 监听 + 防抖 + 重建索引。
//!
//! 由菜单栏 helper 启动：`clingx watch --db DB [--root DIR]... [--debounce SECS]`。
//! 监听索引根目录（或显式传入的 roots），忽略索引数据库目录、临时目录、
//! 扫描跳过目录以及常见噪声目录；最后一次变化后静默 `debounce` 秒再重建，
//! 并通过 stdout 逐行 JSON 向 helper 报告构建状态：
//!   {"event":"watch-ready","roots":[...]}
//!   {"event":"build-start","roots":[...]}
//!   {"event":"build-done","ok":true,"files":N,"dirs":M,"durationMs":...,"mode":"incremental|full","db":"..."}
//!   {"event":"build-done","ok":false,"error":"..."}
//!   {"event":"error","message":"..."}

use std::ffi::{c_char, c_void, CStr, CString};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use crate::index;
use crate::json;

type CFStringRef = *const c_void;
type CFArrayRef = *const c_void;
type CFRunLoopRef = *const c_void;
type CFRunLoopModeRef = *const c_void;
type FSEventStreamRef = *mut c_void;
type FSEventStreamEventId = u64;

const FSEVENT_FLAG_MUST_SCAN_SUBDIRS: u32 = 0x0000_0001;
const FSEVENT_FLAG_USER_DROPPED: u32 = 0x0000_0002;
const FSEVENT_FLAG_KERNEL_DROPPED: u32 = 0x0000_0004;
const FSEVENT_FLAG_EVENT_IDS_WRAPPED: u32 = 0x0000_0008;
const FSEVENT_FLAG_ROOT_CHANGED: u32 = 0x0000_0020;

const FSEVENT_STREAM_FLAG_FILE_EVENTS: u32 = 0x0000_0010;
const FSEVENT_STREAM_FLAG_WATCH_ROOT: u32 = 0x0000_0004;

const KCF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const KFSEVENT_STREAM_EVENT_ID_SINCE_NOW: FSEventStreamEventId = 0xFFFF_FFFF_FFFF_FFFF;

type FSEventStreamCallback = extern "C" fn(
    stream_ref: FSEventStreamRef,
    client_info: *mut c_void,
    num_events: usize,
    event_paths: *mut c_void,
    event_flags: *const u32,
    event_ids: *const FSEventStreamEventId,
);

#[repr(C)]
struct FSEventStreamContext {
    version: isize,
    info: *mut c_void,
    retain: Option<extern "C" fn(*const c_void) -> *const c_void>,
    release: Option<extern "C" fn(*const c_void)>,
    copy_description: Option<extern "C" fn(*const c_void) -> CFStringRef>,
}

#[allow(non_snake_case)]
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFStringCreateWithCString(
        alloc: *const c_void,
        c_str: *const c_char,
        encoding: u32,
    ) -> CFStringRef;
    fn CFArrayCreate(
        alloc: *const c_void,
        values: *const *const c_void,
        num_values: isize,
        callbacks: *const c_void,
    ) -> CFArrayRef;
    fn CFRelease(cf: *const c_void);
    fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    fn CFRunLoopRun();
    static kCFTypeArrayCallBacks: u8;
    static kCFRunLoopDefaultMode: CFStringRef;
}

#[allow(non_snake_case)]
#[link(name = "CoreServices", kind = "framework")]
extern "C" {
    fn FSEventStreamCreate(
        alloc: *const c_void,
        callback: FSEventStreamCallback,
        context: *const FSEventStreamContext,
        paths_to_watch: CFArrayRef,
        since_when: FSEventStreamEventId,
        latency: f64,
        flags: u32,
    ) -> FSEventStreamRef;
    fn FSEventStreamScheduleWithRunLoop(
        stream_ref: FSEventStreamRef,
        run_loop: CFRunLoopRef,
        run_loop_mode: CFRunLoopModeRef,
    );
    fn FSEventStreamStart(stream_ref: FSEventStreamRef) -> u8;
    fn FSEventStreamInvalidate(stream_ref: FSEventStreamRef);
    fn FSEventStreamRelease(stream_ref: FSEventStreamRef);
}

enum Msg {
    Events {
        paths: Vec<String>,
        flags: Vec<u32>,
    },
    Failed(String),
}

extern "C" fn fsevent_callback(
    _stream: FSEventStreamRef,
    client_info: *mut c_void,
    num_events: usize,
    event_paths: *mut c_void,
    event_flags: *const u32,
    _event_ids: *const FSEventStreamEventId,
) {
    if client_info.is_null() || event_paths.is_null() || event_flags.is_null() {
        return;
    }
    let tx = unsafe { &*(client_info as *const mpsc::Sender<Msg>) };
    let raw_paths =
        unsafe { std::slice::from_raw_parts(event_paths as *const *const c_char, num_events) };
    let raw_flags = unsafe { std::slice::from_raw_parts(event_flags, num_events) };
    let mut paths = Vec::with_capacity(num_events);
    let mut flags = Vec::with_capacity(num_events);
    for i in 0..num_events {
        let p = raw_paths[i];
        if p.is_null() {
            continue;
        }
        if let Ok(s) = unsafe { CStr::from_ptr(p) }.to_str() {
            paths.push(s.to_string());
            flags.push(raw_flags[i]);
        }
    }
    let _ = tx.send(Msg::Events { paths, flags });
}

/// 把路径规范化为 FSEvents 使用的形式（解析符号链接；不存在的路径做词法规范化）。
pub fn canonical_watch_path(path: &str) -> String {
    let normalized = crate::query::normalize_path(path);
    if let Ok(real) = fs::canonicalize(&normalized) {
        return real.to_string_lossy().to_string();
    }
    // 路径尚不存在（例如数据库目录/文件还没创建，或文件刚被删除）：找到最近的
    // 已存在祖先做规范化，再补上剩余部分，保证 /tmp → /private/tmp 仍一致。
    let mut cur = PathBuf::from(&normalized);
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    loop {
        let Some(parent) = cur.parent() else { break };
        if parent == cur {
            break;
        }
        if let Some(name) = cur.file_name() {
            suffix.push(name.to_os_string());
        }
        if let Ok(real) = fs::canonicalize(parent) {
            let mut out = real;
            for part in suffix.iter().rev() {
                out.push(part);
            }
            return out.to_string_lossy().to_string();
        }
        cur = parent.to_path_buf();
    }
    normalized
}

fn under_prefix(path: &str, prefix: &str) -> bool {
    if prefix == "/" {
        return path.starts_with('/');
    }
    path == prefix
        || (path.starts_with(prefix) && path.as_bytes().get(prefix.len()) == Some(&b'/'))
}

/// 计算要忽略的规范路径前缀。`watch_roots` 是规范化后的监听根。
/// 如果某个监听根显式位于临时目录/跳过目录之下，则不忽略该前缀，保证仍然能收到事件。
pub fn ignored_prefixes(watch_roots: &[String], db_path: Option<&str>, home: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |p: String| {
        if p.is_empty() || p == "/" {
            return;
        }
        if !out.contains(&p) {
            out.push(p);
        }
    };
    if let Some(db) = db_path {
        if !db.is_empty() {
            let db_c = canonical_watch_path(db);
            if let Some(dir) = Path::new(&db_c).parent().map(|p| p.to_string_lossy().to_string()) {
                if watch_roots.iter().any(|r| under_prefix(r, &dir)) {
                    // 监听根位于数据库目录内（或就是数据库目录）：不能忽略整个目录，
                    // 否则收不到任何事件；只忽略数据库文件本身，临时文件由
                    // path_is_ignored 的 .index-*.tmp 规则忽略。
                    push(db_c);
                } else {
                    push(dir);
                }
            }
        }
    }
    let skip_dirs = [
        "/System/Volumes",
        "/Volumes",
        "/dev",
        "/private/var/folders",
        "/private/tmp",
        "/tmp",
        "/private/var/log",
        "/private/var/db",
        "/private/var/tmp",
        "/Library/Caches",
        "/Library/Logs",
    ];
    let noisy = [
        format!("{}/Library/Caches", home),
        format!("{}/Library/Logs", home),
        format!("{}/Library/Saved Application State", home),
        format!("{}/Library/Developer", home),
        format!("{}/Library/Developer/CoreSimulator", home),
        format!("{}/Library/Application Support", home),
        format!("{}/Library/Containers", home),
        format!("{}/Library/Group Containers", home),
        format!("{}/Library/HTTPStorages", home),
        format!("{}/Library/WebKit", home),
        format!("{}/Library/Metadata", home),
        format!("{}/Library/Safari", home),
    ];
    for raw in skip_dirs.iter().map(|s| s.to_string()).chain(noisy.into_iter()) {
        let ig = canonical_watch_path(&raw);
        if ig == "/" || ig.is_empty() {
            continue;
        }
        // 显式索引根在该目录之内/相等时保留监听。
        if watch_roots.iter().any(|r| under_prefix(r, &ig)) {
            continue;
        }
        push(ig);
    }
    out
}

/// 是否属于被忽略的路径（输入应是规范化路径）。
pub fn path_is_ignored(canonical_path: &str, ignored: &[String]) -> bool {
    if let Some(name) = Path::new(canonical_path)
        .file_name()
        .and_then(|n| n.to_str())
    {
        if name.starts_with(".index-") && name.ends_with(".tmp") {
            return true;
        }
    }
    ignored.iter().any(|pre| under_prefix(canonical_path, pre))
}

fn must_scan(flag: u32) -> bool {
    flag & (FSEVENT_FLAG_MUST_SCAN_SUBDIRS
        | FSEVENT_FLAG_USER_DROPPED
        | FSEVENT_FLAG_KERNEL_DROPPED
        | FSEVENT_FLAG_EVENT_IDS_WRAPPED
        | FSEVENT_FLAG_ROOT_CHANGED)
        != 0
}

fn start_fsevents(watch_paths: &[String], tx: mpsc::Sender<Msg>) -> thread::JoinHandle<()> {
    let paths = watch_paths.to_vec();
    thread::spawn(move || {
        let mut cf_strings: Vec<CFStringRef> = Vec::new();
        let mut cstrings: Vec<CString> = Vec::new();
        for p in &paths {
            let c = match CString::new(p.as_str()) {
                Ok(c) => c,
                Err(_) => continue,
            };
            let cf = unsafe {
                CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), KCF_STRING_ENCODING_UTF8)
            };
            if !cf.is_null() {
                cstrings.push(c);
                cf_strings.push(cf);
            }
        }
        if cf_strings.is_empty() {
            let _ = tx.send(Msg::Failed("没有可监听的目录".to_string()));
            return;
        }
        let values: Vec<*const c_void> = cf_strings.iter().map(|s| *s).collect();
        let array = unsafe {
            CFArrayCreate(
                std::ptr::null(),
                values.as_ptr(),
                values.len() as isize,
                &kCFTypeArrayCallBacks as *const u8 as *const c_void,
            )
        };
        if array.is_null() {
            for s in &cf_strings {
                unsafe { CFRelease(*s) };
            }
            let _ = tx.send(Msg::Failed("无法创建监听路径数组".to_string()));
            return;
        }
        let info = Box::leak(Box::new(tx.clone())) as *const mpsc::Sender<Msg> as *mut c_void;
        let ctx = FSEventStreamContext {
            version: 0,
            info,
            retain: None,
            release: None,
            copy_description: None,
        };
        let flags = FSEVENT_STREAM_FLAG_FILE_EVENTS | FSEVENT_STREAM_FLAG_WATCH_ROOT | 0x2; // NoDefer
        let stream = unsafe {
            FSEventStreamCreate(
                std::ptr::null(),
                fsevent_callback,
                &ctx,
                array,
                KFSEVENT_STREAM_EVENT_ID_SINCE_NOW,
                2.0,
                flags,
            )
        };
        unsafe { CFRelease(array) };
        for s in &cf_strings {
            unsafe { CFRelease(*s) };
        }
        if stream.is_null() {
            let _ = tx.send(Msg::Failed("FSEventStreamCreate 失败".to_string()));
            return;
        }
        unsafe {
            let rl = CFRunLoopGetCurrent();
            FSEventStreamScheduleWithRunLoop(stream, rl, kCFRunLoopDefaultMode);
            if FSEventStreamStart(stream) == 0 {
                FSEventStreamInvalidate(stream);
                FSEventStreamRelease(stream);
                let _ = tx.send(Msg::Failed("FSEventStreamStart 失败".to_string()));
                return;
            }
            CFRunLoopRun();
        }
    })
}

fn emit_line(line: &str) {
    println!("{}", line);
    let _ = io::stdout().flush();
}

fn roots_json(roots: &[String]) -> String {
    format!(
        "[{}]",
        roots
            .iter()
            .map(|r| json::quote(r))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn read_index_roots(db: &str) -> Vec<String> {
    match index::Index::open(db) {
        Ok(idx) => idx
            .roots()
            .split('\n')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// 把 FSEvents 返回的规范路径映射回索引使用的根路径（例如 /private/tmp/x →
/// /tmp/x），这样增量更新能和磁盘上的索引条目前缀一致。
fn to_index_path(raw: &str, canonical: &str, root_pairs: &[(String, String)]) -> String {
    for (build, watch) in root_pairs {
        if under_prefix(canonical, watch) {
            let rest = &canonical[watch.len()..];
            let base = build.trim_end_matches('/');
            if rest.is_empty() {
                return build.clone();
            }
            return format!("{}{}", base, rest);
        }
    }
    let norm = crate::query::normalize_path(raw);
    if root_pairs.iter().any(|(build, _)| under_prefix(&norm, build)) {
        return norm;
    }
    canonical.to_string()
}

fn collect_events(
    paths: &[String],
    flags: &[u32],
    ignored: &[String],
    root_pairs: &[(String, String)],
    pending: &mut Vec<String>,
    pending_full: &mut bool,
) -> bool {
    let any_must_scan = flags.iter().any(|f| must_scan(*f));
    if any_must_scan {
        *pending_full = true;
    }
    if paths.is_empty() {
        return any_must_scan;
    }
    let mut relevant = any_must_scan;
    for raw in paths {
        let canon = canonical_watch_path(raw);
        if path_is_ignored(&canon, ignored) {
            continue;
        }
        relevant = true;
        let index_path = to_index_path(raw, &canon, root_pairs);
        if !pending.contains(&index_path) {
            if pending.len() < 4096 {
                pending.push(index_path);
            } else {
                *pending_full = true;
            }
        }
    }
    relevant
}

fn handle_msg(
    msg: Msg,
    ignored: &[String],
    root_pairs: &[(String, String)],
    debounce: Duration,
    deadline: &mut Option<Instant>,
    pending: &mut Vec<String>,
    pending_full: &mut bool,
) -> i32 {
    match msg {
        Msg::Events { paths, flags } => {
            if collect_events(&paths, &flags, ignored, root_pairs, pending, pending_full) {
                let cand = Instant::now() + debounce;
                *deadline = Some(match *deadline {
                    Some(d) => d.max(cand),
                    None => cand,
                });
            }
            0
        }
        Msg::Failed(e) => {
            emit_line(&format!(
                "{{\"event\":\"error\",\"message\":{}}}",
                json::quote(&e)
            ));
            1
        }
    }
}

/// `clingx watch` 入口。
pub fn run(db: &str, roots_arg: &[String], debounce_secs: f64, min_interval_secs: f64) -> i32 {
    let db_path = index::db_path(Some(db));
    let build_roots: Vec<String> = if !roots_arg.is_empty() {
        roots_arg.to_vec()
    } else {
        let from_index = read_index_roots(&db_path);
        if from_index.is_empty() {
            index::discover_roots(&[])
        } else {
            from_index
        }
    };
    if build_roots.is_empty() {
        emit_line(&format!(
            "{{\"event\":\"error\",\"message\":{}}}",
            json::quote("没有可监听的索引根目录")
        ));
        return 1;
    }
    let watch_roots: Vec<String> = {
        let mut v: Vec<String> = build_roots
            .iter()
            .filter(|r| Path::new(r.as_str()).exists())
            .map(|r| canonical_watch_path(r))
            .collect();
        let mut seen = Vec::new();
        v.retain(|p| {
            if seen.contains(p) {
                false
            } else {
                seen.push(p.clone());
                true
            }
        });
        v
    };
    if watch_roots.is_empty() {
        emit_line(&format!(
            "{{\"event\":\"error\",\"message\":{}}}",
            json::quote("没有可监听的索引根目录（索引根不存在或未挂载）")
        ));
        return 1;
    }
    let root_pairs: Vec<(String, String)> = build_roots
        .iter()
        .map(|b| (b.clone(), canonical_watch_path(b)))
        .collect();
    let ignored = ignored_prefixes(&watch_roots, Some(&db_path), &index::home_dir());

    let (tx, rx) = mpsc::channel::<Msg>();
    let _handle = start_fsevents(&watch_roots, tx);
    emit_line(&format!(
        "{{\"event\":\"watch-ready\",\"roots\":{},\"ignored\":{}}}",
        roots_json(&watch_roots),
        roots_json(&ignored)
    ));

    let debounce = Duration::from_secs_f64(if debounce_secs > 0.05 { debounce_secs } else { 0.05 });
    let min_interval = Duration::from_secs_f64(if min_interval_secs > 0.0 { min_interval_secs } else { 0.0 });
    let mut last_build: Option<Instant> = None;
    let mut deadline: Option<Instant> = None;
    let mut pending_paths: Vec<String> = Vec::new();
    let mut pending_full = false;
    loop {
        if let Some(dl) = deadline {
            let now = Instant::now();
            if now >= dl {
                if let Some(last) = last_build {
                    let earliest = last + min_interval;
                    if now < earliest {
                        deadline = Some(earliest);
                        continue;
                    }
                }
                deadline = None;
                let changed = std::mem::take(&mut pending_paths);
                let force_full = std::mem::take(&mut pending_full);
                emit_line(&format!(
                    "{{\"event\":\"build-start\",\"roots\":{}}}",
                    roots_json(&build_roots)
                ));
                let started = Instant::now();
                let mut progress = |_: u64| {};
                let missing_roots: Vec<String> = build_roots
                    .iter()
                    .filter(|r| !Path::new(r.as_str()).is_dir())
                    .cloned()
                    .collect();
                let missing_err = || {
                    io::Error::new(
                        io::ErrorKind::Other,
                        format!(
                            "部分索引根目录不存在或未挂载，跳过完整重建以保留旧条目：{}",
                            missing_roots.join(", ")
                        ),
                    )
                };
                let outcome: io::Result<(index::BuildInfo, &'static str)> =
                    if force_full || changed.is_empty() {
                        if !missing_roots.is_empty() {
                            Err(missing_err())
                        } else {
                            index::build(&db_path, &build_roots, &mut progress)
                                .map(|info| (info, "full"))
                        }
                    } else {
                        match index::update_paths(&db_path, &build_roots, &changed) {
                            Ok(index::UpdateOutcome::Updated(info)) => Ok((info, "incremental")),
                            Ok(index::UpdateOutcome::NeedFull) => {
                                if !missing_roots.is_empty() {
                                    Err(missing_err())
                                } else {
                                    index::build(&db_path, &build_roots, &mut progress)
                                        .map(|info| (info, "full"))
                                }
                            }
                            Err(e) => Err(e),
                        }
                    };
                last_build = Some(Instant::now());
                let elapsed_ms = started.elapsed().as_millis() as u64;
                match outcome {
                    Ok((info, mode)) => emit_line(&format!(
                        "{{\"event\":\"build-done\",\"ok\":true,\"files\":{},\"dirs\":{},\"durationMs\":{},\"mode\":{},\"db\":{}}}",
                        info.files,
                        info.dirs,
                        elapsed_ms,
                        json::quote(mode),
                        json::quote(&info.db)
                    )),
                    Err(e) => emit_line(&format!(
                        "{{\"event\":\"build-done\",\"ok\":false,\"error\":{}}}",
                        json::quote(&e.to_string())
                    )),
                }
                continue;
            }
            match rx.recv_timeout(dl - now) {
                Ok(msg) => {
                    let code = handle_msg(msg, &ignored, &root_pairs, debounce, &mut deadline, &mut pending_paths, &mut pending_full);
                    if code != 0 {
                        return code;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return 1,
            }
        } else {
            match rx.recv() {
                Ok(msg) => {
                    let code = handle_msg(msg, &ignored, &root_pairs, debounce, &mut deadline, &mut pending_paths, &mut pending_full);
                    if code != 0 {
                        return code;
                    }
                }
                Err(_) => return 1,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_noisy_and_db_dirs() {
        let roots = vec!["/".to_string()];
        let ig = ignored_prefixes(
            &roots,
            Some("/Users/example/Library/Application Support/clingx/index.bin"),
            "/Users/example",
        );
        assert!(path_is_ignored("/Users/example/Library/Caches/foo", &ig));
        assert!(path_is_ignored("/System/Volumes/Data/x", &ig));
        assert!(path_is_ignored(
            "/Users/example/Library/Application Support/clingx/index.bin",
            &ig
        ));
        assert!(path_is_ignored(
            "/private/tmp/db/.index-123-456.tmp",
            &ig
        ));
        assert!(!path_is_ignored("/Users/example/Documents/a.txt", &ig));
        assert!(!path_is_ignored("/Users/example/Library/Mail/inbox", &ig));
    }

    #[test]
    fn keeps_root_nested_under_db_dir() {
        let db = "/private/tmp/clingx-db-root/index.bin";
        let roots = vec!["/private/tmp/clingx-db-root/root".to_string()];
        let ig = ignored_prefixes(&roots, Some(db), "/Users/example");
        assert!(!path_is_ignored("/private/tmp/clingx-db-root/root/a.txt", &ig));
        // 根就是数据库目录本身时，也不能把整个根忽略掉。
        let roots_eq = vec!["/private/tmp/clingx-db-root".to_string()];
        let ig_eq = ignored_prefixes(&roots_eq, Some(db), "/Users/example");
        assert!(!path_is_ignored("/private/tmp/clingx-db-root/a.txt", &ig_eq));
        assert!(path_is_ignored(db, &ig_eq));
        assert!(path_is_ignored(
            "/private/tmp/clingx-db-root/.index-9-9.tmp",
            &ig_eq
        ));
    }

    #[test]
    fn keeps_explicit_root_inside_skipped_dir() {
        let roots = vec!["/private/tmp/myroot".to_string()];
        let ig = ignored_prefixes(&roots, None, "/Users/example");
        assert!(!path_is_ignored("/private/tmp/myroot/a.txt", &ig));
        assert!(path_is_ignored("/dev/null", &ig));
    }

    #[test]
    fn keeps_explicit_root_inside_home_cache() {
        let roots = vec!["/Users/example/Library/Caches/myindex".to_string()];
        let ig = ignored_prefixes(&roots, None, "/Users/example");
        assert!(!path_is_ignored("/Users/example/Library/Caches/myindex/x", &ig));
    }

    #[test]
    fn collect_events_maps_paths_and_honors_flags() {
        let dir = std::env::temp_dir().join(format!("clingx-watch-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.txt");
        fs::write(&file, b"x").unwrap();
        let build_root = dir.to_string_lossy().to_string();
        let canon = canonical_watch_path(&build_root);
        let root_pairs = vec![(build_root.clone(), canon.clone())];
        let ignored = vec!["/System/Volumes".to_string()];
        let file_canon = canonical_watch_path(&file.to_string_lossy());
        let file_index = build_root.clone() + "/a.txt";

        let mut pending = Vec::new();
        let mut full = false;
        assert!(collect_events(
            &[file_canon.clone(), file_canon.clone(), "/System/Volumes/Data/x".to_string()],
            &[0x10, 0x10, 0x10],
            &ignored,
            &root_pairs,
            &mut pending,
            &mut full,
        ));
        assert_eq!(pending, vec![file_index.clone()]);
        assert!(!full);

        // 被忽略路径上的 MUST_SCAN/丢事件标记也必须触发完整重建。
        let mut pending = Vec::new();
        let mut full = false;
        assert!(collect_events(
            &["/System/Volumes/Data/x".to_string()],
            &[FSEVENT_FLAG_MUST_SCAN_SUBDIRS],
            &ignored,
            &root_pairs,
            &mut pending,
            &mut full,
        ));
        assert!(full);
        assert!(pending.is_empty());

        // 空路径 + MUST_SCAN。
        let mut pending = Vec::new();
        let mut full = false;
        assert!(collect_events(
            &[],
            &[FSEVENT_FLAG_MUST_SCAN_SUBDIRS],
            &ignored,
            &root_pairs,
            &mut pending,
            &mut full,
        ));
        assert!(full);

        // 全部忽略且无必须扫描标记 → 无关事件。
        let mut pending = Vec::new();
        let mut full = false;
        assert!(!collect_events(
            &["/System/Volumes/Data/x".to_string()],
            &[0x10],
            &ignored,
            &root_pairs,
            &mut pending,
            &mut full,
        ));
        assert!(!full);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn canonical_watch_path_handles_missing_paths() {
        let dir = std::env::temp_dir().join(format!("clingx-watch-canon-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("does-not-exist").join("file.txt");
        let got = canonical_watch_path(&missing.to_string_lossy());
        let dir_canon = fs::canonicalize(&dir).unwrap();
        assert_eq!(got, dir_canon.join("does-not-exist").join("file.txt").to_string_lossy());
        let _ = fs::remove_dir_all(&dir);
    }
}
