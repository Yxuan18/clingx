//! 全盘文件名索引：单一紧凑二进制文件 + mmap。
//!
//! 布局（全部小端）：
//!   [0..128)   头部（magic "CLINGX01"、版本、计数、各段偏移）
//!   [128..192) v2 扩展头部：atime_off、btime_off
//!   names 段    名称小写：u32 偏移表(count+1) 对齐到 8 后接 UTF-8 文本
//!   paths 段    路径：u32 偏移表(count+1) 对齐到 8 后接 UTF-8 文本
//!   is_dir      每项 1 字节
//!   size        每项 u64
//!   mtime       每项 f64 的位模式（u64）
//!   atime       每项 f64 位模式（u64，v2）
//!   btime       每项 f64 位模式（u64，v2，创建时间）
//!   roots       换行分隔的根目录 UTF-8 文本
//!
//! 版本 1 的旧索引仍可读取（dm:/dupe: 可用，dc:/da: 会提示重建）。
//!
//! 条目按路径字节序排序，因此按路径查找是二分查找，in: 目录过滤是连续区间。

use std::collections::{HashSet, VecDeque};
use std::ffi::{c_void, OsString};
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::query::normalize_path;

extern "C" {
    fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> i32;
}

const PROT_READ: i32 = 1;
const MAP_PRIVATE: i32 = 2;

pub const MAGIC: &[u8; 8] = b"CLINGX01";
pub const VERSION: u32 = 2;
pub const HEADER_SIZE: usize = 192;
pub const V1_HEADER_SIZE: usize = 128;
// v2 头部的保留字节 [144..152)：非零时保存整份索引的 FNV-1a 64 校验和
// （计算时跳过这 8 个字节）；旧索引该字段为 0，按 legacy 兼容读取。
pub const CHECKSUM_OFF: usize = 144;

const SKIP_DIRS: [&str; 4] = ["/System/Volumes", "/Volumes", "/dev", "/private/var/folders"];

pub fn home_dir() -> String {
    std::env::var("HOME").unwrap_or_else(|_| ".".to_string())
}

pub fn expand_user(path: &str) -> String {
    if path == "~" {
        return home_dir();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return format!("{}/{}", home_dir(), rest);
    }
    path.to_string()
}

fn to_abs(path: &str) -> String {
    let expanded = expand_user(path);
    let p = PathBuf::from(&expanded);
    let abs = if p.is_absolute() {
        p
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(p)
    };
    normalize_path(&abs.to_string_lossy())
}

pub fn db_path(override_path: Option<&str>) -> String {
    if let Some(v) = override_path {
        if !v.is_empty() {
            return to_abs(v);
        }
    }
    if let Ok(env) = std::env::var("CLINGX_DB") {
        if !env.is_empty() {
            return to_abs(&env);
        }
    }
    format!("{}/Library/Application Support/clingx/index.bin", home_dir())
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

fn harden_parent_dir(parent: &Path) {
    // 默认数据目录改为仅当前用户可访问（0700）；自定义路径不改动父目录权限。
    if parent.ends_with("Application Support/clingx") {
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }
}

#[inline]
fn align8(x: usize) -> usize {
    (x + 7) & !7
}

fn read_u64(h: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(h[off..off + 8].try_into().unwrap())
}

pub fn commafy(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(*b as char);
    }
    out
}

// ---------------------------------------------------------------------------
// 构建

struct Entry {
    path: String,
    name_lower: String,
    is_dir: bool,
    size: u64,
    mtime: f64,
    atime: f64,
    btime: f64,
}

pub struct BuildInfo {
    pub db: String,
    pub files: u64,
    pub dirs: u64,
    pub duration_s: f64,
}


pub fn discover_roots(extra: &[String]) -> Vec<String> {
    if !extra.is_empty() {
        let mut roots: Vec<String> = Vec::new();
        for item in extra {
            let abs = to_abs(item);
            if Path::new(&abs).is_dir() && !roots.contains(&abs) {
                roots.push(abs);
            }
        }
        return roots;
    }
    let mut roots: Vec<String> = Vec::new();
    if Path::new("/").is_dir() {
        roots.push("/".to_string());
    }
    let root_stat = fs::metadata("/").ok();
    if let Ok(rd) = fs::read_dir("/Volumes") {
        let mut paths: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let ft = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if ft.file_type().is_symlink() || !ft.is_dir() {
                continue;
            }
            if name == "Recovery" {
                continue;
            }
            if let Some(rs) = &root_stat {
                if let Ok(st) = fs::metadata(&path) {
                    if st.dev() == rs.dev() && st.ino() == rs.ino() {
                        continue;
                    }
                }
            }
            let s = path.to_string_lossy().to_string();
            if !roots.contains(&s) {
                roots.push(s);
            }
        }
    }
    roots
}

fn old_entry_at(old: &Index, i: usize) -> Entry {
    Entry {
        path: old.path(i).to_string(),
        name_lower: old.name_lower(i).to_string(),
        is_dir: old.is_dir(i),
        size: old.size(i),
        mtime: old.mtime(i),
        atime: old.atime(i).unwrap_or(0.0),
        btime: old.btime(i).unwrap_or(0.0),
    }
}

fn copy_old_subtree(
    old: &Index,
    dir: &str,
    skip: &HashSet<String>,
    out: &mut Vec<Entry>,
) {
    let prefix = if dir == "/" {
        "/".to_string()
    } else {
        format!("{}/", dir.trim_end_matches('/'))
    };
    let mut i = old.lower_bound_path(&prefix);
    while i < old.count() {
        let p = old.path(i);
        if !p.starts_with(&prefix) {
            break;
        }
        if !skip.contains(p) {
            out.push(old_entry_at(old, i));
        }
        i += 1;
    }
}

fn is_permission_denied(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::PermissionDenied)
        || matches!(e.raw_os_error(), Some(1) | Some(13))
}

fn walk_roots_legacy(
    roots: &[String],
    skip: &HashSet<String>,
    progress: &mut dyn FnMut(u64),
    old: Option<&Index>,
) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::with_capacity(1_600_000);
    for root in roots {
        let root_stat = match fs::metadata(root) {
            Ok(s) => s,
            Err(_) => continue,
        };
        let root_dev = root_stat.dev();
        let mut stack: Vec<PathBuf> = vec![PathBuf::from(root)];
        while let Some(dir) = stack.pop() {
            let rd = match fs::read_dir(&dir) {
                Ok(r) => r,
                Err(e) => {
                    // 没有完全磁盘访问权限时，保留旧索引里该目录的条目，避免助手
                    // 自动刷新把 ~/Library 等受保护目录从索引中抹掉。
                    if let Some(old_idx) = old {
                        if is_permission_denied(&e) {
                            copy_old_subtree(old_idx, &dir.to_string_lossy(), skip, &mut out);
                        }
                    }
                    continue;
                }
            };
            for dent in rd {
                let dent = match dent {
                    Ok(d) => d,
                    Err(_) => continue,
                };
                let ft = match dent.file_type() {
                    Ok(f) => f,
                    Err(_) => continue,
                };
                if ft.is_symlink() {
                    continue;
                }
                let path = dent.path();
                let path_str = path.to_string_lossy().to_string();
                if skip.contains(&path_str) || SKIP_DIRS.contains(&path_str.as_str()) {
                    continue;
                }
                let m = match dent.metadata() {
                    Ok(m) => m,
                    Err(_) => {
                        if let Some(old_idx) = old {
                            if let Some(j) = old_idx.find_by_path(&path_str) {
                                out.push(old_entry_at(old_idx, j));
                            }
                        }
                        continue;
                    }
                };
                let is_dir = ft.is_dir();
                if is_dir && m.dev() != root_dev {
                    continue;
                }
                let name = match path.file_name() {
                    Some(n) => n.to_string_lossy().to_string(),
                    None => continue,
                };
                let name_lower = name.to_lowercase();
                let ts = |r: io::Result<SystemTime>| -> f64 {
                    r.ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs_f64())
                        .unwrap_or(0.0)
                };
                let mtime = ts(m.modified());
                let atime = ts(m.accessed());
                let btime = ts(m.created());
                out.push(Entry {
                    path: path_str,
                    name_lower,
                    is_dir,
                    size: if is_dir { 0 } else { m.len() },
                    mtime,
                    atime,
                    btime,
                });
                if is_dir {
                    stack.push(path);
                }
            }
            progress(out.len() as u64);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 高速目录扫描：getattrlistbulk 一次系统调用批量取回目录项和元数据，
// 再按目录分片并行遍历。失败或无权限时逐目录回退到 std 实现。

#[repr(C)]
struct AttrList {
    bitmapcount: u16,
    reserved: u16,
    commonattr: u32,
    volattr: u32,
    dirattr: u32,
    fileattr: u32,
    forkattr: u32,
}

extern "C" {
    fn getattrlistbulk(
        dirfd: i32,
        attrlist: *mut AttrList,
        attr_buf: *mut c_void,
        attr_buf_size: usize,
        options: u64,
    ) -> i32;
}

const ATTR_BIT_MAP_COUNT: u16 = 5;
const ATTR_CMN_NAME: u32 = 0x0000_0001;
const ATTR_CMN_DEVID: u32 = 0x0000_0002;
const ATTR_CMN_OBJTYPE: u32 = 0x0000_0008;
const ATTR_CMN_CRTIME: u32 = 0x0000_0200;
const ATTR_CMN_MODTIME: u32 = 0x0000_0400;
const ATTR_CMN_ACCTIME: u32 = 0x0000_1000;
const ATTR_CMN_RETURNED_ATTRS: u32 = 0x8000_0000;
const ATTR_FILE_DATALENGTH: u32 = 0x0000_0200;
const VDIR: u32 = 2;
const VLNK: u32 = 5;

struct BulkEntry {
    name: String,
    name_os: OsString,
    dev: u32,
    is_dir: bool,
    is_symlink: bool,
    size: u64,
    mtime: f64,
    atime: f64,
    btime: f64,
}

fn le_u32(buf: &[u8], off: usize) -> Option<u32> {
    if off.checked_add(4)? > buf.len() {
        return None;
    }
    Some(u32::from_le_bytes(buf[off..off + 4].try_into().ok()?))
}

fn le_i64(buf: &[u8], off: usize) -> Option<i64> {
    if off.checked_add(8)? > buf.len() {
        return None;
    }
    Some(i64::from_le_bytes(buf[off..off + 8].try_into().ok()?))
}

fn timespec_secs(buf: &[u8], off: usize) -> Option<f64> {
    let sec = le_i64(buf, off)?;
    let nsec = le_i64(buf, off + 8)?;
    Some(sec as f64 + nsec as f64 / 1_000_000_000.0)
}

fn parse_bulk_entry(entry: &[u8]) -> Option<BulkEntry> {
    if entry.len() < 24 {
        return None;
    }
    // [0..4) 长度；[4..24) attribute_set_t（common, vol, dir, file, fork）
    let common = le_u32(entry, 4)?;
    let fileattr = le_u32(entry, 16)?;
    if common & ATTR_CMN_NAME == 0 || common & ATTR_CMN_OBJTYPE == 0 {
        return None;
    }
    let mut p = 24usize;
    let name_ref_off = p;
    if common & ATTR_CMN_NAME != 0 {
        p += 8;
    }
    if common & ATTR_CMN_DEVID == 0 {
        return None;
    }
    let dev = le_u32(entry, p)?;
    p += 4;
    let objtype = le_u32(entry, p)?;
    p += 4;
    let mut btime = 0.0;
    if common & ATTR_CMN_CRTIME != 0 {
        btime = timespec_secs(entry, p)?;
        p += 16;
    }
    let mut mtime = 0.0;
    if common & ATTR_CMN_MODTIME != 0 {
        mtime = timespec_secs(entry, p)?;
        p += 16;
    }
    let mut atime = 0.0;
    if common & ATTR_CMN_ACCTIME != 0 {
        atime = timespec_secs(entry, p)?;
        p += 16;
    }
    let is_dir = objtype == VDIR;
    let is_symlink = objtype == VLNK;
    let mut size = 0u64;
    if fileattr & ATTR_FILE_DATALENGTH != 0 {
        let raw = le_i64(entry, p)?;
        if raw > 0 {
            size = raw as u64;
        }
    }
    let name_ref = entry.get(name_ref_off..name_ref_off + 8)?;
    let offset = i32::from_le_bytes(name_ref[0..4].try_into().ok()?) as isize;
    let nlen = u32::from_le_bytes(name_ref[4..8].try_into().ok()?) as usize;
    let name_start = (name_ref_off as isize).checked_add(offset)?;
    if name_start < 0 || name_start as usize >= entry.len() {
        return None;
    }
    let start = name_start as usize;
    let end = start.checked_add(nlen)?.min(entry.len());
    let raw_name = &entry[start..end];
    let raw_name = raw_name.split(|&b| b == 0).next().unwrap_or(&[]);
    if raw_name.is_empty() {
        return None;
    }
    let name = String::from_utf8_lossy(raw_name).into_owned();
    let name_os = OsString::from_vec(raw_name.to_vec());
    Some(BulkEntry {
        name,
        name_os,
        dev,
        is_dir,
        is_symlink,
        size: if is_dir { 0 } else { size },
        mtime,
        atime,
        btime,
    })
}

fn list_dir_bulk(dir: &Path) -> io::Result<Vec<BulkEntry>> {
    let file = File::open(dir)?;
    let fd = file.as_raw_fd();
    let mut attrlist = AttrList {
        bitmapcount: ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: ATTR_CMN_RETURNED_ATTRS
            | ATTR_CMN_NAME
            | ATTR_CMN_DEVID
            | ATTR_CMN_OBJTYPE
            | ATTR_CMN_CRTIME
            | ATTR_CMN_MODTIME
            | ATTR_CMN_ACCTIME,
        volattr: 0,
        dirattr: 0,
        fileattr: ATTR_FILE_DATALENGTH,
        forkattr: 0,
    };
    let mut buf = vec![0u8; 64 * 1024];
    let mut out: Vec<BulkEntry> = Vec::new();
    loop {
        let ret = unsafe {
            getattrlistbulk(
                fd,
                &mut attrlist,
                buf.as_mut_ptr() as *mut c_void,
                buf.len(),
                0,
            )
        };
        if ret == 0 {
            break;
        }
        if ret < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        let mut start = 0usize;
        for _ in 0..ret {
            if start + 4 > buf.len() {
                return Err(invalid("getattrlistbulk 条目越界"));
            }
            let len = u32::from_le_bytes(buf[start..start + 4].try_into().unwrap()) as usize;
            if len < 24 || start + len > buf.len() {
                return Err(invalid("getattrlistbulk 条目长度无效"));
            }
            let entry = &buf[start..start + len];
            match parse_bulk_entry(entry) {
                Some(e) => out.push(e),
                None => return Err(invalid("无法解析 getattrlistbulk 条目")),
            }
            start += len;
        }
    }
    Ok(out)
}

fn scan_dir_std(
    dir: &Path,
    root_dev: u64,
    skip: &HashSet<String>,
    old: Option<&Index>,
    out: &mut Vec<Entry>,
    children: &mut Vec<PathBuf>,
) {
    let rd = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) => {
            if let Some(old_idx) = old {
                if is_permission_denied(&e) {
                    copy_old_subtree(old_idx, &dir.to_string_lossy(), skip, out);
                }
            }
            return;
        }
    };
    for dent in rd {
        let dent = match dent {
            Ok(d) => d,
            Err(_) => continue,
        };
        let ft = match dent.file_type() {
            Ok(f) => f,
            Err(_) => continue,
        };
        if ft.is_symlink() {
            continue;
        }
        let path = dent.path();
        let path_str = path.to_string_lossy().to_string();
        if skip.contains(&path_str) || SKIP_DIRS.contains(&path_str.as_str()) {
            continue;
        }
        let m = match dent.metadata() {
            Ok(m) => m,
            Err(_) => {
                if let Some(old_idx) = old {
                    if let Some(j) = old_idx.find_by_path(&path_str) {
                        out.push(old_entry_at(old_idx, j));
                    }
                }
                continue;
            }
        };
        let is_dir = ft.is_dir();
        if is_dir && m.dev() != root_dev {
            continue;
        }
        let name = match path.file_name() {
            Some(n) => n.to_string_lossy().to_string(),
            None => continue,
        };
        let ts = |r: io::Result<SystemTime>| -> f64 {
            r.ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0)
        };
        out.push(Entry {
            path: path_str,
            name_lower: name.to_lowercase(),
            is_dir,
            size: if is_dir { 0 } else { m.len() },
            mtime: ts(m.modified()),
            atime: ts(m.accessed()),
            btime: ts(m.created()),
        });
        if is_dir {
            children.push(path);
        }
    }
}

