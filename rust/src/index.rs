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

use std::collections::HashSet;
use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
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

fn walk_roots(
    roots: &[String],
    skip: &HashSet<String>,
    progress: &mut dyn FnMut(u64),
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
                Err(_) => continue,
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
                    Err(_) => continue,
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

pub fn build(
    db: &str,
    roots: &[String],
    progress: &mut dyn FnMut(u64),
) -> io::Result<BuildInfo> {
    let target = PathBuf::from(db);
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let root_list = discover_roots(roots);
    let started = Instant::now();
    let tmp_path = tmp_path_for(&target);
    let tmp_str = tmp_path.to_string_lossy().to_string();
    let mut skip: HashSet<String> = HashSet::new();
    skip.insert(db.to_string());
    skip.insert(tmp_str.clone());

    let mut entries = walk_roots(&root_list, &skip, progress);
    entries.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
    entries.dedup_by(|a, b| a.path == b.path);

    let files = entries.iter().filter(|e| !e.is_dir).count() as u64;
    let dirs = entries.iter().filter(|e| e.is_dir).count() as u64;
    let count = entries.len();

    let write_result = (|| -> io::Result<()> {
        let f = File::create(&tmp_path)?;
        let mut w = BufWriter::with_capacity(1 << 20, f);
        w.write_all(&[0u8; HEADER_SIZE])?;
        let mut pos: u64 = HEADER_SIZE as u64;

        // names 段
        let names_off = pos;
        let mut offs: Vec<u32> = Vec::with_capacity(count + 1);
        let mut blob: Vec<u8> = Vec::new();
        for e in &entries {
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
        for e in &entries {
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
        for e in &entries {
            buf.extend_from_slice(&e.size.to_le_bytes());
        }
        w.write_all(&buf)?;
        pos += buf.len() as u64;
        drop(buf);

        // mtime
        pos = pad8(&mut w, pos)?;
        let mtime_off = pos;
        let mut buf: Vec<u8> = Vec::with_capacity(count * 8);
        for e in &entries {
            buf.extend_from_slice(&e.mtime.to_bits().to_le_bytes());
        }
        w.write_all(&buf)?;
        pos += buf.len() as u64;
        drop(buf);

        // atime
        pos = pad8(&mut w, pos)?;
        let atime_off = pos;
        let mut buf: Vec<u8> = Vec::with_capacity(count * 8);
        for e in &entries {
            buf.extend_from_slice(&e.atime.to_bits().to_le_bytes());
        }
        w.write_all(&buf)?;
        pos += buf.len() as u64;
        drop(buf);

        // btime（创建时间，macOS st_birthtime）
        pos = pad8(&mut w, pos)?;
        let btime_off = pos;
        let mut buf: Vec<u8> = Vec::with_capacity(count * 8);
        for e in &entries {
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
        Ok(())
    })();

    if let Err(e) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    fs::rename(&tmp_path, &target)?;
    let duration_s = started.elapsed().as_secs_f64();
    Ok(BuildInfo {
        db: db.to_string(),
        files,
        dirs,
        duration_s,
    })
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
        let len = file.metadata()?.len() as usize;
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
    if version >= 2 {
        let _ = f.read_exact(&mut h[V1_HEADER_SIZE..]);
    }
    let roots_off = read_u64(&h, 112) as u64;
    let roots_len = read_u64(&h, 120) as usize;
    let mut roots_bytes = vec![0u8; roots_len];
    let roots = if f.seek(SeekFrom::Start(roots_off)).is_ok() && f.read_exact(&mut roots_bytes).is_ok() {
        String::from_utf8_lossy(&roots_bytes).to_string()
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
