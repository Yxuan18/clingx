//! 极简 ZIP 写入器（DEFLATE 压缩，UTF-8 文件名），无外部 crate 依赖。
//! 压缩使用 macOS 自带的 zlib（系统库 libz）。

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::raw::{c_char, c_int, c_uint, c_ulong, c_void};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_ZIP_ENTRIES: usize = 2000;
pub const MAX_ZIP_BYTES: u64 = 4 * 1024 * 1024 * 1024;

static COUNTER: AtomicU64 = AtomicU64::new(0);

const fn make_crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}
static CRC_TABLE: [u32; 256] = make_crc_table();

fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc = CRC_TABLE[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}

fn dos_datetime(secs: f64) -> (u16, u16) {
    let total = if secs.is_finite() && secs > 0.0 {
        secs as u64
    } else {
        0
    };
    let days = total / 86400;
    let rem = total % 86400;
    let (h, mi, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days as i64 + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    let year = if y < 1980 {
        1980
    } else if y > 2107 {
        2107
    } else {
        y as u16
    };
    let date = ((year - 1980) << 9) | ((m as u16) << 5) | (d as u16);
    let time = ((h as u16) << 11) | ((mi as u16) << 5) | ((s as u16) / 2);
    (time, date)
}

#[repr(C)]
struct ZStream {
    next_in: *const u8,
    avail_in: c_uint,
    total_in: c_ulong,
    next_out: *mut u8,
    avail_out: c_uint,
    total_out: c_ulong,
    msg: *const c_char,
    state: *mut c_void,
    zalloc: *mut c_void,
    zfree: *mut c_void,
    opaque: *mut c_void,
    data_type: c_int,
    adler: c_ulong,
    reserved: c_ulong,
}

#[link(name = "z")]
extern "C" {
    fn zlibVersion() -> *const c_char;
    fn deflateInit2_(
        strm: *mut ZStream,
        level: c_int,
        method: c_int,
        window_bits: c_int,
        mem_level: c_int,
        strategy: c_int,
        version: *const c_char,
        stream_size: c_int,
    ) -> c_int;
    fn deflate(strm: *mut ZStream, flush: c_int) -> c_int;
    fn deflateEnd(strm: *mut ZStream) -> c_int;
}

struct EntryMeta {
    name: Vec<u8>,
    crc: u32,
    size: u64,
    compressed: u64,
    offset: u32,
    time: u16,
    date: u16,
}

/// 把 `src` 以 raw DEFLATE（level 1）写入 `f`，返回 (crc, 压缩后字节数, 读取字节数)。
fn write_deflated(
    f: &mut File,
    pos: &mut u64,
    src: &mut File,
) -> io::Result<(u32, u64, u64)> {
    let mut z: ZStream = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        deflateInit2_(
            &mut z,
            1,
            8,    // Z_DEFLATED
            -15,  // raw deflate
            8,    // Z_DEFAULT_MEMLEVEL
            0,    // Z_DEFAULT_STRATEGY
            zlibVersion(),
            std::mem::size_of::<ZStream>() as c_int,
        )
    };
    if rc != 0 {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!("zlib 初始化失败：{rc}"),
        ));
    }
    let mut crc = 0xFFFF_FFFFu32;
    let mut read_total: u64 = 0;
    let mut written: u64 = 0;
    let mut buf = vec![0u8; 256 * 1024];
    let mut out = vec![0u8; 256 * 1024];
    let finish = |z: &mut ZStream, out: &mut [u8], f: &mut File, pos: &mut u64, written: &mut u64| -> io::Result<bool> {
        loop {
            z.next_out = out.as_mut_ptr();
            z.avail_out = out.len() as c_uint;
            let rc = unsafe { deflate(z, 4) }; // Z_FINISH
            let produced = out.len() - z.avail_out as usize;
            if produced > 0 {
                write_count(f, pos, &out[..produced])?;
                *written += produced as u64;
            }
            if rc == 1 {
                return Ok(true); // Z_STREAM_END
            }
            if rc != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    format!("zlib 压缩失败：{rc}"),
                ));
            }
        }
    };
    let result = (|| -> io::Result<()> {
        loop {
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            crc = crc32_update(crc, &buf[..n]);
            read_total += n as u64;
            z.next_in = buf.as_ptr();
            z.avail_in = n as c_uint;
            while z.avail_in > 0 {
                z.next_out = out.as_mut_ptr();
                z.avail_out = out.len() as c_uint;
                let rc = unsafe { deflate(&mut z, 0) }; // Z_NO_FLUSH
                if rc != 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::Other,
                        format!("zlib 压缩失败：{rc}"),
                    ));
                }
                let produced = out.len() - z.avail_out as usize;
                if produced > 0 {
                    write_count(f, pos, &out[..produced])?;
                    written += produced as u64;
                }
            }
        }
        finish(&mut z, &mut out, f, pos, &mut written)?;
        Ok(())
    })();
    unsafe {
        deflateEnd(&mut z);
    }
    result?;
    Ok((crc ^ 0xFFFF_FFFF, written, read_total))
}