fn scan_one_dir(
    dir: &Path,
    root_dev: u64,
    skip: &HashSet<String>,
    old: Option<&Index>,
    out: &mut Vec<Entry>,
    children: &mut Vec<PathBuf>,
) {
    match list_dir_bulk(dir) {
        Ok(bulk) => {
            for b in bulk {
                if b.is_symlink {
                    continue;
                }
                let path = dir.join(&b.name_os);
                let path_str = path.to_string_lossy().to_string();
                if skip.contains(&path_str) || SKIP_DIRS.contains(&path_str.as_str()) {
                    continue;
                }
                if b.is_dir && b.dev as u64 != root_dev {
                    continue;
                }
                out.push(Entry {
                    path: path_str,
                    name_lower: b.name.to_lowercase(),
                    is_dir: b.is_dir,
                    size: if b.is_dir { 0 } else { b.size },
                    mtime: b.mtime,
                    atime: b.atime,
                    btime: b.btime,
                });
                if b.is_dir {
                    children.push(path);
                }
            }
        }
        Err(e) => {
            if is_permission_denied(&e) {
                if let Some(old_idx) = old {
                    copy_old_subtree(old_idx, &dir.to_string_lossy(), skip, out);
                }
                return;
            }
            scan_dir_std(dir, root_dev, skip, old, out, children);
        }
    }
}

struct WalkTask {
    dir: PathBuf,
    root_dev: u64,
}

struct WalkState {
    queue: VecDeque<WalkTask>,
    active: usize,
    done: bool,
}

fn walk_roots_parallel(
    roots: &[String],
    skip: &HashSet<String>,
    old: Option<&Index>,
) -> Vec<Entry> {
    let mut roots_with_dev: Vec<(PathBuf, u64)> = Vec::new();
    for root in roots {
        if let Ok(st) = fs::metadata(root) {
            roots_with_dev.push((PathBuf::from(root), st.dev()));
        }
    }
    if roots_with_dev.is_empty() {
        return Vec::new();
    }
    let workers = std::env::var("CLINGX_INDEX_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                .clamp(1, 8)
        });
    let state = Mutex::new(WalkState {
        queue: roots_with_dev
            .into_iter()
            .map(|(dir, root_dev)| WalkTask { dir, root_dev })
            .collect(),
        active: 0,
        done: false,
    });
    let cond = Condvar::new();
    let results: Vec<Vec<Entry>> = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..workers {
            handles.push(scope.spawn(|| {
                let mut out: Vec<Entry> = Vec::new();
                loop {
                    let task = {
                        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if let Some(t) = st.queue.pop_front() {
                                st.active += 1;
                                break Some(t);
                            }
                            if st.done || st.active == 0 {
                                st.done = true;
                                cond.notify_all();
                                break None;
                            }
                            st = cond.wait(st).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let task = match task {
                        Some(t) => t,
                        None => break,
                    };
                    let mut children: Vec<PathBuf> = Vec::new();
                    // 单个目录扫描即使 panic 也不能让 active 计数泄漏、拖死其他 worker。
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        scan_one_dir(&task.dir, task.root_dev, skip, old, &mut out, &mut children);
                    }));
                    {
                        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                        for child in children {
                            st.queue.push_back(WalkTask {
                                dir: child,
                                root_dev: task.root_dev,
                            });
                        }
                        st.active -= 1;
                        if st.active == 0 && st.queue.is_empty() {
                            st.done = true;
                        }
                        cond.notify_all();
                    }
                }
                out
            }));
        }
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_default())
            .collect()
    });
    let total: usize = results.iter().map(|v| v.len()).sum();
    let mut out: Vec<Entry> = Vec::with_capacity(total);
    for part in results {
        out.extend(part);
    }
    out
}

fn walk_roots(
    roots: &[String],
    skip: &HashSet<String>,
    progress: &mut dyn FnMut(u64),
    old: Option<&Index>,
) -> Vec<Entry> {
    if std::env::var("CLINGX_INDEX_KERNEL")
        .map(|v| v.eq_ignore_ascii_case("legacy"))
        .unwrap_or(false)
    {
        return walk_roots_legacy(roots, skip, progress, old);
    }
    let out = walk_roots_parallel(roots, skip, old);
    progress(out.len() as u64);
    out
}

fn write_offsets<W: Write>(w: &mut W, offsets: &[u32]) -> io::Result<()> {
    let mut buf = Vec::with_capacity(offsets.len() * 4);
    for v in offsets {
        buf.extend_from_slice(&v.to_le_bytes());
    }
    w.write_all(&buf)
}

fn pad8<W: Write>(w: &mut W, pos: u64) -> io::Result<u64> {
    let pad = ((8 - (pos % 8)) % 8) as usize;
    if pad > 0 {
        w.write_all(&[0u8; 8][..pad])?;
    }
    Ok(pos + pad as u64)
}

fn tmp_path_for(target: &Path) -> PathBuf {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    parent.join(format!(".index-{}-{}.tmp", std::process::id(), nanos % 1_000_000_000))
}

fn compute_file_checksum(path: &Path) -> io::Result<u64> {
    let mut f = File::open(path)?;
    let mut buf = vec![0u8; 1 << 20];
    let mut hash: u64 = 0xcbf29ce484222325;
    let mut pos: u64 = 0;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        for (i, b) in buf[..n].iter().enumerate() {
            let p = pos + i as u64;
            if p >= CHECKSUM_OFF as u64 && p < (CHECKSUM_OFF + 8) as u64 {
                continue;
            }
            hash ^= *b as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        pos += n as u64;
    }
    Ok(hash)
}

#[derive(Debug)]
pub struct VerifyInfo {
    pub db: String,
    pub files: u64,
    pub dirs: u64,
    pub checksum: &'static str,
}

