//! clingx 命令行入口（Rust 核心）。

use std::time::Instant;

use crate::index;
use crate::json;
use crate::search::{search, search_all, search_window, SearchError};
use crate::server;

pub const VERSION: &str = match option_env!("CLINGX_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => env!("CARGO_PKG_VERSION"),
};

extern "C" {
    fn isatty(fd: i32) -> i32;
}

fn usage() -> &'static str {
    "用法：clingx <search|index|serve|engine|watch|version> [选项]\n运行 clingx --help 查看完整帮助。"
}

fn print_help() {
    println!(
        "clingx {} —— Cling 的伴随扩展：全盘索引搜索、[内容] 搜索、文件服务器、快捷筛选热键。

用法：
  clingx search <查询…> [-n N] [--offset N] [--all] [--json] [--deep] [--db PATH]
                  [--content-root DIR] [--max-size SIZE] [--rg-arg ARG]
  clingx index build [--db PATH] [--root DIR …]
  clingx index stats [--db PATH] [--json]
  clingx index verify [--db PATH] [--json]
  clingx serve [--host HOST] [--port PORT] [--token TOKEN] [--no-token] [--db PATH] [--deep]
               [--content-root DIR] [--max-size SIZE] [--rg-arg ARG]
               仅支持本机回环地址（127.0.0.1 / ::1 / localhost），非回环地址会被拒绝
  clingx engine [--db PATH]          内部持久搜索进程（helper 使用；stdin/stdout 逐行 JSON）
  clingx watch [--db PATH] [--root DIR …] [--debounce SECS] [--min-interval SECS]
               内部索引监听进程：FSEvents 防抖后自动重建索引，stdout 逐行报告 JSON 事件
  clingx version

查询语法：模糊子序列（report）、\"字面短语\"、'字面、!排除、.pdf、ext:a;b、in:downloads、
          folder:、file:、[内容词]、[a | b]、[!排除词]、content:词、
          case:/startwith:/endwith:/unique:/empty:/attrib:",
        VERSION
    );
}

fn parse_limit(s: &str) -> Option<usize> {
    let v: i64 = s.parse().ok()?;
    Some(if v <= 0 { 200 } else { v as usize })
}

