"""全盘文件名索引（Everything 风格）：SQLite 单文件，扫描 / 与 /Volumes 下的真实卷。"""

from __future__ import annotations

import errno
import os
import re as _re
import sqlite3
import stat
import sys
import tempfile
import time
from datetime import datetime, timezone

DEFAULT_DB = os.path.expanduser("~/Library/Application Support/clingx/index.sqlite")

SKIP_DIRS = {
    "/System/Volumes",
    "/Volumes",
    "/dev",
    "/private/var/folders",
}

SCHEMA = """
CREATE TABLE files(
    path TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    dir TEXT NOT NULL,
    name_lower TEXT NOT NULL,
    ext TEXT NOT NULL,
    is_dir INTEGER NOT NULL,
    size INTEGER NOT NULL,
    mtime REAL NOT NULL,
    atime REAL NOT NULL,
    btime REAL NOT NULL
) WITHOUT ROWID;
CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
"""


def _harden_parent_dir(parent: str) -> None:
    if parent.endswith(os.path.join("Application Support", "clingx")):
        try:
            os.chmod(parent, 0o700)
        except OSError:
            pass


def _harden_existing(target: str) -> None:
    if not os.path.exists(target):
        return
    try:
        if stat.S_IMODE(os.stat(target).st_mode) != 0o600:
            os.chmod(target, 0o600)
    except OSError:
        pass
    _harden_parent_dir(os.path.dirname(target))


def db_path(override: str | None = None) -> str:
    if override:
        return os.path.abspath(os.path.expanduser(override))
    env = os.environ.get("CLINGX_DB")
    if env:
        return os.path.abspath(os.path.expanduser(env))
    return DEFAULT_DB


def _same_as_root(path: str, root_stat) -> bool:
    try:
        st = os.stat(path)
    except OSError:
        return False
    return st.st_dev == root_stat.st_dev and st.st_ino == root_stat.st_ino


def discover_roots(extra: list[str] | None = None) -> list[str]:
    roots: list[str] = []
    if extra:
        for item in extra:
            item = os.path.abspath(os.path.expanduser(item))
            if os.path.isdir(item) and item not in roots:
                roots.append(item)
        return roots
    if os.path.isdir("/"):
        roots.append("/")
    volumes = "/Volumes"
    try:
        entries = sorted(os.scandir(volumes), key=lambda e: e.name)
    except OSError:
        entries = []
    root_stat = os.stat("/") if roots else None
    for entry in entries:
        path = entry.path
        try:
            if entry.is_symlink() or not entry.is_dir():
                continue
            if entry.name == "Recovery":
                continue
            if root_stat is not None and _same_as_root(path, root_stat):
                continue
            if path in roots:
                continue
            roots.append(path)
        except OSError:
            continue
    return roots


def _ext_of(name: str) -> str:
    idx = name.rfind(".")
    if idx <= 0 or idx == len(name) - 1:
        return ""
    return name[idx + 1:].lower()


def _is_permission_denied(exc: OSError) -> bool:
    return exc.errno in (errno.EACCES, errno.EPERM)


def _copy_old_subtree(old_conn, dirpath: str, skip: set[str]):
    prefix = "/" if dirpath == "/" else dirpath.rstrip("/") + "/"
    try:
        rows = old_conn.execute(
            "SELECT path,name,dir,ext,is_dir,size,mtime,atime,btime "
            "FROM files WHERE path >= ? ORDER BY path",
            (prefix,),
        )
    except sqlite3.Error:
        return
    for row in rows:
        if not row[0].startswith(prefix):
            break
        if row[0] in skip:
            continue
        yield row


def _old_entry_by_path(old_conn, path: str):
    if old_conn is None:
        return None
    try:
        return old_conn.execute(
            "SELECT path,name,dir,ext,is_dir,size,mtime,atime,btime "
            "FROM files WHERE path = ?",
            (path,),
        ).fetchone()
    except sqlite3.Error:
        return None


def walk_roots(roots: list[str], on_progress=None, skip_paths: set[str] | None = None,
               old_conn=None):
    """产出 (path, name, dir, ext, is_dir, size, mtime, atime, btime)。不跨文件系统边界。"""
    skip = SKIP_DIRS | (skip_paths or set())
    for root in roots:
        root = os.path.normpath(root)
        try:
            root_stat = os.stat(root)
        except OSError:
            continue
        root_dev = root_stat.st_dev
        stack = [(root, root_stat)]
        while stack:
            dirpath, dir_stat = stack.pop()
            try:
                with os.scandir(dirpath) as it:
                    entries = list(it)
            except OSError as exc:
                if old_conn is not None and _is_permission_denied(exc):
                    yield from _copy_old_subtree(old_conn, dirpath, skip)
                continue
            for entry in entries:
                path = entry.path
                try:
                    if entry.is_symlink():
                        continue
                except OSError:
                    continue
                if path in skip:
                    continue
                try:
                    st = entry.stat(follow_symlinks=False)
                except OSError:
                    old_row = _old_entry_by_path(old_conn, path)
                    if old_row is not None:
                        yield old_row
                    continue
                is_dir = entry.is_dir(follow_symlinks=False)
                if is_dir and st.st_dev != root_dev:
                    continue
                name = entry.name
                parent = dirpath if dirpath != "/" else "/"
                yield (
                    path,
                    name,
                    parent,
                    "" if is_dir else _ext_of(name),
                    1 if is_dir else 0,
                    st.st_size if not is_dir else 0,
                    st.st_mtime,
                    st.st_atime,
                    getattr(st, "st_birthtime", st.st_mtime),
                )
                if is_dir:
                    stack.append((path, st))
            if on_progress is not None:
                on_progress(dirpath)
        # 第二个卷可能在扫描期间挂载/卸载，不缓存任何状态