/// 结构校验 + 全文件校验和（旧版无校验和的 v2/v1 索引返回 legacy）。
pub fn verify(db: &str) -> io::Result<VerifyInfo> {
    let idx = Index::open(db)?;
    let path = Path::new(db);
    let mut f = File::open(path)?;
    let len = f.metadata()?.len() as usize;
    let n_req = len.min(HEADER_SIZE);
    if n_req < 12 {
        return Err(invalid("索引文件过小"));
    }
    let mut hdr = vec![0u8; n_req];
    f.read_exact(&mut hdr)?;
    let version = u32::from_le_bytes(hdr[8..12].try_into().map_err(|_| invalid("索引头部损坏"))?);
    let checksum = if version >= 2 && n_req >= CHECKSUM_OFF + 8 {
        let stored = u64::from_le_bytes(
            hdr[CHECKSUM_OFF..CHECKSUM_OFF + 8]
                .try_into()
                .map_err(|_| invalid("索引头部损坏"))?,
        );
        if stored == 0 {
            "legacy"
        } else {
            let actual = compute_file_checksum(path)?;
            if actual != stored {
                return Err(invalid("索引校验和不匹配（文件可能已损坏）"));
            }
            "ok"
        }
    } else {
        "legacy"
    };
    Ok(VerifyInfo {
        db: db.to_string(),
        files: idx.files,
        dirs: idx.dirs,
        checksum,
    })
}

pub fn build(
    db: &str,
    roots: &[String],
    progress: &mut dyn FnMut(u64),
) -> io::Result<BuildInfo> {
    let target = PathBuf::from(db);
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() {
            let existed = parent.exists();
            fs::create_dir_all(parent)?;
            if existed {
                harden_parent_dir(parent);
            } else {
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
        }
    }
    let root_list = discover_roots(roots);
    let started = Instant::now();
    let tmp_path = tmp_path_for(&target);
    let tmp_str = tmp_path.to_string_lossy().to_string();
    let mut skip: HashSet<String> = HashSet::new();
    skip.insert(db.to_string());
    skip.insert(tmp_str.clone());

    let old_index = if Path::new(db).exists() {
        Index::open(db).ok()
    } else {
        None
    };
    let mut entries = walk_roots(&root_list, &skip, progress, old_index.as_ref());
    drop(old_index);
    entries.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
    entries.dedup_by(|a, b| a.path == b.path);

    let files = entries.iter().filter(|e| !e.is_dir).count() as u64;
    let dirs = entries.iter().filter(|e| e.is_dir).count() as u64;
    write_index_file(&target, &tmp_path, &root_list, &entries, started)?;
    let duration_s = started.elapsed().as_secs_f64();
    Ok(BuildInfo {
        db: db.to_string(),
        files,
        dirs,
        duration_s,
    })
}