fn cmd_search(args: &[String]) -> i32 {
    let mut limit: usize = 200;
    let mut offset: usize = 0;
    let mut all_results = false;
    let mut json_out = false;
    let mut deep = false;
    let mut db: Option<String> = None;
    let mut query_parts: Vec<String> = Vec::new();
    let mut content_roots: Vec<String> = Vec::new();
    let mut max_size: Option<String> = None;
    let mut rg_args: Vec<String> = Vec::new();
    let mut i = 0usize;
    let mut positional_only = false;
    while i < args.len() {
        let a = &args[i];
        if !positional_only && a == "--" {
            positional_only = true;
            i += 1;
            continue;
        }
        if !positional_only && a.starts_with('-') && a != "-" {
            match a.as_str() {
                "-n" | "--limit" => {
                    i += 1;
                    if i >= args.len() {
                        eprintln!("clingx search: {} 需要一个数字", a);
                        return 2;
                    }
                    match parse_limit(&args[i]) {
                        Some(v) => limit = v,
                        None => {
                            eprintln!("clingx search: 无效的数字：{}", args[i]);
                            return 2;
                        }
                    }
                }
                "--offset" => {
                    i += 1;
                    if i >= args.len() {
                        eprintln!("clingx search: --offset 需要一个数字");
                        return 2;
                    }
                    match args[i].parse::<usize>() {
                        Ok(v) => offset = v.min(1_000_000),
                        Err(_) => {
                            eprintln!("clingx search: 无效的偏移：{}", args[i]);
                            return 2;
                        }
                    }
                }
                "--all" => all_results = true,
                "--json" => json_out = true,
                "--deep" => deep = true,
                "--content-root" | "--deep-root" => {
                    i += 1;
                    if i >= args.len() {
                        eprintln!("clingx search: {} 需要一个目录", a);
                        return 2;
                    }
                    content_roots.push(args[i].clone());
                }
                "--max-size" | "--deep-max-size" => {
                    i += 1;
                    if i >= args.len() {
                        eprintln!("clingx search: {} 需要一个大小（如 64M / 0 表示不限）", a);
                        return 2;
                    }
                    max_size = Some(args[i].clone());
                }
                "--rg-arg" => {
                    i += 1;
                    if i >= args.len() {
                        eprintln!("clingx search: --rg-arg 需要一个参数");
                        return 2;
                    }
                    rg_args.push(args[i].clone());
                }
                "--db" => {
                    i += 1;
                    if i >= args.len() {
                        eprintln!("clingx search: --db 需要一个路径");
                        return 2;
                    }
                    db = Some(args[i].clone());
                }
                other => {
                    if let Some(v) = other.strip_prefix("--limit=") {
                        match parse_limit(v) {
                            Some(n) => limit = n,
                            None => {
                                eprintln!("clingx search: 无效的数字：{}", v);
                                return 2;
                            }
                        }
                    } else if let Some(v) = other.strip_prefix("--content-root=") {
                        content_roots.push(v.to_string());
                    } else if let Some(v) = other.strip_prefix("--deep-root=") {
                        content_roots.push(v.to_string());
                    } else if let Some(v) = other.strip_prefix("--max-size=") {
                        max_size = Some(v.to_string());
                    } else if let Some(v) = other.strip_prefix("--deep-max-size=") {
                        max_size = Some(v.to_string());
                    } else if let Some(v) = other.strip_prefix("--rg-arg=") {
                        rg_args.push(v.to_string());
                    } else if let Some(v) = other.strip_prefix("--offset=") {
                        match v.parse::<usize>() {
                            Ok(n) => offset = n.min(1_000_000),
                            Err(_) => {
                                eprintln!("clingx search: 无效的偏移：{}", v);
                                return 2;
                            }
                        }
                    } else if let Some(v) = other.strip_prefix("--db=") {
                        db = Some(v.to_string());
                    } else {
                        eprintln!("clingx search: 未知选项：{}", other);
                        eprintln!("{}", usage());
                        return 2;
                    }
                }
            }
        } else {
            query_parts.push(a.clone());
        }
        i += 1;
    }
    if query_parts.is_empty() {
        eprintln!("clingx search: 需要查询词");
        eprintln!("{}", usage());
        return 2;
    }
    let text = query_parts.join(" ");
    if !content_roots.is_empty() || max_size.is_some() || !rg_args.is_empty() {
        deep = true;
    }
    if !content_roots.is_empty() {
        std::env::set_var("CLINGX_DEEP_ROOTS", content_roots.join("\u{1e}"));
    }
    if let Some(ms) = max_size {
        std::env::set_var("CLINGX_DEEP_MAX_SIZE", ms);
    }
    if !rg_args.is_empty() {
        std::env::set_var("CLINGX_RG_ARGS", rg_args.join("\u{1e}"));
    }
    let found = if all_results {
        search_all(&text, offset, db.as_deref(), deep)
    } else if offset > 0 {
        search_window(&text, limit, offset, db.as_deref(), deep)
    } else {
        search(&text, limit, db.as_deref(), deep)
    };
    match found {
        Ok(res) => {
            for w in &res.warnings {
                eprintln!("提示：{}", w);
            }
            if json_out {
                println!("{}", res.to_json());
            } else {
                for r in &res.results {
                    println!("{}", r.path);
                }
            }
            0
        }
        Err(SearchError::IndexMissing(p)) => {
            eprintln!("索引不存在：{}", p);
            eprintln!("请先运行：clingx index build");
            2
        }
        Err(SearchError::IndexOpen(m)) => {
            eprintln!("{}", m);
            2
        }
    }
}