def build_index(db: str | None = None, roots: list[str] | None = None, progress=None) -> dict:
    """扫描并写入索引。先写临时文件，完成后原子替换，避免搜索读到半成品。"""
    target = db_path(db)
    parent = os.path.dirname(target)
    existed = os.path.isdir(parent)
    os.makedirs(parent, exist_ok=True)
    if existed:
        _harden_parent_dir(parent)
    else:
        try:
            os.chmod(parent, 0o700)
        except OSError:
            pass
    root_list = discover_roots(roots)
    tmp_fd, tmp_path = tempfile.mkstemp(prefix=".index-", suffix=".sqlite", dir=os.path.dirname(target))
    os.close(tmp_fd)
    os.unlink(tmp_path)

    started = time.time()
    files = dirs = 0
    batch = []
    old_conn = None
    if os.path.exists(target):
        try:
            old_conn = sqlite3.connect(target)
        except sqlite3.Error:
            old_conn = None
    skip = {target, tmp_path}
    for base in (target, tmp_path):
        for suffix in ("-journal", "-wal", "-shm"):
            skip.add(base + suffix)
    try:
        conn = sqlite3.connect(tmp_path)
        conn.executescript(SCHEMA)
        conn.execute("PRAGMA synchronous=OFF")
        conn.execute("PRAGMA journal_mode=OFF")
        conn.execute("BEGIN")
        last_report = started
        for row in walk_roots(root_list, skip_paths=skip, old_conn=old_conn):
            batch.append(row)
            if row[4]:
                dirs += 1
            else:
                files += 1
            if len(batch) >= 20000:
                conn.executemany(
                    "INSERT OR IGNORE INTO files(path,name,dir,name_lower,ext,is_dir,size,mtime,atime,btime) "
                    "VALUES(?,?,?,?,?,?,?,?,?,?)",
                    [(p, n, d, n.lower(), e, i, s, m, a, b) for p, n, d, e, i, s, m, a, b in batch],
                )
                conn.commit()
                conn.execute("BEGIN")
                batch.clear()
                now = time.time()
                if progress and now - last_report >= 1.0:
                    last_report = now
                    progress(files + dirs)
        if old_conn is not None:
            old_conn.close()
            old_conn = None
        if batch:
            conn.executemany(
                "INSERT OR IGNORE INTO files(path,name,dir,name_lower,ext,is_dir,size,mtime,atime,btime) "
                "VALUES(?,?,?,?,?,?,?,?,?,?)",
                [(p, n, d, n.lower(), e, i, s, m, a, b) for p, n, d, e, i, s, m, a, b in batch],
            )
        conn.commit()
        duration = time.time() - started
        built_at_unix = int(time.time())
        meta = {
            "built_at": datetime.fromtimestamp(built_at_unix, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "built_at_unix": str(built_at_unix),
            "duration_s": f"{duration:.2f}",
            "roots": "\n".join(root_list),
            "files": str(files),
            "dirs": str(dirs),
        }
        conn.executemany("INSERT OR REPLACE INTO meta(key,value) VALUES(?,?)", list(meta.items()))
        conn.commit()
        conn.execute("PRAGMA optimize")
        conn.close()
        os.replace(tmp_path, target)
        _harden_existing(target)
    except BaseException:
        if old_conn is not None:
            old_conn.close()
        try:
            os.unlink(tmp_path)
        except OSError:
            pass
        raise
    return {
        "db": target,
        "roots": root_list,
        "files": files,
        "dirs": dirs,
        "duration_s": round(duration, 2),
    }


def stats(db: str | None = None) -> dict:
    target = db_path(db)
    if not os.path.exists(target):
        return {"db": target, "exists": False}
    _harden_existing(target)
    conn = sqlite3.connect(f"file:{target}?mode=ro", uri=True)
    try:
        meta = dict(conn.execute("SELECT key, value FROM meta").fetchall())
        files = conn.execute("SELECT COUNT(*) FROM files WHERE is_dir=0").fetchone()[0]
        dirs = conn.execute("SELECT COUNT(*) FROM files WHERE is_dir=1").fetchone()[0]
        size = os.path.getsize(target)
    finally:
        conn.close()
    return {
        "db": target,
        "exists": True,
        "files": files,
        "dirs": dirs,
        "size_bytes": size,
        "meta": meta,
    }


_SQL_REGEX_CACHE: dict[str, _re.Pattern] = {}


def _sqlite_regexp(pattern: str, value: str | None) -> int:
    if value is None:
        return 0
    rx = _SQL_REGEX_CACHE.get(pattern)
    if rx is None:
        try:
            rx = _re.compile(pattern, _re.IGNORECASE)
        except _re.error:
            return 0
        if len(_SQL_REGEX_CACHE) > 128:
            _SQL_REGEX_CACHE.clear()
        _SQL_REGEX_CACHE[pattern] = rx
    return 1 if rx.search(value) else 0


def connect(db: str | None = None) -> sqlite3.Connection:
    target = db_path(db)
    _harden_existing(target)
    conn = sqlite3.connect(f"file:{target}?mode=ro", uri=True)
    conn.row_factory = sqlite3.Row
    conn.create_function("REGEXP", 2, _sqlite_regexp, deterministic=True)
    return conn


def verify(db: str | None = None) -> dict:
    target = db_path(db)
    result: dict = {"ok": False, "db": target}
    if not os.path.exists(target):
        result["error"] = "索引不存在"
        return result
    _harden_existing(target)
    try:
        conn = sqlite3.connect(f"file:{target}?mode=ro", uri=True)
        try:
            check = conn.execute("PRAGMA integrity_check").fetchone()[0]
            if check != "ok":
                result["error"] = f"数据库完整性检查失败：{check}"
                return result
            files = conn.execute("SELECT COUNT(*) FROM files WHERE is_dir=0").fetchone()[0]
            dirs = conn.execute("SELECT COUNT(*) FROM files WHERE is_dir=1").fetchone()[0]
        finally:
            conn.close()
    except sqlite3.Error as exc:
        result["error"] = f"数据库无法读取：{exc}"
        return result
    result.update({"ok": True, "files": int(files), "dirs": int(dirs),
                   "checksum": "sqlite-integrity"})
    return result


def main(argv=None) -> int:
    import argparse

    parser = argparse.ArgumentParser(prog="clingx index")
    sub = parser.add_subparsers(dest="cmd", required=True)
    b = sub.add_parser("build", help="扫描磁盘并重建索引")
    b.add_argument("--db")
    b.add_argument("--root", action="append", default=[], help="只索引指定目录（可重复）")
    s = sub.add_parser("stats", help="显示索引统计")
    s.add_argument("--db")
    s.add_argument("--json", action="store_true", help="输出 JSON")
    v = sub.add_parser("verify", help="校验索引完整性")
    v.add_argument("--db")
    v.add_argument("--json", action="store_true", help="输出 JSON")
    args = parser.parse_args(argv)
    if args.cmd == "build":
        def progress(n):
            print(f"\r已扫描 {n:,} 项…", end="", file=sys.stderr, flush=True)

        info = build_index(args.db, args.root or None, progress)
        if sys.stderr.isatty():
            print("\r", end="", file=sys.stderr)
        print(f"索引完成：{info['files']:,} 个文件，{info['dirs']:,} 个文件夹，用时 {info['duration_s']} 秒")
        print(f"数据库：{info['db']}")
        return 0
    if args.cmd == "verify":
        import json as _json
        info = verify(args.db)
        if getattr(args, "json", False):
            print(_json.dumps(info, ensure_ascii=False))
        elif info.get("ok"):
            print(f"索引完整：{info['files']:,} 个文件，{info['dirs']:,} 个文件夹"
                  f"（校验和：{info.get('checksum', 'ok')}）")
            print(f"索引文件：{info['db']}")
        else:
            print(f"索引校验失败：{info.get('error', '未知错误')}", file=sys.stderr)
        return 0 if info.get("ok") else 1
    info = stats(args.db)
    if getattr(args, "json", False):
        import json as _json
        if not info.get("exists"):
            print(_json.dumps({"db": info["db"], "exists": False}, ensure_ascii=False))
            return 1
        meta = info["meta"]
        try:
            built_at = int(meta.get("built_at_unix", "0"))
        except ValueError:
            built_at = 0
        try:
            duration_ms = int(round(float(meta.get("duration_s", "0")) * 1000))
        except ValueError:
            duration_ms = 0
        roots = [r for r in meta.get("roots", "").splitlines() if r]
        print(_json.dumps({
            "db": info["db"],
            "exists": True,
            "files": info["files"],
            "dirs": info["dirs"],
            "sizeBytes": info["size_bytes"],
            "builtAt": built_at,
            "builtAtIso": meta.get("built_at", ""),
            "durationMs": duration_ms,
            "roots": roots,
        }, ensure_ascii=False))
        return 0
    if not info.get("exists"):
        print(f"尚未建立索引：{info['db']}")
        return 1
    print(f"数据库：{info['db']}")
    print(f"文件：{info['files']:,}  文件夹：{info['dirs']:,}  大小：{info['size_bytes'] / 1048576:.1f} MB")
    for key in ("built_at", "duration_s", "roots"):
        if key in info["meta"]:
            print(f"{key}：{info['meta'][key]}")
    return 0