fn write_index_file(
    target: &Path,
    tmp_path: &Path,
    root_list: &[String],
    entries: &[Entry],
    started: Instant,
) -> io::Result<()> {
    let files = entries.iter().filter(|e| !e.is_dir).count() as u64;
    let dirs = entries.iter().filter(|e| e.is_dir).count() as u64;
    let count = entries.len();
    let write_result = (|| -> io::Result<()> {
        let f = File::create(&tmp_path)?;
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
        let mut w = BufWriter::with_capacity(1 << 20, f);
        w.write_all(&[0u8; HEADER_SIZE])?;
        let mut pos: u64 = HEADER_SIZE as u64;

        // names 段
        let names_off = pos;
        let mut offs: Vec<u32> = Vec::with_capacity(count + 1);
        let mut blob: Vec<u8> = Vec::new();
        for e in entries {
            if blob.len() > u32::MAX as usize {
                return Err(invalid("名称段超出 4GB 上限"));
            }
            offs.push(blob.len() as u32);
            blob.extend_from_slice(e.name_lower.as_bytes());
        }
        offs.push(blob.len() as u32);
        write_offsets(&mut w, &offs)?;
        pos += (offs.len() * 4) as u64;
        pos = pad8(&mut w, pos)?;
        w.write_all(&blob)?;
        pos += blob.len() as u64;
        let names_len = pos - names_off;
        drop(offs);
        drop(blob);

        // paths 段（先对齐到 8，保证偏移表可安全按 u32 读取）
        pos = pad8(&mut w, pos)?;
        let paths_off = pos;
        let mut offs: Vec<u32> = Vec::with_capacity(count + 1);
        let mut blob: Vec<u8> = Vec::new();
        for e in entries {
            if blob.len() > u32::MAX as usize {
                return Err(invalid("路径段超出 4GB 上限"));
            }
            offs.push(blob.len() as u32);
            blob.extend_from_slice(e.path.as_bytes());
        }
        offs.push(blob.len() as u32);
        write_offsets(&mut w, &offs)?;
        pos += (offs.len() * 4) as u64;
        pos = pad8(&mut w, pos)?;
        w.write_all(&blob)?;
        pos += blob.len() as u64;
        let paths_len = pos - paths_off;
        drop(offs);
        drop(blob);

        // is_dir
        pos = pad8(&mut w, pos)?;
        let is_dir_off = pos;
        let flags: Vec<u8> = entries.iter().map(|e| if e.is_dir { 1 } else { 0 }).collect();
        w.write_all(&flags)?;
        pos += flags.len() as u64;
        drop(flags);

        // size
        pos = pad8(&mut w, pos)?;
        let size_off = pos;
        let mut buf: Vec<u8> = Vec::with_capacity(count * 8);
        for e in entries {
            buf.extend_from_slice(&e.size.to_le_bytes());
        }
        w.write_all(&buf)?;
        pos += buf.len() as u64;
        drop(buf);

        // mtime
        pos = pad8(&mut w, pos)?;
        let mtime_off = pos;
        let mut buf: Vec<u8> = Vec::with_capacity(count * 8);
        for e in entries {
            buf.extend_from_slice(&e.mtime.to_bits().to_le_bytes());
        }
        w.write_all(&buf)?;
        pos += buf.len() as u64;
        drop(buf);

        // atime
        pos = pad8(&mut w, pos)?;
        let atime_off = pos;
        let mut buf: Vec<u8> = Vec::with_capacity(count * 8);
        for e in entries {
            buf.extend_from_slice(&e.atime.to_bits().to_le_bytes());
        }
        w.write_all(&buf)?;
        pos += buf.len() as u64;
        drop(buf);

        // btime（创建时间，macOS st_birthtime）
        pos = pad8(&mut w, pos)?;
        let btime_off = pos;
        let mut buf: Vec<u8> = Vec::with_capacity(count * 8);
        for e in entries {
            buf.extend_from_slice(&e.btime.to_bits().to_le_bytes());
        }
        w.write_all(&buf)?;
        pos += buf.len() as u64;
        drop(buf);

        // roots
        pos = pad8(&mut w, pos)?;
        let roots_off = pos;
        let roots_bytes = root_list.join("\n").into_bytes();
        w.write_all(&roots_bytes)?;
        let roots_len = roots_bytes.len() as u64;

        // header
        let duration_ms = started.elapsed().as_millis() as u64;
        let built_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut h = [0u8; HEADER_SIZE];
        h[0..8].copy_from_slice(MAGIC);
        h[8..12].copy_from_slice(&VERSION.to_le_bytes());
        h[12..16].copy_from_slice(&(HEADER_SIZE as u32).to_le_bytes());
        h[16..24].copy_from_slice(&(count as u64).to_le_bytes());
        h[24..32].copy_from_slice(&files.to_le_bytes());
        h[32..40].copy_from_slice(&dirs.to_le_bytes());
        h[40..48].copy_from_slice(&built_at.to_le_bytes());
        h[48..56].copy_from_slice(&duration_ms.to_le_bytes());
        h[56..64].copy_from_slice(&names_off.to_le_bytes());
        h[64..72].copy_from_slice(&names_len.to_le_bytes());
        h[72..80].copy_from_slice(&paths_off.to_le_bytes());
        h[80..88].copy_from_slice(&paths_len.to_le_bytes());
        h[88..96].copy_from_slice(&is_dir_off.to_le_bytes());
        h[96..104].copy_from_slice(&size_off.to_le_bytes());
        h[104..112].copy_from_slice(&mtime_off.to_le_bytes());
        h[112..120].copy_from_slice(&roots_off.to_le_bytes());
        h[120..128].copy_from_slice(&roots_len.to_le_bytes());
        h[128..136].copy_from_slice(&atime_off.to_le_bytes());
        h[136..144].copy_from_slice(&btime_off.to_le_bytes());
        w.flush()?;
        let mut f = w.into_inner().map_err(|e| e.into_error())?;
        f.seek(SeekFrom::Start(0))?;
        f.write_all(&h)?;
        f.flush()?;
        f.sync_all()?;
        drop(f);
        let checksum = compute_file_checksum(tmp_path)?;
        let mut f = fs::OpenOptions::new().write(true).open(tmp_path)?;
        f.seek(SeekFrom::Start(CHECKSUM_OFF as u64))?;
        f.write_all(&checksum.to_le_bytes())?;
        f.flush()?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_result {
        let _ = fs::remove_file(tmp_path);
        return Err(e);
    }
    fs::rename(tmp_path, target)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// 增量更新：根据 FSEvents 报告的少量变更路径，只重扫受影响的目录/子树，
// 与旧索引合并后原子写回。任何不确定或不安全的情况返回 NeedFull，由调用方
// 回退到完整重建。

pub enum UpdateOutcome {
    Updated(BuildInfo),
    NeedFull,
}

const MAX_INCREMENTAL_PATHS: usize = 4096;

fn parent_dir(path: &str) -> Option<&str> {
    if path == "/" {
        return None;
    }
    match path.rfind('/') {
        Some(0) => Some("/"),
        Some(i) => Some(&path[..i]),
        None => None,
    }
}

fn system_time_secs(r: io::Result<SystemTime>) -> f64 {
    r.ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn meta_entry(path: &str, meta: &fs::Metadata) -> Option<Entry> {
    let name = Path::new(path).file_name()?.to_string_lossy().to_string();
    let is_dir = meta.is_dir();
    Some(Entry {
        path: path.to_string(),
        name_lower: name.to_lowercase(),
        is_dir,
        size: if is_dir { 0 } else { meta.len() },
        mtime: system_time_secs(meta.modified()),
        atime: system_time_secs(meta.accessed()),
        btime: system_time_secs(meta.created()),
    })
}

fn entry_from_index(idx: &Index, i: usize) -> Entry {
    Entry {
        path: idx.path(i).to_string(),
        name_lower: idx.name_lower(i).to_string(),
        is_dir: idx.is_dir(i),
        size: idx.size(i),
        mtime: idx.mtime(i),
        atime: idx.atime(i).unwrap_or(0.0),
        btime: idx.btime(i).unwrap_or(0.0),
    }
}

fn root_for_path<'a>(path: &str, roots: &'a [(String, u64)]) -> Option<&'a (String, u64)> {
    let mut best: Option<&(String, u64)> = None;
    for r in roots {
        let matched = if r.0 == "/" {
            path.starts_with('/')
        } else {
            path == r.0
                || (path.starts_with(&r.0) && path.as_bytes().get(r.0.len()) == Some(&b'/'))
        };
        if matched && best.map(|b| r.0.len() > b.0.len()).unwrap_or(true) {
            best = Some(r);
        }
    }
    best
}

fn is_root_path(path: &str, roots: &[(String, u64)]) -> bool {
    roots.iter().any(|r| r.0 == path)
}

fn is_real_dir_on_root(dir: &str, root_dev: u64) -> bool {
    match fs::symlink_metadata(dir) {
        Ok(m) => m.is_dir() && m.dev() == root_dev,
        Err(_) => false,
    }
}

fn scan_subtree(
    dir: &str,
    root_dev: u64,
    skip: &HashSet<String>,
    old: &Index,
) -> Option<Vec<Entry>> {
    let mut out: Vec<Entry> = Vec::new();
    let mut queue: VecDeque<PathBuf> = VecDeque::new();
    queue.push_back(PathBuf::from(dir));
    while let Some(d) = queue.pop_front() {
        let ds = d.to_string_lossy().to_string();
        if !is_real_dir_on_root(&ds, root_dev) {
            return None;
        }
        let mut children: Vec<PathBuf> = Vec::new();
        scan_one_dir(&d, root_dev, skip, Some(old), &mut out, &mut children);
        for c in children {
            let cs = c.to_string_lossy().to_string();
            if !is_real_dir_on_root(&cs, root_dev) {
                return None;
            }
            queue.push_back(c);
        }
    }
    Some(out)
}

fn path_under_prefix(path: &str, prefix: &str) -> bool {
    if prefix == "/" {
        return path.starts_with('/');
    }
    path == prefix
        || (path.starts_with(prefix) && path.as_bytes().get(prefix.len()) == Some(&b'/'))
}

/// 尝试按变更路径做增量更新。失败/不确定时返回 `NeedFull`。
pub fn update_paths(
    db: &str,
    roots: &[String],
    changed: &[String],
) -> io::Result<UpdateOutcome> {
    if changed.is_empty() || changed.len() > MAX_INCREMENTAL_PATHS {
        return Ok(UpdateOutcome::NeedFull);
    }
    let target = PathBuf::from(db);
    let old_idx = match Index::open(db) {
        Ok(idx) => idx,
        Err(_) => return Ok(UpdateOutcome::NeedFull),
    };
    if !old_idx.has_times() {
        // v1 索引没有 atime/btime；增量写回会把这些时间清零，直接全量重建升级到 v2。
        return Ok(UpdateOutcome::NeedFull);
    }
    let old_roots: Vec<String> = old_idx
        .roots()
        .split('\n')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect();
    let root_list: Vec<String> = if roots.is_empty() {
        old_roots.clone()
    } else {
        // 不经 discover_roots 过滤存在性：未挂载/暂时消失的根仍保留在 roots 头里，
        // 这样 watcher 在其他根上的增量更新不会因为根集合变化而误回退。
        let mut v: Vec<String> = Vec::new();
        for item in roots {
            let abs = to_abs(item);
            if !v.contains(&abs) {
                v.push(abs);
            }
        }
        v
    };
    {
        let mut a = root_list.clone();
        let mut b = old_roots.clone();
        a.sort();
        b.sort();
        if a != b || root_list.is_empty() {
            return Ok(UpdateOutcome::NeedFull);
        }
    }
    let root_devs: Vec<(String, u64)> = root_list
        .iter()
        .filter_map(|r| fs::metadata(r).ok().map(|m| (r.clone(), m.dev())))
        .collect();
    if root_devs.is_empty() {
        return Ok(UpdateOutcome::NeedFull);
    }
    let started = Instant::now();
    let tmp_path = tmp_path_for(&target);
    let tmp_str = tmp_path.to_string_lossy().to_string();
    let mut skip: HashSet<String> = HashSet::new();
    skip.insert(db.to_string());
    skip.insert(tmp_str);

    let mut onelevel: Vec<String> = Vec::new();
    let mut subtrees: Vec<String> = Vec::new();
    let mut remove_subtrees: Vec<String> = Vec::new();
    let mut exact_remove: HashSet<String> = HashSet::new();
    let mut new_entries: Vec<Entry> = Vec::new();

    // 先统一规范化并取得元数据，便于识别「新建目录」——如果一个批次同时包含
    // 新目录和它的子项（例如把整个文件夹拖进索引根），子项会被目录子树扫描覆盖，
    // 不能再因为父目录不在旧索引里而误触发全量回退。
    let mut changes: Vec<(String, io::Result<fs::Metadata>)> = Vec::new();
    for raw in changed {
        let p = crate::query::normalize_path(raw);
        if p.is_empty() || !p.starts_with('/') {
            return Ok(UpdateOutcome::NeedFull);
        }
        // 索引数据库本身或扫描跳过的目录不参与索引；直接忽略。
        if p == db || p == target.to_string_lossy() {
            continue;
        }
        if SKIP_DIRS.contains(&p.as_str()) {
            continue;
        }
        if root_for_path(&p, &root_devs).is_none() {
            return Ok(UpdateOutcome::NeedFull);
        }
        if is_root_path(&p, &root_devs) {
            // 根目录本身的事件（或根变更）走完整重建最安全。
            return Ok(UpdateOutcome::NeedFull);
        }
        changes.push((p.clone(), fs::symlink_metadata(&p)));
    }
    let mut new_dir_roots: Vec<String> = Vec::new();
    for (p, meta) in &changes {
        if let Ok(m) = meta {
            if m.is_dir() {
                let old_is_dir = old_idx.find_by_path(p).map(|i| old_idx.is_dir(i));
                if old_is_dir != Some(true) {
                    new_dir_roots.push(p.clone());
                }
            }
        }
    }

    for (p, meta) in changes {
        // 位于新建目录之下的子项已经被该目录的子树扫描覆盖。
        if new_dir_roots
            .iter()
            .any(|root| root != &p && path_under_prefix(&p, root))
        {
            continue;
        }
        let old_i = old_idx.find_by_path(&p);
        let old_is_dir = old_i.map(|i| old_idx.is_dir(i));
        let p_root_dev = match root_for_path(&p, &root_devs) {
            Some((_, d)) => *d,
            None => return Ok(UpdateOutcome::NeedFull),
        };
        // 父目录必须在旧索引里且当前仍是同一根下的真实目录（或者本身就是根），否则
        // 可能是新建目录链只收到了子项事件、父路径被文件/符号链接替换等；这种情况
        // 回退完整重建，避免索引里缺少中间目录、把旧文件条目误升级成目录，或穿过
        // 符号链接把根外文件写进索引。
        if let Some(par) = parent_dir(&p) {
            if !is_root_path(par, &root_devs) {
                let parent_ok = old_idx
                    .find_by_path(par)
                    .map(|i| old_idx.is_dir(i))
                    .unwrap_or(false);
                if !parent_ok {
                    return Ok(UpdateOutcome::NeedFull);
                }
                // 当前仍存在的路径必须位于真实目录（不是被替换的符号链接）下；
                // 已删除的路径（例如整目录删除带来的子项事件）由祖先循环统一清理。
                if meta.is_ok() && !is_real_dir_on_root(par, p_root_dev) {
                    return Ok(UpdateOutcome::NeedFull);
                }
            }
        }
        if let Ok(m) = &meta {
            if m.dev() != p_root_dev {
                // 挂载卷等跨设备条目不应进入这个根的索引，回退完整构建重新判断。
                return Ok(UpdateOutcome::NeedFull);
            }
        }

        match meta {
            Ok(m) if m.is_dir() => {
                if old_is_dir == Some(true) {
                    let old_btime = old_i
                        .and_then(|i| old_idx.btime(i))
                        .unwrap_or(0.0);
                    let new_btime = system_time_secs(m.created());
                    if old_btime > 0.0
                        && new_btime > 0.0
                        && (old_btime - new_btime).abs() > 1e-6
                    {
                        // 同名目录被整体替换（inode/创建时间变了）：只扫一层会留下旧
                        // 子目录里的幽灵条目，按整棵新子树重扫。
                        subtrees.push(p.clone());
                    } else {
                        // 已有目录：只重扫直接子项，并刷新目录自身及祖先元数据。
                        onelevel.push(p.clone());
                        exact_remove.insert(p.clone());
                    }
                    if let Some(e) = meta_entry(&p, &m) {
                        new_entries.push(e);
                    }
                } else {
                    // 新建目录（或文件变成目录）：重扫整棵子树。
                    subtrees.push(p.clone());
                    if let Some(e) = meta_entry(&p, &m) {
                        new_entries.push(e);
                    }
                }
            }
            Ok(m) if m.is_file() => {
                if old_is_dir == Some(true) {
                    // 目录位置变成了文件：移除旧子树，加入新文件。
                    remove_subtrees.push(p.clone());
                } else {
                    exact_remove.insert(p.clone());
                }
                if let Some(e) = meta_entry(&p, &m) {
                    new_entries.push(e);
                }
            }
            Ok(_) => {
                // 符号链接、套接字等不进入索引；如果旧条目是目录，整棵子树移除。
                if old_is_dir == Some(true) {
                    remove_subtrees.push(p.clone());
                } else {
                    exact_remove.insert(p.clone());
                }
            }
            Err(e) => {
                if old_i.is_some() {
                    if e.kind() == io::ErrorKind::NotFound {
                        if old_is_dir == Some(true) {
                            // 目录被删除：移除旧子树即可，无需全量重建。
                            remove_subtrees.push(p.clone());
                        } else {
                            exact_remove.insert(p.clone());
                        }
                    } else {
                        // 权限不足等无法判断当前状态：保守回退。
                        return Ok(UpdateOutcome::NeedFull);
                    }
                } else if e.kind() == io::ErrorKind::NotFound {
                    // 从未被索引的路径（临时文件、忽略项等），忽略。
                    continue;
                } else {
                    return Ok(UpdateOutcome::NeedFull);
                }
            }
        }

        // 更新祖先目录的元数据条目（目录 mtime 等会随子项变化）。
        let mut cur = parent_dir(&p).map(|s| s.to_string());
        while let Some(a) = cur {
            if a == "/" || is_root_path(&a, &root_devs) {
                break;
            }
            if root_for_path(&a, &root_devs).is_none() {
                break;
            }
            if let Some(ai) = old_idx.find_by_path(&a) {
                match fs::symlink_metadata(&a) {
                    Ok(am) if am.is_dir() => {
                        exact_remove.insert(a.clone());
                        if let Some(e) = meta_entry(&a, &am) {
                            new_entries.push(e);
                        }
                    }
                    Ok(_) => {
                        // 祖先位置变成了文件/符号链接但只收到子项事件：保守回退，
                        // 避免漏扫它下面的新条目或穿过符号链接。
                        return Ok(UpdateOutcome::NeedFull);
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        // 祖先目录被删除：移除对应旧子树；继续向上刷新/清理。
                        if old_idx.is_dir(ai) {
                            remove_subtrees.push(a.clone());
                        } else {
                            exact_remove.insert(a.clone());
                        }
                    }
                    Err(_) => return Ok(UpdateOutcome::NeedFull),
                }
            }
            cur = parent_dir(&a).map(|s| s.to_string());
        }
    }

    // 去重扫描范围（子树覆盖同路径的单项扫描；父目录子树覆盖其子范围由去重兜底）。
    onelevel.sort();
    onelevel.dedup();
    subtrees.sort();
    subtrees.dedup();

    // 单层重扫：替换旧索引里该目录的直接子项；同时找出旧索引有、新扫描没有的
    // 子目录，把它们残留的子树加入移除范围。
    let mut disappeared_dirs: Vec<String> = Vec::new();
    let mut extra_subtrees: Vec<String> = Vec::new();
    for dir in &onelevel {
        let root_dev = match root_for_path(dir, &root_devs) {
            Some((_, d)) => *d,
            None => return Ok(UpdateOutcome::NeedFull),
        };
        if !is_real_dir_on_root(dir, root_dev) {
            return Ok(UpdateOutcome::NeedFull);
        }
        let mut scanned: Vec<Entry> = Vec::new();
        let mut children: Vec<PathBuf> = Vec::new();
        scan_one_dir(
            Path::new(dir),
            root_dev,
            &skip,
            Some(&old_idx),
            &mut scanned,
            &mut children,
        );
        let mut new_dirs: HashSet<String> = HashSet::new();
        for e in &scanned {
            if e.is_dir && parent_dir(&e.path) == Some(dir.as_str()) {
                new_dirs.insert(e.path.clone());
                let was_dir = old_idx
                    .find_by_path(&e.path)
                    .map(|i| old_idx.is_dir(i))
                    .unwrap_or(false);
                if !was_dir && !is_root_path(&e.path, &root_devs) {
                    extra_subtrees.push(e.path.clone());
                }
            }
        }
        let prefix = format!("{}/", dir);
        let mut i = old_idx.lower_bound_path(&prefix);
        while i < old_idx.count() {
            let op = old_idx.path(i);
            if !op.starts_with(&prefix) {
                break;
            }
            let rest = &op[prefix.len()..];
            if !rest.contains('/') && old_idx.is_dir(i) && !new_dirs.contains(op) {
                disappeared_dirs.push(op.to_string());
            }
            i += 1;
        }
        new_entries.extend(scanned);
    }
    remove_subtrees.extend(disappeared_dirs);
    remove_subtrees.sort();
    remove_subtrees.dedup();
    subtrees.extend(extra_subtrees);
    subtrees.sort();
    subtrees.dedup();

    // 新目录/替换目录的子树扫描。
    for dir in &subtrees {
        // 如果这个子树已经被另一个更大的子树覆盖，跳过重复扫描。
        if subtrees
            .iter()
            .any(|other| other != dir && path_under_prefix(dir, other))
        {
            continue;
        }
        if is_root_path(dir, &root_devs) {
            return Ok(UpdateOutcome::NeedFull);
        }
        let root_dev = match root_for_path(dir, &root_devs) {
            Some((_, d)) => *d,
            None => return Ok(UpdateOutcome::NeedFull),
        };
        if !is_real_dir_on_root(dir, root_dev) {
            return Ok(UpdateOutcome::NeedFull);
        }
        let scanned = match scan_subtree(dir, root_dev, &skip, &old_idx) {
            Some(v) => v,
            None => return Ok(UpdateOutcome::NeedFull),
        };
        new_entries.extend(scanned);
    }

    // 过滤旧条目。注意 disappeared_dirs 也要在 kept 过滤时移除。
    let onelevel_set: HashSet<&str> = onelevel.iter().map(|s| s.as_str()).collect();
    let mut kept: Vec<Entry> = Vec::with_capacity(old_idx.count());
    for i in 0..old_idx.count() {
        let path = old_idx.path(i);
        if exact_remove.contains(path) {
            continue;
        }
        if let Some(par) = parent_dir(path) {
            if onelevel_set.contains(par) {
                continue;
            }
        }
        if subtrees.iter().any(|pre| path_under_prefix(path, pre)) {
            continue;
        }
        if remove_subtrees.iter().any(|pre| path_under_prefix(path, pre)) {
            continue;
        }
        kept.push(entry_from_index(&old_idx, i));
    }
    drop(old_idx);

    // 新条目排序后与旧条目线性归并（同路径以新条目为准）。
    new_entries.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
    new_entries.dedup_by(|a, b| a.path == b.path);
    let mut merged: Vec<Entry> = Vec::with_capacity(kept.len() + new_entries.len());
    let mut kept_iter = kept.into_iter().peekable();
    let mut new_iter = new_entries.into_iter().peekable();
    loop {
        let ord = match (kept_iter.peek(), new_iter.peek()) {
            (None, None) => break,
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (Some(a), Some(b)) => a.path.as_bytes().cmp(b.path.as_bytes()),
        };
        match ord {
            std::cmp::Ordering::Less => merged.push(kept_iter.next().unwrap()),
            std::cmp::Ordering::Greater => merged.push(new_iter.next().unwrap()),
            std::cmp::Ordering::Equal => {
                merged.push(new_iter.next().unwrap());
                let _ = kept_iter.next();
            }
        }
    }

    let files = merged.iter().filter(|e| !e.is_dir).count() as u64;
    let dirs = merged.iter().filter(|e| e.is_dir).count() as u64;
    write_index_file(&target, &tmp_path, &root_list, &merged, started)?;
    let duration_s = started.elapsed().as_secs_f64();
    Ok(UpdateOutcome::Updated(BuildInfo {
        db: db.to_string(),
        files,
        dirs,
        duration_s,
    }))
}

// ---------------------------------------------------------------------------
// 读取（mmap）

#[allow(dead_code)]
pub struct Index {
    ptr: *mut c_void,
    len: usize,
    count: usize,
    pub files: u64,
    pub dirs: u64,
    pub built_at: u64,
    pub duration_ms: u64,
    name_offs: *const u32,
    name_bytes: *const u8,
    name_bytes_len: usize,
    path_offs: *const u32,
    path_bytes: *const u8,
    path_bytes_len: usize,
    is_dir: *const u8,
    sizes: *const u64,
    mtimes: *const u64,
    atimes: *const u64,
    btimes: *const u64,
    has_times: bool,
    roots: String,
}

unsafe impl Send for Index {}
unsafe impl Sync for Index {}

impl Drop for Index {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                munmap(self.ptr, self.len);
            }
        }
    }
}