fn cmd_index(action: &str, args: &[String]) -> i32 {
    let mut db: Option<String> = None;
    let mut roots: Vec<String> = Vec::new();
    let mut json_out = false;
    let mut i = 0usize;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "--db" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("clingx index: --db 需要一个路径");
                    return 2;
                }
                db = Some(args[i].clone());
            }
            "--root" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("clingx index: --root 需要一个目录");
                    return 2;
                }
                roots.push(args[i].clone());
            }
            "--json" => json_out = true,
            _ => {
                if let Some(v) = a.strip_prefix("--db=") {
                    db = Some(v.to_string());
                } else if let Some(v) = a.strip_prefix("--root=") {
                    roots.push(v.to_string());
                } else {
                    eprintln!("clingx index: 未知参数：{}", a);
                    return 2;
                }
            }
        }
        i += 1;
    }
    let dbp = index::db_path(db.as_deref());
    match action {
        "build" => {
            let tty = unsafe { isatty(2) } != 0;
            let mut last = Instant::now();
            let mut progress = |n: u64| {
                if tty && last.elapsed().as_millis() >= 500 {
                    eprint!("\r已扫描 {} 项…", index::commafy(n));
                    let _ = std::io::Write::flush(&mut std::io::stderr());
                    last = Instant::now();
                }
            };
            match index::build(&dbp, &roots, &mut progress) {
                Ok(info) => {
                    if tty {
                        eprint!("\r{: <40}\r", "");
                    }
                    println!(
                        "索引完成：{} 个文件，{} 个文件夹，用时 {:.2} 秒",
                        index::commafy(info.files),
                        index::commafy(info.dirs),
                        info.duration_s
                    );
                    println!("索引文件：{}", info.db);
                    0
                }
                Err(e) => {
                    eprintln!("建立索引失败：{}", e);
                    1
                }
            }
        }
        "stats" => {
            let st = index::stats(&dbp);
            if json_out {
                println!("{}", index::stats_json(&st));
                return if st.exists { 0 } else { 1 };
            }
            if !st.exists {
                println!("尚未建立索引：{}", st.db);
                return 1;
            }
            println!("索引文件：{}", st.db);
            println!(
                "文件：{}  文件夹：{}  大小：{:.1} MB",
                index::commafy(st.files),
                index::commafy(st.dirs),
                st.size_bytes as f64 / 1_048_576.0
            );
            println!("built_at：{}", json::iso_utc(st.built_at));
            println!("duration_s：{:.2}", st.duration_ms as f64 / 1000.0);
            println!("roots：{}", st.roots);
            0
        }
        "verify" => match index::verify(&dbp) {
            Ok(info) => {
                if json_out {
                    println!(
                        "{{\"ok\":true,\"db\":{},\"files\":{},\"dirs\":{},\"checksum\":{}}}",
                        json::quote(&info.db),
                        info.files,
                        info.dirs,
                        json::quote(info.checksum)
                    );
                } else {
                    println!(
                        "索引完整：{} 个文件，{} 个文件夹（校验和：{}）",
                        index::commafy(info.files),
                        index::commafy(info.dirs),
                        info.checksum
                    );
                    println!("索引文件：{}", info.db);
                }
                0
            }
            Err(e) => {
                if json_out {
                    println!(
                        "{{\"ok\":false,\"db\":{},\"error\":{}}}",
                        json::quote(&dbp),
                        json::quote(&e.to_string())
                    );
                } else {
                    eprintln!("索引校验失败：{}", e);
                }
                1
            }
        },
        other => {
            eprintln!("clingx index: 未知子命令：{}（可用：build、stats、verify）", other);
            2
        }
    }
}

fn cmd_engine(args: &[String]) -> i32 {
    let mut db: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        let a = &args[i];
        if a == "--db" {
            i += 1;
            if i >= args.len() {
                eprintln!("clingx engine: --db 需要一个路径");
                return 2;
            }
            db = Some(args[i].clone());
        } else if let Some(v) = a.strip_prefix("--db=") {
            db = Some(v.to_string());
        } else {
            eprintln!("clingx engine: 未知选项：{}", a);
            return 2;
        }
        i += 1;
    }
    crate::engine::run(db.as_deref())
}

fn cmd_serve(args: &[String]) -> i32 {
    let mut host = "127.0.0.1".to_string();
    let mut port: u16 = 8765;
    let mut token: Option<String> = None;
    let mut no_token = false;
    let mut db: Option<String> = None;
    let mut deep = false;
    let mut content_roots: Vec<String> = Vec::new();
    let mut max_size: Option<String> = None;
    let mut rg_args: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "--host" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("clingx serve: --host 需要一个地址");
                    return 2;
                }
                host = args[i].clone();
            }
            "--port" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("clingx serve: --port 需要一个端口号");
                    return 2;
                }
                match args[i].parse::<u16>() {
                    Ok(v) => port = v,
                    Err(_) => {
                        eprintln!("clingx serve: 无效的端口：{}", args[i]);
                        return 2;
                    }
                }
            }
            "--token" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("clingx serve: --token 需要一个字符串");
                    return 2;
                }
                token = Some(args[i].clone());
            }
            "--no-token" => no_token = true,
            "--db" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("clingx serve: --db 需要一个路径");
                    return 2;
                }
                db = Some(args[i].clone());
            }
            "--deep" => deep = true,
            "--content-root" | "--deep-root" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("clingx serve: {} 需要一个目录", a);
                    return 2;
                }
                content_roots.push(args[i].clone());
            }
            "--max-size" | "--deep-max-size" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("clingx serve: {} 需要一个大小（如 64M / 0 表示不限）", a);
                    return 2;
                }
                max_size = Some(args[i].clone());
            }
            "--rg-arg" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("clingx serve: --rg-arg 需要一个参数");
                    return 2;
                }
                rg_args.push(args[i].clone());
            }
            other => {
                if let Some(v) = other.strip_prefix("--host=") {
                    host = v.to_string();
                } else if let Some(v) = other.strip_prefix("--port=") {
                    match v.parse::<u16>() {
                        Ok(p) => port = p,
                        Err(_) => {
                            eprintln!("clingx serve: 无效的端口：{}", v);
                            return 2;
                        }
                    }
                } else if let Some(v) = other.strip_prefix("--token=") {
                    token = Some(v.to_string());
                } else if let Some(v) = other.strip_prefix("--db=") {
                    db = Some(v.to_string());
                } else if let Some(v) = other.strip_prefix("--content-root=") {
                    content_roots.push(v.to_string());
                } else if let Some(v) = other.strip_prefix("--deep-root=") {
                    content_roots.push(v.to_string());
                } else if let Some(v) = other.strip_prefix("--max-size=") {
                    max_size = Some(v.to_string());
                } else if let Some(v) = other.strip_prefix("--deep-max-size=") {
                    max_size = Some(v.to_string());
                } else if let Some(v) = other.strip_prefix("--rg-arg=") {
                    rg_args.push(v.to_string());
                } else {
                    eprintln!("clingx serve: 未知选项：{}", other);
                    return 2;
                }
            }
        }
        i += 1;
    }
    if !content_roots.is_empty() || max_size.is_some() || !rg_args.is_empty() {
        deep = true;
    }
    if !content_roots.is_empty() {
        std::env::set_var("CLINGX_DEEP_ROOTS", content_roots.join("\u{1e}"));
    }
    if let Some(ms) = max_size {
        std::env::set_var("CLINGX_DEEP_MAX_SIZE", ms);
    }
    if !rg_args.is_empty() {
        std::env::set_var("CLINGX_RG_ARGS", rg_args.join("\u{1e}"));
    }
    server::serve(&host, port, db, token, no_token, deep)
}