fn write_count(f: &mut File, pos: &mut u64, data: &[u8]) -> io::Result<()> {
    f.write_all(data)?;
    *pos += data.len() as u64;
    Ok(())
}

/// 按 Python 参考实现的命名规则处理重名：`name (2).ext`。
fn unique_arcname(raw: &str, used: &HashSet<String>) -> String {
    if !used.contains(raw) {
        return raw.to_string();
    }
    let (base, ext, has_dot) = match raw.rfind('.') {
        Some(p) => (raw[..p].to_string(), raw[p + 1..].to_string(), true),
        None => (raw.to_string(), String::new(), false),
    };
    let mut i = 2usize;
    loop {
        let cand = if has_dot {
            format!("{base} ({i}).{ext}")
        } else {
            format!("{raw} ({i})")
        };
        if !used.contains(&cand) {
            return cand;
        }
        i += 1;
    }
}

/// 生成临时 zip，返回 (路径, 字节数)。调用方负责流式发送并删除临时文件。
pub fn build_zip(paths: &[String]) -> Result<(PathBuf, u64), String> {
    let tmp = std::env::temp_dir().join(format!(
        "clingx-{}-{}-{}.zip",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| -> Result<(), String> {
        let mut f = File::create(&tmp).map_err(|e| format!("无法创建临时文件：{e}"))?;
        let mut pos: u64 = 0;
        let mut used: HashSet<String> = HashSet::new();
        let mut entries: Vec<EntryMeta> = Vec::new();
        let mut total: u64 = 0;

        for item in paths {
            if item.contains('\0') {
                continue;
            }
            let expanded = crate::index::expand_user(item);
            let real = match fs::canonicalize(Path::new(&expanded)) {
                Ok(p) => p,
                Err(_) => continue,
            };
            let meta = match fs::metadata(&real) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if !meta.is_file() {
                continue;
            }
            let size = meta.len();
            if total.saturating_add(size) > MAX_ZIP_BYTES || size > u32::MAX as u64 {
                continue;
            }
            let raw_name = real
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "file".to_string());
            let arcname = unique_arcname(&raw_name, &used);
            let name_bytes = arcname.as_bytes().to_vec();
            if name_bytes.len() > u16::MAX as usize {
                continue;
            }
            if pos + 30 > u32::MAX as u64 {
                continue;
            }
            let mut src = match fs::OpenOptions::new()
                .read(true)
                .custom_flags(0x0100) // O_NOFOLLOW：拒绝在解析后被替换成符号链接
                .open(&real)
            {
                Ok(s) => s,
                Err(_) => continue,
            };
            if !src.metadata().map(|m| m.is_file()).unwrap_or(false) {
                continue;
            }
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            let (dtime, ddate) = dos_datetime(mtime);
            let offset = pos as u32;

            let mut lh: Vec<u8> = Vec::with_capacity(30 + name_bytes.len());
            lh.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            lh.extend_from_slice(&20u16.to_le_bytes());
            lh.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 文件名
            lh.extend_from_slice(&8u16.to_le_bytes()); // DEFLATED
            lh.extend_from_slice(&dtime.to_le_bytes());
            lh.extend_from_slice(&ddate.to_le_bytes());
            lh.extend_from_slice(&0u32.to_le_bytes());
            lh.extend_from_slice(&0u32.to_le_bytes());
            lh.extend_from_slice(&0u32.to_le_bytes());
            lh.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            lh.extend_from_slice(&0u16.to_le_bytes());
            lh.extend_from_slice(&name_bytes);
            write_count(&mut f, &mut pos, &lh).map_err(|e| e.to_string())?;

            let (crc_final, compressed, read_total) = match write_deflated(&mut f, &mut pos, &mut src) {
                Ok(v) => v,
                Err(e) => return Err(format!("压缩失败：{e}")),
            };
            if read_total != size {
                return Err("文件在打包过程中发生变化".to_string());
            }
            if compressed > u32::MAX as u64 {
                return Err("压缩后文件过大".to_string());
            }
            f.seek(SeekFrom::Start(offset as u64 + 14))
                .map_err(|e| e.to_string())?;
            let mut patch = Vec::with_capacity(12);
            patch.extend_from_slice(&crc_final.to_le_bytes());
            patch.extend_from_slice(&(compressed as u32).to_le_bytes());
            patch.extend_from_slice(&(size as u32).to_le_bytes());
            f.write_all(&patch).map_err(|e| e.to_string())?;
            f.seek(SeekFrom::Start(pos)).map_err(|e| e.to_string())?;

            used.insert(arcname);
            entries.push(EntryMeta {
                name: name_bytes,
                crc: crc_final,
                size,
                compressed,
                offset,
                time: dtime,
                date: ddate,
            });
            total += size;
        }

        let cd_offset = pos;
        for e in &entries {
            let mut ch: Vec<u8> = Vec::with_capacity(46 + e.name.len());
            ch.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            ch.extend_from_slice(&20u16.to_le_bytes());
            ch.extend_from_slice(&20u16.to_le_bytes());
            ch.extend_from_slice(&0x0800u16.to_le_bytes());
            ch.extend_from_slice(&8u16.to_le_bytes()); // DEFLATED
            ch.extend_from_slice(&e.time.to_le_bytes());
            ch.extend_from_slice(&e.date.to_le_bytes());
            ch.extend_from_slice(&e.crc.to_le_bytes());
            ch.extend_from_slice(&(e.compressed as u32).to_le_bytes());
            ch.extend_from_slice(&(e.size as u32).to_le_bytes());
            ch.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
            ch.extend_from_slice(&0u16.to_le_bytes());
            ch.extend_from_slice(&0u16.to_le_bytes());
            ch.extend_from_slice(&0u16.to_le_bytes());
            ch.extend_from_slice(&0u16.to_le_bytes());
            ch.extend_from_slice(&0u32.to_le_bytes());
            ch.extend_from_slice(&e.offset.to_le_bytes());
            ch.extend_from_slice(&e.name);
            write_count(&mut f, &mut pos, &ch).map_err(|e| e.to_string())?;
        }
        let cd_size = pos - cd_offset;
        if entries.len() > u16::MAX as usize {
            return Err("文件过多".to_string());
        }
        let mut eocd: Vec<u8> = Vec::with_capacity(22);
        eocd.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes());
        eocd.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        eocd.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        eocd.extend_from_slice(&(cd_size as u32).to_le_bytes());
        eocd.extend_from_slice(&(cd_offset as u32).to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes());
        write_count(&mut f, &mut pos, &eocd).map_err(|e| e.to_string())?;
        f.flush().map_err(|e| e.to_string())?;
        Ok(())
    })();
    match result {
        Ok(()) => {
            let size = fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
            Ok((tmp, size))
        }
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}