impl Index {
    pub fn open(path: &str) -> io::Result<Index> {
        let file = File::open(path)?;
        let meta = file.metadata()?;
        let len = meta.len() as usize;
        if meta.mode() & 0o777 != 0o600 {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
            if let Some(parent) = Path::new(path).parent() {
                harden_parent_dir(parent);
            }
        }
        if len < V1_HEADER_SIZE {
            return Err(invalid("索引文件过小"));
        }
        let ptr = unsafe {
            mmap(std::ptr::null_mut(), len, PROT_READ, MAP_PRIVATE, file.as_raw_fd(), 0)
        };
        if ptr.is_null() || ptr as isize == -1 {
            return Err(io::Error::last_os_error());
        }
        match unsafe { Index::from_mapped(ptr, len) } {
            Ok(idx) => Ok(idx),
            Err(e) => {
                unsafe {
                    munmap(ptr, len);
                }
                Err(e)
            }
        }
    }

    unsafe fn from_mapped(ptr: *mut c_void, len: usize) -> io::Result<Index> {
        let base = ptr as *const u8;
        if len < V1_HEADER_SIZE {
            return Err(invalid("索引文件过小"));
        }
        let probe = std::slice::from_raw_parts(base, V1_HEADER_SIZE);
        if &probe[0..8] != MAGIC {
            return Err(invalid("不是 clingx 索引文件"));
        }
        let version = u32::from_le_bytes(probe[8..12].try_into().unwrap());
        if version != 1 && version != VERSION {
            return Err(invalid(&format!("不支持的索引版本：{}", version)));
        }
        if version >= 2 && len < HEADER_SIZE {
            return Err(invalid("索引文件过小（v2 头部）"));
        }
        let hlen = if version >= 2 { HEADER_SIZE } else { V1_HEADER_SIZE };
        let h = std::slice::from_raw_parts(base, hlen);
        let count = read_u64(h, 16) as usize;
        if count > 100_000_000 {
            return Err(invalid("索引计数异常"));
        }
        let files = read_u64(h, 24);
        let dirs = read_u64(h, 32);
        if files.checked_add(dirs) != Some(count as u64) {
            return Err(invalid("索引损坏：计数与条目不符"));
        }
        let built_at = read_u64(h, 40);
        let duration_ms = read_u64(h, 48);
        let names_off = read_u64(h, 56) as usize;
        let names_len = read_u64(h, 64) as usize;
        let paths_off = read_u64(h, 72) as usize;
        let paths_len = read_u64(h, 80) as usize;
        let is_dir_off = read_u64(h, 88) as usize;
        let size_off = read_u64(h, 96) as usize;
        let mtime_off = read_u64(h, 104) as usize;
        let roots_off = read_u64(h, 112) as usize;
        let roots_len = read_u64(h, 120) as usize;

        let offs_bytes = (count + 1)
            .checked_mul(4)
            .ok_or_else(|| invalid("索引损坏：计数溢出"))?;
        let offs_aligned = align8(offs_bytes);
        let checked_end = |off: usize, size: usize| -> bool {
            off.checked_add(size).map(|e| e <= len).unwrap_or(false)
        };

        // names 段
        if names_off % 4 != 0 || !checked_end(names_off, names_len) || names_len < offs_aligned {
            return Err(invalid("索引损坏：名称段"));
        }
        let names_bytes_start = names_off + offs_aligned;
        if !checked_end(names_bytes_start, 0) {
            return Err(invalid("索引损坏：名称文本"));
        }
        let name_bytes_len =
            u32::from_le_bytes(std::slice::from_raw_parts(base.add(names_off + count * 4), 4).try_into().unwrap())
                as usize;
        if !checked_end(names_bytes_start, name_bytes_len) {
            return Err(invalid("索引损坏：名称文本越界"));
        }
        {
            let offs = std::slice::from_raw_parts(base.add(names_off) as *const u32, count + 1);
            let mut prev = 0u32;
            for k in 0..=count {
                let v = offs[k];
                if v < prev || v as usize > name_bytes_len {
                    return Err(invalid("索引损坏：名称偏移表"));
                }
                prev = v;
            }
            let bytes = std::slice::from_raw_parts(base.add(names_bytes_start), name_bytes_len);
            if std::str::from_utf8(bytes).is_err() {
                return Err(invalid("索引损坏：名称文本不是有效 UTF-8"));
            }
        }

        // paths 段
        if paths_off % 4 != 0 || !checked_end(paths_off, paths_len) || paths_len < offs_aligned {
            return Err(invalid("索引损坏：路径段"));
        }
        let paths_bytes_start = paths_off + offs_aligned;
        if !checked_end(paths_bytes_start, 0) {
            return Err(invalid("索引损坏：路径文本"));
        }
        let path_bytes_len =
            u32::from_le_bytes(std::slice::from_raw_parts(base.add(paths_off + count * 4), 4).try_into().unwrap())
                as usize;
        if !checked_end(paths_bytes_start, path_bytes_len) {
            return Err(invalid("索引损坏：路径文本越界"));
        }
        {
            let offs = std::slice::from_raw_parts(base.add(paths_off) as *const u32, count + 1);
            let mut prev = 0u32;
            for k in 0..=count {
                let v = offs[k];
                if v < prev || v as usize > path_bytes_len {
                    return Err(invalid("索引损坏：路径偏移表"));
                }
                prev = v;
            }
            let bytes = std::slice::from_raw_parts(base.add(paths_bytes_start), path_bytes_len);
            if std::str::from_utf8(bytes).is_err() {
                return Err(invalid("索引损坏：路径文本不是有效 UTF-8"));
            }
        }

        if !checked_end(is_dir_off, count) {
            return Err(invalid("索引损坏：is_dir 段"));
        }
        if size_off % 8 != 0
            || !checked_end(size_off, count.checked_mul(8).ok_or_else(|| invalid("索引损坏"))?)
        {
            return Err(invalid("索引损坏：size 段"));
        }
        let arr_bytes = count.checked_mul(8).ok_or_else(|| invalid("索引损坏"))?;
        if mtime_off % 8 != 0 || !checked_end(mtime_off, arr_bytes) {
            return Err(invalid("索引损坏：mtime 段"));
        }
        let mut atime_off = 0usize;
        let mut btime_off = 0usize;
        if version >= 2 {
            atime_off = read_u64(h, 128) as usize;
            btime_off = read_u64(h, 136) as usize;
            if atime_off % 8 != 0 || !checked_end(atime_off, arr_bytes) {
                return Err(invalid("索引损坏：atime 段"));
            }
            if btime_off % 8 != 0 || !checked_end(btime_off, arr_bytes) {
                return Err(invalid("索引损坏：btime 段"));
            }
        }
        if !checked_end(roots_off, roots_len) {
            return Err(invalid("索引损坏：roots 段"));
        }
        let roots = String::from_utf8_lossy(std::slice::from_raw_parts(base.add(roots_off), roots_len)).to_string();

        Ok(Index {
            ptr,
            len,
            count,
            files,
            dirs,
            built_at,
            duration_ms,
            name_offs: base.add(names_off) as *const u32,
            name_bytes: base.add(names_bytes_start),
            name_bytes_len,
            path_offs: base.add(paths_off) as *const u32,
            path_bytes: base.add(paths_bytes_start),
            path_bytes_len,
            is_dir: base.add(is_dir_off),
            sizes: base.add(size_off) as *const u64,
            mtimes: base.add(mtime_off) as *const u64,
            atimes: if version >= 2 { base.add(atime_off) as *const u64 } else { std::ptr::null() },
            btimes: if version >= 2 { base.add(btime_off) as *const u64 } else { std::ptr::null() },
            has_times: version >= 2,
            roots,
        })
    }