fn cmd_watch(args: &[String]) -> i32 {
    let mut db: Option<String> = None;
    let mut roots: Vec<String> = Vec::new();
    let mut debounce: f64 = 5.0;
    let mut min_interval: f64 = 30.0;
    let mut i = 0usize;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "--db" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("clingx watch: --db 需要一个路径");
                    return 2;
                }
                db = Some(args[i].clone());
            }
            "--root" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("clingx watch: --root 需要一个目录");
                    return 2;
                }
                roots.push(args[i].clone());
            }
            "--debounce" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("clingx watch: --debounce 需要秒数");
                    return 2;
                }
                match args[i].parse::<f64>() {
                    Ok(v) if v.is_finite() && v >= 0.0 => debounce = v,
                    _ => {
                        eprintln!("clingx watch: 无效的 --debounce：{}", args[i]);
                        return 2;
                    }
                }
            }
            "--min-interval" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("clingx watch: --min-interval 需要秒数");
                    return 2;
                }
                match args[i].parse::<f64>() {
                    Ok(v) if v.is_finite() && v >= 0.0 => min_interval = v,
                    _ => {
                        eprintln!("clingx watch: 无效的 --min-interval：{}", args[i]);
                        return 2;
                    }
                }
            }
            other => {
                if let Some(v) = other.strip_prefix("--db=") {
                    db = Some(v.to_string());
                } else if let Some(v) = other.strip_prefix("--root=") {
                    roots.push(v.to_string());
                } else if let Some(v) = other.strip_prefix("--debounce=") {
                    match v.parse::<f64>() {
                        Ok(x) if x.is_finite() && x >= 0.0 => debounce = x,
                        _ => {
                            eprintln!("clingx watch: 无效的 --debounce：{}", v);
                            return 2;
                        }
                    }
                } else if let Some(v) = other.strip_prefix("--min-interval=") {
                    match v.parse::<f64>() {
                        Ok(x) if x.is_finite() && x >= 0.0 => min_interval = x,
                        _ => {
                            eprintln!("clingx watch: 无效的 --min-interval：{}", v);
                            return 2;
                        }
                    }
                } else {
                    eprintln!("clingx watch: 未知选项：{}", other);
                    return 2;
                }
            }
        }
        i += 1;
    }
    let db_path = index::db_path(db.as_deref());
    crate::watch::run(&db_path, &roots, debounce, min_interval)
}

pub fn run(args: Vec<String>) -> i32 {
    if args.is_empty() {
        eprintln!("{}", usage());
        return 2;
    }
    match args[0].as_str() {
        "--version" | "-V" | "version" => {
            println!("clingx {}", VERSION);
            0
        }
        "--help" | "-h" | "help" => {
            print_help();
            0
        }
        "search" => cmd_search(&args[1..]),
        "index" => {
            if args.len() < 2 {
                eprintln!("clingx index: 需要子命令：build、stats 或 verify");
                return 2;
            }
            cmd_index(&args[1], &args[2..])
        }
        "serve" => cmd_serve(&args[1..]),
        "engine" => cmd_engine(&args[1..]),
        "watch" => cmd_watch(&args[1..]),
        other => {
            eprintln!("clingx: 未知命令：{}", other);
            eprintln!("{}", usage());
            2
        }
    }
}