    #[inline]
    pub fn count(&self) -> usize {
        self.count
    }

    #[inline]
    fn name_slice(&self, i: usize) -> &[u8] {
        unsafe {
            let a = *self.name_offs.add(i) as usize;
            let b = *self.name_offs.add(i + 1) as usize;
            if a <= b && b <= self.name_bytes_len {
                std::slice::from_raw_parts(self.name_bytes.add(a), b - a)
            } else {
                &[]
            }
        }
    }

    #[inline]
    pub fn name_lower_bytes(&self, i: usize) -> &[u8] {
        self.name_slice(i)
    }

    #[inline]
    pub fn name_lower(&self, i: usize) -> &str {
        unsafe { std::str::from_utf8_unchecked(self.name_slice(i)) }
    }

    #[inline]
    fn path_slice(&self, i: usize) -> &[u8] {
        unsafe {
            let a = *self.path_offs.add(i) as usize;
            let b = *self.path_offs.add(i + 1) as usize;
            if a <= b && b <= self.path_bytes_len {
                std::slice::from_raw_parts(self.path_bytes.add(a), b - a)
            } else {
                &[]
            }
        }
    }

    #[inline]
    pub fn path_bytes(&self, i: usize) -> &[u8] {
        self.path_slice(i)
    }

    #[inline]
    pub fn path(&self, i: usize) -> &str {
        unsafe { std::str::from_utf8_unchecked(self.path_slice(i)) }
    }

    #[inline]
    pub fn name(&self, i: usize) -> &str {
        // 索引里只存了小写名称；显示名称从路径最后一段取。
        let p = self.path_slice(i);
        match p.iter().rposition(|&b| b == b'/') {
            Some(pos) => unsafe { std::str::from_utf8_unchecked(&p[pos + 1..]) },
            None => unsafe { std::str::from_utf8_unchecked(p) },
        }
    }

    #[inline]
    pub fn is_dir(&self, i: usize) -> bool {
        unsafe { *self.is_dir.add(i) != 0 }
    }

    /// 判断目录在当前索引快照里是否有任何子项。条目按路径字节序排序，
    /// 但 `foo.txt` 等兄弟项会排在 `foo` 与 `foo/child` 之间，所以从
    /// `path + "/"` 的下界开始找，而不是只看紧邻的下一条。
    #[inline]
    pub fn dir_has_children(&self, i: usize) -> bool {
        let p = self.path_slice(i);
        if p == b"/" {
            let mut k = self.lower_bound_path("/");
            while k < self.count && self.path_slice(k) == b"/" {
                k += 1;
            }
            return k < self.count
                && self.path_slice(k).len() > 1
                && self.path_slice(k)[0] == b'/';
        }
        let mut prefix = Vec::with_capacity(p.len() + 1);
        prefix.extend_from_slice(p);
        prefix.push(b'/');
        let prefix_str = unsafe { std::str::from_utf8_unchecked(&prefix) };
        let k = self.lower_bound_path(prefix_str);
        if k >= self.count {
            return false;
        }
        let next = self.path_slice(k);
        next.len() > prefix.len() && next.starts_with(prefix.as_slice())
    }

    #[inline]
    pub fn size(&self, i: usize) -> u64 {
        unsafe { *self.sizes.add(i) }
    }

    #[inline]
    pub fn mtime(&self, i: usize) -> f64 {
        f64::from_bits(unsafe { *self.mtimes.add(i) })
    }

    #[inline]
    pub fn has_times(&self) -> bool {
        self.has_times
    }

    #[inline]
    pub fn atime(&self, i: usize) -> Option<f64> {
        if self.has_times {
            Some(f64::from_bits(unsafe { *self.atimes.add(i) }))
        } else {
            None
        }
    }

    #[inline]
    pub fn btime(&self, i: usize) -> Option<f64> {
        if self.has_times {
            Some(f64::from_bits(unsafe { *self.btimes.add(i) }))
        } else {
            None
        }
    }

    #[allow(dead_code)]
    pub fn roots(&self) -> &str {
        &self.roots
    }

    #[allow(dead_code)]
    pub fn built_at_iso(&self) -> String {
        crate::json::iso_utc(self.built_at)
    }

    /// 按路径精确查找（条目按路径字节序排序）。
    pub fn find_by_path(&self, path: &str) -> Option<usize> {
        let target = path.as_bytes();
        let (mut lo, mut hi) = (0usize, self.count);
        while lo < hi {
            let mid = (lo + hi) / 2;
            let p = self.path_slice(mid);
            match p.cmp(target) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(mid),
            }
        }
        None
    }

    /// 第一个路径 >= prefix 的条目下标。
    pub fn lower_bound_path(&self, prefix: &str) -> usize {
        let target = prefix.as_bytes();
        let (mut lo, mut hi) = (0usize, self.count);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.path_slice(mid) < target {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }
}

// ---------------------------------------------------------------------------
// 统计

pub struct Stats {
    pub exists: bool,
    pub db: String,
    pub files: u64,
    pub dirs: u64,
    pub size_bytes: u64,
    pub built_at: u64,
    pub duration_ms: u64,
    pub roots: String,
}

pub fn stats(db: &str) -> Stats {
    let path = Path::new(db);
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(_) => {
            return Stats {
                exists: false,
                db: db.to_string(),
                files: 0,
                dirs: 0,
                size_bytes: 0,
                built_at: 0,
                duration_ms: 0,
                roots: String::new(),
            }
        }
    };
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(_) => {
            return Stats {
                exists: false,
                db: db.to_string(),
                files: 0,
                dirs: 0,
                size_bytes: 0,
                built_at: 0,
                duration_ms: 0,
                roots: String::new(),
            }
        }
    };
    let mut h = [0u8; HEADER_SIZE];
    if f.read_exact(&mut h[..V1_HEADER_SIZE]).is_err() {
        return Stats {
            exists: false,
            db: db.to_string(),
            files: 0,
            dirs: 0,
            size_bytes: 0,
            built_at: 0,
            duration_ms: 0,
            roots: String::new(),
        };
    }
    let version = u32::from_le_bytes(h[8..12].try_into().unwrap_or([0; 4]));
    if &h[0..8] != MAGIC || (version != 1 && version != VERSION) {
        return Stats {
            exists: false,
            db: db.to_string(),
            files: 0,
            dirs: 0,
            size_bytes: 0,
            built_at: 0,
            duration_ms: 0,
            roots: String::new(),
        };
    }
    if version >= 2 {
        let _ = f.read_exact(&mut h[V1_HEADER_SIZE..]);
    }
    let roots_off = read_u64(&h, 112);
    let roots_len = read_u64(&h, 120);
    let roots = if roots_len <= 16 * 1024 * 1024
        && roots_off
            .checked_add(roots_len)
            .map(|end| end <= meta.len())
            .unwrap_or(false)
    {
        let mut roots_bytes = vec![0u8; roots_len as usize];
        if f.seek(SeekFrom::Start(roots_off)).is_ok()
            && f.read_exact(&mut roots_bytes).is_ok()
        {
            String::from_utf8_lossy(&roots_bytes).to_string()
        } else {
            String::new()
        }
    } else {
        String::new()
    };
    Stats {
        exists: true,
        db: db.to_string(),
        files: read_u64(&h, 24),
        dirs: read_u64(&h, 32),
        size_bytes: meta.len(),
        built_at: read_u64(&h, 40),
        duration_ms: read_u64(&h, 48),
        roots,
    }
}

/// `clingx index stats --json` 与持久引擎 `stats` 共用的 JSON 输出，保证两条路径逐字节一致。
pub fn stats_json(st: &Stats) -> String {
    let mut out = String::new();
    out.push_str("{\"db\": ");
    out.push_str(&crate::json::quote(&st.db));
    out.push_str(", \"exists\": ");
    out.push_str(if st.exists { "true" } else { "false" });
    if st.exists {
        out.push_str(", \"files\": ");
        out.push_str(&st.files.to_string());
        out.push_str(", \"dirs\": ");
        out.push_str(&st.dirs.to_string());
        out.push_str(", \"sizeBytes\": ");
        out.push_str(&st.size_bytes.to_string());
        out.push_str(", \"builtAt\": ");
        out.push_str(&st.built_at.to_string());
        out.push_str(", \"builtAtIso\": ");
        out.push_str(&crate::json::quote(&crate::json::iso_utc(st.built_at)));
        out.push_str(", \"durationMs\": ");
        out.push_str(&st.duration_ms.to_string());
        out.push_str(", \"roots\": [");
        let mut first = true;
        for r in st.roots.lines() {
            if r.is_empty() {
                continue;
            }
            if !first {
                out.push_str(", ");
            }
            first = false;
            out.push_str(&crate::json::quote(r));
        }
        out.push_str("]");
    }
    out.push('}');
    out
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bulk_lists_entries_and_metadata() {
        let dir = std::env::temp_dir().join(format!("clingx-bulk-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("hello.txt"), b"abc").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("hello.txt"), dir.join("link")).unwrap();
        let entries = list_dir_bulk(&dir).expect("getattrlistbulk 应成功");
        let hello = entries.iter().find(|e| e.name == "hello.txt").expect("hello.txt");
        assert!(!hello.is_dir && !hello.is_symlink);
        assert_eq!(hello.size, 3);
        assert!(hello.mtime > 0.0);
        assert!(hello.btime > 0.0);
        let sub = entries.iter().find(|e| e.name == "sub").expect("sub");
        assert!(sub.is_dir);
        assert_eq!(sub.size, 0);
        let link = entries.iter().find(|e| e.name == "link").expect("link");
        assert!(link.is_symlink);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_detects_payload_corruption() {
        let dir = std::env::temp_dir().join(format!("clingx-verify-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("hello.txt"), b"abc").unwrap();
        let db = dir.join("idx.bin");
        let db_str = db.to_string_lossy().to_string();
        let root = dir.to_string_lossy().to_string();
        let mut noop = |_: u64| {};
        build(&db_str, &[root], &mut noop).unwrap();
        let info = verify(&db_str).unwrap();
        assert_eq!(info.checksum, "ok");
        let idx = Index::open(&db_str).unwrap();
        assert!(idx.find_by_path(&format!("{}/hello.txt", dir.to_string_lossy())).is_some());
        drop(idx);

        let mut bytes = fs::read(&db).unwrap();
        let size_off = u64::from_le_bytes(bytes[96..104].try_into().unwrap()) as usize;
        bytes[size_off] ^= 0x01;
        let corrupt = dir.join("corrupt.bin");
        fs::write(&corrupt, &bytes).unwrap();
        let corrupt_str = corrupt.to_string_lossy().to_string();
        assert!(Index::open(&corrupt_str).is_ok(), "payload bit flip should stay structurally readable");
        let err = verify(&corrupt_str).unwrap_err().to_string();
        assert!(err.contains("校验和"), "unexpected error: {err}");

        // 旧索引（校验和字段为 0）仍可验证为 legacy。
        let mut legacy = fs::read(&db).unwrap();
        legacy[CHECKSUM_OFF..CHECKSUM_OFF + 8].copy_from_slice(&0u64.to_le_bytes());
        let legacy_path = dir.join("legacy.bin");
        fs::write(&legacy_path, &legacy).unwrap();
        let legacy_info = verify(&legacy_path.to_string_lossy()).unwrap();
        assert_eq!(legacy_info.checksum, "legacy");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn index_file_permissions_are_private() {
        let base = std::env::temp_dir().join(format!("clingx-perm-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let data_dir = base.join("Library/Application Support/clingx");
        fs::create_dir_all(&data_dir).unwrap();
        fs::set_permissions(&data_dir, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(Path::new(&dir_for_test(&base)).join("hello.txt"), b"abc").unwrap();
        let db = data_dir.join("index.bin");
        let db_str = db.to_string_lossy().to_string();
        let root = base.to_string_lossy().to_string();
        let mut noop = |_: u64| {};
        build(&db_str, &[root], &mut noop).unwrap();
        let file_mode = fs::metadata(&db).unwrap().permissions().mode() & 0o777;
        let dir_mode = fs::metadata(&data_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600, "index file should be private");
        assert_eq!(dir_mode, 0o700, "default data dir should be private");

        // 旧版本留下的 0644 文件在打开时收紧到 0600。
        fs::set_permissions(&db, fs::Permissions::from_mode(0o644)).unwrap();
        let _ = Index::open(&db_str).unwrap();
        let fixed = fs::metadata(&db).unwrap().permissions().mode() & 0o777;
        assert_eq!(fixed, 0o600);
        let _ = fs::remove_dir_all(&base);
    }

    fn dir_for_test(base: &Path) -> String {
        let root = base.join("root");
        let _ = fs::create_dir_all(&root);
        root.to_string_lossy().to_string()
    }

    #[test]
    fn corrupt_index_is_rejected() {
        let dir = std::env::temp_dir().join(format!("clingx-idx-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("hello.txt"), b"abc").unwrap();
        let db = dir.join("idx.bin");
        let db_str = db.to_string_lossy().to_string();
        let root = dir.to_string_lossy().to_string();
        let mut noop = |_: u64| {};
        build(&db_str, &[root], &mut noop).unwrap();
        let bytes = fs::read(&db).unwrap();

        let short = dir.join("short.bin");
        fs::write(&short, &bytes[..bytes.len() - 5]).unwrap();
        assert!(Index::open(&short.to_string_lossy()).is_err());

        let mut bad = bytes.clone();
        let names_off = u64::from_le_bytes(bad[56..64].try_into().unwrap()) as usize;
        bad[names_off..names_off + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        let bad_path = dir.join("bad.bin");
        fs::write(&bad_path, &bad).unwrap();
        assert!(Index::open(&bad_path.to_string_lossy()).is_err());

        let idx = Index::open(&db_str).unwrap();
        assert!(idx.find_by_path(&format!("{}/hello.txt", dir.to_string_lossy())).is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupted_index_variants_never_panic() {
        let dir = std::env::temp_dir().join(format!("clingx-fuzz-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("hello.txt"), b"abc").unwrap();
        let db = dir.join("idx.bin");
        let db_str = db.to_string_lossy().to_string();
        let root = dir.to_string_lossy().to_string();
        let mut noop = |_: u64| {};
        build(&db_str, &[root], &mut noop).unwrap();
        let bytes = fs::read(&db).unwrap();
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (state >> 33) as usize
        };
        for i in 0..200 {
            let path = dir.join(format!("mut-{}.bin", i));
            let mut mutated = bytes.clone();
            match i % 4 {
                0 => {
                    let cut = next() % mutated.len().max(1);
                    mutated.truncate(cut);
                }
                1 => {
                    let off = next() % mutated.len().max(1);
                    mutated[off] = (mutated[off] as usize ^ (next() & 0xff)) as u8;
                }
                2 => {
                    let off = next() % 64;
                    mutated[off] = (next() & 0xff) as u8;
                }
                _ => {
                    for _ in 0..8 {
                        if mutated.is_empty() {
                            break;
                        }
                        let off = next() % mutated.len();
                        mutated[off] ^= 0xff;
                    }
                }
            }
            fs::write(&path, &mutated).unwrap();
            let _ = Index::open(&path.to_string_lossy());
            let _ = verify(&path.to_string_lossy());
        }
        let _ = fs::remove_dir_all(&dir);
    }

    fn snap(db: &str) -> Vec<(String, bool, u64)> {
        let idx = Index::open(db).unwrap();
        let mut v = Vec::new();
        for i in 0..idx.count() {
            v.push((idx.path(i).to_string(), idx.is_dir(i), idx.size(i)));
        }
        v.sort();
        v
    }

    fn setup_inc(name: &str) -> (PathBuf, String, String) {
        let base = std::env::temp_dir().join(format!("clingx-inc-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("root");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("a.txt"), b"a").unwrap();
        fs::write(root.join("sub").join("b.txt"), b"bb").unwrap();
        let root_real = fs::canonicalize(&root).unwrap();
        let root_str = root_real.to_string_lossy().to_string();
        let db = base.join("idx.bin").to_string_lossy().to_string();
        let mut noop = |_: u64| {};
        build(&db, &[root_str.clone()], &mut noop).unwrap();
        (root_real, root_str, db)
    }

    fn full_snap(root: &str, db: &str, tag: &str) -> Vec<(String, bool, u64)> {
        let full_db = format!("{}.full-{}", db, tag);
        let mut noop = |_: u64| {};
        build(&full_db, &[root.to_string()], &mut noop).unwrap();
        snap(&full_db)
    }

    #[test]
    fn incremental_matches_full_after_file_changes() {
        let (root, root_str, db) = setup_inc("files");
        fs::write(root.join("a.txt"), b"hello world").unwrap();
        fs::write(root.join("c.txt"), b"new").unwrap();
        fs::remove_file(root.join("sub").join("b.txt")).unwrap();
        let changed = vec![
            root.join("a.txt").to_string_lossy().to_string(),
            root.join("c.txt").to_string_lossy().to_string(),
            root.join("sub").join("b.txt").to_string_lossy().to_string(),
        ];
        let out = update_paths(&db, &[root_str.clone()], &changed).unwrap();
        assert!(matches!(out, UpdateOutcome::Updated(_)), "应走增量更新");
        let got = snap(&db);
        let want = full_snap(&root_str, &db, "files");
        assert_eq!(got, want);
        let idx = Index::open(&db).unwrap();
        let a = idx.find_by_path(&root.join("a.txt").to_string_lossy()).unwrap();
        assert_eq!(idx.size(a), 11);
        assert!(idx.find_by_path(&root.join("sub").join("b.txt").to_string_lossy()).is_none());
        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn incremental_scans_new_directory_subtree() {
        let (root, root_str, db) = setup_inc("newdir");
        let newdir = root.join("newdir");
        fs::create_dir_all(newdir.join("nested")).unwrap();
        fs::write(newdir.join("top.txt"), b"t").unwrap();
        fs::write(newdir.join("nested").join("deep.txt"), b"dd").unwrap();
        let out = update_paths(
            &db,
            &[root_str.clone()],
            &[newdir.to_string_lossy().to_string()],
        )
        .unwrap();
        assert!(matches!(out, UpdateOutcome::Updated(_)));
        assert_eq!(snap(&db), full_snap(&root_str, &db, "newdir"));
        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn incremental_handles_directory_removal_via_parent_scan() {
        let (root, root_str, db) = setup_inc("vanish");
        fs::create_dir_all(root.join("victim").join("inner")).unwrap();
        fs::write(root.join("victim").join("inner").join("x.txt"), b"x").unwrap();
        let mut noop = |_: u64| {};
        build(&db, &[root_str.clone()], &mut noop).unwrap();
        fs::remove_dir_all(root.join("victim")).unwrap();
        // 只收到父目录事件：单层重扫应发现消失的子目录并清掉整棵子树。
        let out = update_paths(&db, &[root_str.clone()], &[root_str.clone()]).unwrap();
        assert!(matches!(out, UpdateOutcome::NeedFull), "根路径事件回退全量");
        // 用父目录（根以下）触发单层重扫：构造 root/parent/victim。
        fs::create_dir_all(root.join("parent").join("victim").join("inner")).unwrap();
        fs::write(root.join("parent").join("victim").join("inner").join("x.txt"), b"x").unwrap();
        build(&db, &[root_str.clone()], &mut noop).unwrap();
        fs::remove_dir_all(root.join("parent").join("victim")).unwrap();
        let parent = root.join("parent").to_string_lossy().to_string();
        let out = update_paths(&db, &[root_str.clone()], &[parent]).unwrap();
        assert!(matches!(out, UpdateOutcome::Updated(_)));
        assert_eq!(snap(&db), full_snap(&root_str, &db, "vanish"));
        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn incremental_falls_back_when_unsafe() {
        let (root, root_str, db) = setup_inc("fallback");
        // 新目录链只收到深层子项事件，父目录不在旧索引：回退全量。
        fs::create_dir_all(root.join("fresh").join("mid")).unwrap();
        fs::write(root.join("fresh").join("mid").join("f.txt"), b"f").unwrap();
        let out = update_paths(
            &db,
            &[root_str.clone()],
            &[root.join("fresh").join("mid").join("f.txt").to_string_lossy().to_string()],
        )
        .unwrap();
        assert!(matches!(out, UpdateOutcome::NeedFull));
        // 根路径本身：回退全量。
        let out = update_paths(&db, &[root_str.clone()], &[root_str.clone()]).unwrap();
        assert!(matches!(out, UpdateOutcome::NeedFull));
        // 超出上限：回退全量。
        let many: Vec<String> = (0..(MAX_INCREMENTAL_PATHS + 1))
            .map(|i| format!("{}/x{}", root_str, i))
            .collect();
        let out = update_paths(&db, &[root_str.clone()], &many).unwrap();
        assert!(matches!(out, UpdateOutcome::NeedFull));
        // 根集合不一致：回退全量。
        let out = update_paths(&db, &["/".to_string()], &[root.join("a.txt").to_string_lossy().to_string()]).unwrap();
        assert!(matches!(out, UpdateOutcome::NeedFull));
        // 旧索引不存在：回退全量。
        let out = update_paths(
            &format!("{}.missing", db),
            &[root_str.clone()],
            &[root.join("a.txt").to_string_lossy().to_string()],
        )
        .unwrap();
        assert!(matches!(out, UpdateOutcome::NeedFull));
        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn incremental_handles_deleted_dir_and_rename() {
        let (root, root_str, db) = setup_inc("delrename");
        let mut noop = |_: u64| {};
        // 目录直接删除。
        fs::create_dir_all(root.join("folder").join("inner")).unwrap();
        fs::write(root.join("folder").join("inner").join("x.txt"), b"x").unwrap();
        build(&db, &[root_str.clone()], &mut noop).unwrap();
        fs::remove_dir_all(root.join("folder")).unwrap();
        let out = update_paths(
            &db,
            &[root_str.clone()],
            &[root.join("folder").to_string_lossy().to_string()],
        )
        .unwrap();
        assert!(matches!(out, UpdateOutcome::Updated(_)));
        assert_eq!(snap(&db), full_snap(&root_str, &db, "del"));

        // 整目录删除时 FSEvents 同时给出目录和子项事件：仍应增量清理整棵旧子树。
        fs::create_dir_all(root.join("tree").join("deep")).unwrap();
        fs::write(root.join("tree").join("deep").join("leaf.txt"), b"leaf").unwrap();
        build(&db, &[root_str.clone()], &mut noop).unwrap();
        fs::remove_dir_all(root.join("tree")).unwrap();
        let out = update_paths(
            &db,
            &[root_str.clone()],
            &[
                root.join("tree").join("deep").join("leaf.txt").to_string_lossy().to_string(),
                root.join("tree").join("deep").to_string_lossy().to_string(),
                root.join("tree").to_string_lossy().to_string(),
            ],
        )
        .unwrap();
        assert!(matches!(out, UpdateOutcome::Updated(_)));
        assert_eq!(snap(&db), full_snap(&root_str, &db, "tree-del"));

        // 只收到已删除目录里的深层子项事件，也要通过祖先循环清掉幽灵条目。
        fs::create_dir_all(root.join("tree2").join("deep")).unwrap();
        fs::write(root.join("tree2").join("deep").join("leaf.txt"), b"leaf").unwrap();
        build(&db, &[root_str.clone()], &mut noop).unwrap();
        fs::remove_dir_all(root.join("tree2")).unwrap();
        let out = update_paths(
            &db,
            &[root_str.clone()],
            &[root.join("tree2").join("deep").join("leaf.txt").to_string_lossy().to_string()],
        )
        .unwrap();
        assert!(matches!(out, UpdateOutcome::Updated(_)));
        assert_eq!(snap(&db), full_snap(&root_str, &db, "tree-child"));

        // 目录重命名：旧路径事件 + 新路径事件同批到达。
        fs::create_dir_all(root.join("src").join("nested")).unwrap();
        fs::write(root.join("src").join("nested").join("y.txt"), b"yy").unwrap();
        build(&db, &[root_str.clone()], &mut noop).unwrap();
        fs::rename(root.join("src"), root.join("dst")).unwrap();
        let out = update_paths(
            &db,
            &[root_str.clone()],
            &[
                root.join("src").to_string_lossy().to_string(),
                root.join("dst").to_string_lossy().to_string(),
            ],
        )
        .unwrap();
        assert!(matches!(out, UpdateOutcome::Updated(_)));
        assert_eq!(snap(&db), full_snap(&root_str, &db, "rename"));
        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn incremental_accepts_new_dir_batch_in_any_order() {
        let (root, root_str, db) = setup_inc("order");
        let newdir = root.join("newdir2");
        fs::create_dir_all(newdir.join("sub")).unwrap();
        let child = newdir.join("sub").join("f.txt");
        fs::write(&child, b"f").unwrap();
        // 子项事件排在目录事件前面，仍应走增量而不是因为父目录不在旧索引回退。
        let out = update_paths(
            &db,
            &[root_str.clone()],
            &[
                child.to_string_lossy().to_string(),
                newdir.to_string_lossy().to_string(),
            ],
        )
        .unwrap();
        assert!(matches!(out, UpdateOutcome::Updated(_)));
        assert_eq!(snap(&db), full_snap(&root_str, &db, "order"));
        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn incremental_rejects_symlink_replacement() {
        let (root, root_str, db) = setup_inc("symlink");
        let target = root.join("other");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("secret.txt"), b"secret").unwrap();
        build(&db, &[root_str.clone()], &mut |_| {}).unwrap();
        fs::remove_dir_all(root.join("sub")).unwrap();
        std::os::unix::fs::symlink(&target, root.join("sub")).unwrap();
        // 目录被符号链接替换：只移除旧子树，不跟随链接。
        let out = update_paths(
            &db,
            &[root_str.clone()],
            &[root.join("sub").to_string_lossy().to_string()],
        )
        .unwrap();
        assert!(matches!(out, UpdateOutcome::Updated(_)));
        assert_eq!(snap(&db), full_snap(&root_str, &db, "symlink"));
        // 穿过符号链接的子路径事件必须回退完整重建，不能把根外文件写进索引。
        let out = update_paths(
            &db,
            &[root_str.clone()],
            &[root
                .join("sub")
                .join("secret.txt")
                .to_string_lossy()
                .to_string()],
        )
        .unwrap();
        assert!(matches!(out, UpdateOutcome::NeedFull));
        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn incremental_rescans_replaced_directory_wholesale() {
        let (root, root_str, db) = setup_inc("swap");
        let swapped = root.join("p");
        fs::create_dir_all(swapped.join("d")).unwrap();
        fs::write(swapped.join("d").join("old.txt"), b"old").unwrap();
        build(&db, &[root_str.clone()], &mut |_| {}).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        fs::remove_dir_all(&swapped).unwrap();
        fs::create_dir_all(swapped.join("d")).unwrap();
        fs::write(swapped.join("d").join("new.txt"), b"new").unwrap();
        let out = update_paths(
            &db,
            &[root_str.clone()],
            &[swapped.to_string_lossy().to_string()],
        )
        .unwrap();
        assert!(matches!(out, UpdateOutcome::Updated(_)));
        assert_eq!(snap(&db), full_snap(&root_str, &db, "swap"));
        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn incremental_falls_back_on_ancestor_or_parent_type_change() {
        let (root, root_str, db) = setup_inc("parent");
        fs::create_dir_all(root.join("p")).unwrap();
        fs::write(root.join("p").join("x.txt"), b"x").unwrap();
        build(&db, &[root_str.clone()], &mut |_| {}).unwrap();
        // 父目录消失但只收到子项事件：通过祖先循环移除幽灵父目录，仍走增量。
        fs::remove_dir_all(root.join("p")).unwrap();
        let out = update_paths(
            &db,
            &[root_str.clone()],
            &[root.join("p").join("x.txt").to_string_lossy().to_string()],
        )
        .unwrap();
        assert!(matches!(out, UpdateOutcome::Updated(_)));
        assert_eq!(snap(&db), full_snap(&root_str, &db, "ghost-parent"));
        // 旧文件位置变成带子项的目录，但只收到深层子项事件：不能只升级父条目而漏扫子项。
        fs::write(root.join("solo"), b"s").unwrap();
        build(&db, &[root_str.clone()], &mut |_| {}).unwrap();
        fs::remove_file(root.join("solo")).unwrap();
        fs::create_dir_all(root.join("solo")).unwrap();
        fs::write(root.join("solo").join("child.txt"), b"c").unwrap();
        let out = update_paths(
            &db,
            &[root_str.clone()],
            &[root
                .join("solo")
                .join("child.txt")
                .to_string_lossy()
                .to_string()],
        )
        .unwrap();
        assert!(matches!(out, UpdateOutcome::NeedFull));
        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn incremental_preserves_entries_for_missing_root() {
        let base = std::env::temp_dir().join(format!("clingx-inc-missing-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let r1 = base.join("r1");
        let r2 = base.join("r2");
        fs::create_dir_all(&r1).unwrap();
        fs::create_dir_all(&r2).unwrap();
        fs::write(r1.join("a.txt"), b"a").unwrap();
        fs::write(r2.join("keep.txt"), b"keep").unwrap();
        let r1s = fs::canonicalize(&r1).unwrap().to_string_lossy().to_string();
        let r2s = fs::canonicalize(&r2).unwrap().to_string_lossy().to_string();
        let db = base.join("idx.bin").to_string_lossy().to_string();
        build(&db, &[r1s.clone(), r2s.clone()], &mut |_| {}).unwrap();
        // 模拟外置卷/第二个根未挂载：路径消失，但仍作为 roots 传入。
        fs::rename(&r2, base.join("r2-unmounted")).unwrap();
        fs::write(r1.join("a.txt"), b"changed").unwrap();
        let a_path = format!("{}/a.txt", r1s);
        let out = update_paths(&db, &[r1s.clone(), r2s.clone()], &[a_path.clone()]).unwrap();
        assert!(matches!(out, UpdateOutcome::Updated(_)));
        let idx = Index::open(&db).unwrap();
        assert!(idx.find_by_path(&format!("{}/keep.txt", r2s)).is_some());
        assert!(idx.roots().contains(&r2s));
        let a = idx.find_by_path(&a_path).unwrap();
        assert_eq!(idx.size(a), 7);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn incremental_handles_type_replacement() {
        let (root, root_str, db) = setup_inc("replace");
        // 文件 → 目录（带子树）。
        fs::remove_file(root.join("a.txt")).unwrap();
        fs::create_dir_all(root.join("a.txt").join("child")).unwrap();
        fs::write(root.join("a.txt").join("child").join("inside.txt"), b"zz").unwrap();
        let out = update_paths(
            &db,
            &[root_str.clone()],
            &[root.join("a.txt").to_string_lossy().to_string()],
        )
        .unwrap();
        assert!(matches!(out, UpdateOutcome::Updated(_)));
        assert_eq!(snap(&db), full_snap(&root_str, &db, "replace-dir"));
        // 目录 → 文件。
        fs::remove_dir_all(root.join("a.txt")).unwrap();
        fs::write(root.join("a.txt"), b"file-again").unwrap();
        let out = update_paths(
            &db,
            &[root_str.clone()],
            &[root.join("a.txt").to_string_lossy().to_string()],
        )
        .unwrap();
        assert!(matches!(out, UpdateOutcome::Updated(_)));
        assert_eq!(snap(&db), full_snap(&root_str, &db, "replace-file"));
        let _ = fs::remove_dir_all(root.parent().unwrap());
    }
}
