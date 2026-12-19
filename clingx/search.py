"""搜索入口：Everything 兼容 AST 求值 + SQLite 索引（Python 参考实现）。

Rust 核心 rust/src/search.rs 与本文件语义保持一致；SQL 只做可证明必要的预筛
（pushdown 必须返回超集），最终匹配和排序都在 Python 里按同一套 AST 求值。
"""

from __future__ import annotations

import heapq
import math
import os
import sqlite3
import time

from . import content
from .index import connect, db_path
from .query import (
    And,
    Attrib,
    CaseSensitive,
    Content,
    DateAccessed,
    DateCreated,
    DateMod,
    DirsOnly,
    Dupe,
    Empty,
    Ext,
    FilesOnly,
    Fuzzy,
    InDirs,
    NameContains,
    NameEndsWith,
    NameExact,
    NameGlob,
    NameStartsWith,
    Never,
    Not,
    Or,
    PathContains,
    PathGlob,
    Query,
    RegexPattern,
    Size,
    Unique,
    fuzzy_subsequence,
    glob_fuzzy,
    glob_match,
    like_escape,
    parse_query,
)

BASE_COLUMNS = "path,name,name_lower,ext,is_dir,size,mtime"


def _row_columns(has_times: bool) -> str:
    if has_times:
        return BASE_COLUMNS + ",atime,btime"
    return BASE_COLUMNS + ",0.0 AS atime,0.0 AS btime"


def _has_times(conn: sqlite3.Connection) -> bool:
    cols = {r[1] for r in conn.execute("PRAGMA table_info(files)")}
    return "atime" in cols and "btime" in cols


class _Ctx:
    __slots__ = ("content_sets", "dupe", "has_times", "conn", "_empty_cache")

    def __init__(self, content_sets, dupe, has_times, conn=None):
        self.content_sets = content_sets
        self.dupe = dupe
        self.has_times = has_times
        self.conn = conn
        self._empty_cache: dict[str, bool] = {}

    def dir_has_children(self, path: str) -> bool:
        cached = self._empty_cache.get(path)
        if cached is not None:
            return cached
        prefix = "/" if path == "/" else path + "/"
        has = False
        if self.conn is not None:
            row = self.conn.execute(
                "SELECT path FROM files WHERE path > ? ORDER BY path LIMIT 1", (prefix,)
            ).fetchone()
            if row is not None:
                nxt = row[0]
                has = nxt.startswith(prefix) and len(nxt) > len(path)
        self._empty_cache[path] = has
        return has


class IndexMissing(Exception):
    pass


def _sql_escape_glob(value: str) -> str:
    out = []
    for ch in value:
        if ch in "*?[":
            out.append("[" + ch + "]")
        else:
            out.append(ch)
    return "".join(out)


def _sql_glob_pattern(pattern: str) -> str:
    """把我们的 glob（只认 * ?）转成 SQLite GLOB 模式（转义 [）。"""
    return pattern.replace("[", "[[]")


def _path_tier(path: str, home_prefix: str) -> int:
    if "/." in path:
        return 2
    if path.startswith(home_prefix):
        rel = path[len(home_prefix):]
        if rel.startswith("Library/"):
            return 1
        return 0
    return 1


def _home_prefix() -> str:
    home = os.path.normpath(os.path.expanduser("~"))
    return "/" if home == "/" else home + "/"


def _path_glob_prefix(directory: str) -> str:
    directory = os.path.normpath(directory)
    if directory == "/":
        return "/*"
    return _sql_escape_glob(directory) + "/*"


def _normalize_path(path: str) -> str:
    prefix = "/System/Volumes/Data/"
    if path.startswith(prefix):
        return "/" + path[len(prefix):]
    return path


# MARK: - AST 求值（与 Rust 逐字镜像）

def _path_is_hidden(path: str) -> bool:
    return any(c and c not in (".", "..") and c.startswith(".") for c in path.split("/"))


def _eval_node(node, row, ctx: _Ctx, scoring: bool, cs: bool = False):
    if isinstance(node, And):
        total = 0
        for child in node.children:
            s = _eval_node(child, row, ctx, scoring, cs)
            if s is None:
                return None
            total += s
        return total
    if isinstance(node, Or):
        best = None
        for child in node.children:
            s = _eval_node(child, row, ctx, scoring, cs)
            if s is not None and (best is None or s < best):
                best = s
        return best
    if isinstance(node, Not):
        return 0 if _eval_node(node.child, row, ctx, False, cs) is None else None
    if isinstance(node, CaseSensitive):
        return _eval_node(node.child, row, ctx, scoring, True)
    name = row["name"] if cs else row["name_lower"]
    if isinstance(node, NameContains):
        if node.text not in name:
            return None
        if not scoring:
            return 0
        if name == node.text:
            return 0
        if name.startswith(node.text):
            return 1
        return 2
    if isinstance(node, NameExact):
        return 0 if name == node.text else None
    if isinstance(node, NameGlob):
        if glob_match(node.pattern, name):
            return 3 if scoring else 0
        return None
    if isinstance(node, NameStartsWith):
        return (1 if scoring else 0) if name.startswith(node.text) else None
    if isinstance(node, NameEndsWith):
        return (2 if scoring else 0) if name.endswith(node.text) else None
    if isinstance(node, Fuzzy):
        if fuzzy_subsequence(node.term, name):
            return 4 if scoring else 0
        return None
    if isinstance(node, PathContains):
        text = row["path"] if cs else row["path"].lower()
        return 0 if node.text in text else None
    if isinstance(node, PathGlob):
        text = row["path"] if cs else row["path"].lower()
        return 0 if glob_match(node.pattern, text) else None
    if isinstance(node, Ext):
        if row["is_dir"] or row["ext"] not in node.extensions:
            return None
        return 0
    if isinstance(node, FilesOnly):
        return None if row["is_dir"] else 0
    if isinstance(node, DirsOnly):
        return 0 if row["is_dir"] else None
    if isinstance(node, Size):
        size = row["size"]
        if size < node.lo or (node.hi is not None and size >= node.hi):
            return None
        return 0
    if isinstance(node, DateMod):
        m = row["mtime"]
        if node.lo <= m < node.hi:
            return 0
        return None
    if isinstance(node, DateCreated):
        if not ctx.has_times:
            return None
        m = row["btime"]
        if node.lo <= m < node.hi:
            return 0
        return None
    if isinstance(node, DateAccessed):
        if not ctx.has_times:
            return None
        m = row["atime"]
        if node.lo <= m < node.hi:
            return 0
        return None
    if isinstance(node, RegexPattern):
        text = row["path"] if node.on_path else name
        if node.compiled is not None and node.compiled.search(text):
            return 0
        return None
    if isinstance(node, Dupe):
        if row["is_dir"]:
            return None
        counts = ctx.dupe.get(node.mode)
        if not counts:
            return None
        if node.mode == "default":
            key = (row["name_lower"], row["size"], math.floor(row["mtime"]))
        elif node.mode == "name":
            key = row["name_lower"]
        else:
            key = row["size"]
        return 0 if counts.get(key, 0) > 1 else None
    if isinstance(node, Unique):
        if row["is_dir"]:
            return None
        counts = ctx.dupe.get(node.mode)
        if not counts:
            return None
        if node.mode == "default":
            key = (row["name_lower"], row["size"], math.floor(row["mtime"]))
        elif node.mode == "name":
            key = row["name_lower"]
        else:
            key = row["size"]
        count = counts.get(key)
        return 0 if count is not None and count <= 1 else None
    if isinstance(node, Empty):
        if row["is_dir"]:
            return 0 if not ctx.dir_has_children(row["path"]) else None
        return 0 if row["size"] == 0 else None
    if isinstance(node, Attrib):
        if node.require_dir is not None and bool(row["is_dir"]) != node.require_dir:
            return None
        if node.require_hidden is not None:
            if _path_is_hidden(row["path"]) != node.require_hidden:
                return None
        return 0
    if isinstance(node, InDirs):
        path = row["path"]
        for d in node.dirs:
            if d == "/":
                return 0
            if path.startswith(d) and len(path) > len(d) and path[len(d)] == "/":
                return 0
        return None
    if isinstance(node, Content):
        sets = ctx.content_sets
        if 0 <= node.index < len(sets) and row["path"] in sets[node.index]:
            return 0
        return None
    if isinstance(node, Never):
        return None
    return None


# MARK: - SQL 预筛（pushdown 必须返回必要条件）

def _pushdown(node, has_times=True, cs=False):
    if isinstance(node, And):
        parts, params = [], []
        for child in node.children:
            r = _pushdown(child, has_times, cs)
            if r is not None:
                parts.append("(" + r[0] + ")")
                params.extend(r[1])
        if not parts:
            return None
        return " AND ".join(parts), params
    if isinstance(node, Or):
        if not node.children:
            return "0", []
        parts, params = [], []
        for child in node.children:
            r = _pushdown(child, has_times, cs)
            if r is None:
                return None
            parts.append("(" + r[0] + ")")
            params.extend(r[1])
        return " OR ".join(parts), params
    if isinstance(node, Not):
        return None
    if isinstance(node, CaseSensitive):
        return _pushdown(node.child, has_times, True)
    if isinstance(node, NameContains):
        if cs:
            return "instr(name, ?) > 0", [node.text]
        return "name_lower LIKE ? ESCAPE '\\'", ["%" + like_escape(node.text) + "%"]
    if isinstance(node, NameExact):
        return ("name = ?" if cs else "name_lower = ?"), [node.text]
    if isinstance(node, NameGlob):
        if cs:
            return "name GLOB ?", [_sql_glob_pattern(node.pattern)]
        return "name_lower GLOB ?", [_sql_glob_pattern(node.pattern)]
    if isinstance(node, NameStartsWith):
        if cs:
            return "substr(name, 1, length(?)) = ?", [node.text, node.text]
        return "name_lower LIKE ? ESCAPE '\\'", [like_escape(node.text) + "%"]
    if isinstance(node, NameEndsWith):
        if cs:
            return "substr(name, length(name) - length(?) + 1) = ?", [node.text, node.text]
        return "name_lower LIKE ? ESCAPE '\\'", ["%" + like_escape(node.text)]
    if isinstance(node, Fuzzy):
        if cs:
            return "name GLOB ?", [glob_fuzzy(node.term)]
        return "name_lower GLOB ?", [glob_fuzzy(node.term)]
    if isinstance(node, PathContains):
        if cs:
            return "instr(path, ?) > 0", [node.text]
        if not node.text.isascii():
            return None
        return "path LIKE ? ESCAPE '\\'", ["%" + like_escape(node.text) + "%"]
    if isinstance(node, PathGlob):
        if cs:
            return "path GLOB ?", [_sql_glob_pattern(node.pattern)]
        if not node.pattern.isascii():
            return None
        return "lower(path) GLOB ?", [_sql_glob_pattern(node.pattern)]
    if isinstance(node, Ext):
        if not node.extensions:
            return "0", []
        marks = ",".join("?" for _ in node.extensions)
        return f"ext IN ({marks})", list(node.extensions)
    if isinstance(node, FilesOnly):
        return "is_dir=0", []
    if isinstance(node, DirsOnly):
        return "is_dir=1", []
    if isinstance(node, Size):
        conds, params = [], []
        if node.lo > 0:
            conds.append("size >= ?")
            params.append(node.lo)
        if node.hi is not None:
            conds.append("size < ?")
            params.append(node.hi)
        if not conds:
            return "1=1", []
        return " AND ".join(conds), params
    if isinstance(node, (DateMod, DateCreated, DateAccessed)):
        if isinstance(node, DateMod):
            col = "mtime"
        else:
            if not has_times:
                return None
            col = "btime" if isinstance(node, DateCreated) else "atime"
        conds, params = [], []
        if node.lo > -math.inf:
            conds.append(col + " >= ?")
            params.append(node.lo)
        if node.hi < math.inf:
            conds.append(col + " < ?")
            params.append(node.hi)
        if not conds:
            return "1=1", []
        return " AND ".join(conds), params
    if isinstance(node, InDirs):
        if not node.dirs:
            return None
        parts, params = [], []
        for d in node.dirs:
            parts.append("path GLOB ?")
            params.append(_path_glob_prefix(d))
        return "(" + " OR ".join(parts) + ")", params
    if isinstance(node, Empty):
        return "(is_dir=1 OR size=0)", []
    if isinstance(node, Attrib):
        if node.require_hidden is not None:
            return None
        if node.require_dir is not None:
            return "is_dir = ?", [1 if node.require_dir else 0]
        return "1=1", []
    if isinstance(node, RegexPattern):
        if cs:
            return None
        if node.on_path:
            return "path REGEXP ?", [node.pattern]
        return "name_lower REGEXP ?", [node.pattern]
    if isinstance(node, Content):
        return None
    if isinstance(node, Never):
        return "0", []
    return None


def _ranked_rows(rows, query: Query, ctx: _Ctx):
    home = _home_prefix()
    for row in rows:
        score = _eval_node(query.ast, row, ctx, True, False)
        if score is None:
            continue
        path = row["path"]
        yield (score, _path_tier(path, home), len(row["name"]), path, row)


def _fetch_by_paths(conn: sqlite3.Connection, paths: list[str], columns: str):
    rows = []
    chunk = 400
    for i in range(0, len(paths), chunk):
        part = paths[i:i + chunk]
        marks = ",".join("?" for _ in part)
        sql = f"SELECT {columns} FROM files WHERE path IN ({marks})"
        rows.extend(conn.execute(sql, part).fetchall())
    return rows


def _build_dupe_maps(conn: sqlite3.Connection, modes: list[str]) -> dict:
    maps: dict = {}
    if not modes:
        return maps
    if "default" in modes:
        maps["default"] = {}
    if "name" in modes:
        maps["name"] = {}
    if "size" in modes:
        maps["size"] = {}
    for name_lower, size, mtime in conn.execute(
        "SELECT name_lower,size,mtime FROM files WHERE is_dir=0"
    ):
        if "default" in maps:
            d = maps["default"]
            key = (name_lower, size, math.floor(mtime))
            d[key] = d.get(key, 0) + 1
        if "name" in maps:
            d = maps["name"]
            d[name_lower] = d.get(name_lower, 0) + 1
        if "size" in maps:
            d = maps["size"]
            d[size] = d.get(size, 0) + 1
    return maps


def _required_candidates(query: Query, content_sets: list[set[str]]):
    required = query.required_content_indices()
    if not required:
        return None
    sets = [content_sets[i] for i in required if 0 <= i < len(content_sets)]
    if not sets:
        return set()
    cand = set(sets[0])
    for s in sets[1:]:
        cand &= s
    return cand


def _row_to_result(row) -> dict:
    return {
        "path": row["path"],
        "name": row["name"],
        "is_dir": bool(row["is_dir"]),
        "size": row["size"],
        "mtime": row["mtime"],
    }


def _top_items(ranked: list, limit: int | None, offset: int = 0):
    offset = max(0, offset)
    if limit is None:
        return sorted(ranked)[offset:]
    if offset == 0:
        return heapq.nsmallest(limit, ranked)
    return heapq.nsmallest(limit + offset, ranked)[offset:]


def _search_with_index(conn: sqlite3.Connection, query: Query, limit: int | None,
                       content_sets: list[set[str]], ctx: _Ctx,
                       offset: int = 0) -> tuple[list, int]:
    columns = _row_columns(ctx.has_times)
    candidates = _required_candidates(query, content_sets)
    if candidates is not None:
        if not candidates:
            return [], 0
        if not query.has_name_filters or len(candidates) <= 50000:
            rows = _fetch_by_paths(conn, sorted(candidates), columns)
            ranked = list(_ranked_rows(rows, query, ctx))
            total = len(ranked)
            items = _top_items(ranked, limit, offset)
            return [it[4] for it in items], total

    sql = f"SELECT {columns} FROM files"
    params: list = []
    push = _pushdown(query.ast, ctx.has_times)
    if push is not None:
        where, params = push
        sql += " WHERE " + where
    cursor = conn.execute(sql, params)
    ranked = list(_ranked_rows(cursor, query, ctx))
    total = len(ranked)
    items = _top_items(ranked, limit, offset)
    return [it[4] for it in items], total


def search(text: str, limit: int | None = 200, db: str | None = None, deep: bool = False,
           roots: list[str] | None = None, with_index: bool = True,
           offset: int = 0) -> dict:
    started = time.perf_counter()
    query = parse_query(text)
    if limit is not None and limit <= 0:
        limit = 200
    offset = min(max(0, offset), 1_000_000)

    content_sets: list[set[str]] = []
    if query.has_content:
        content_roots = roots if roots else query.conjunctive_in_dirs()
        for group in query.content_groups:
            found = content.search_group(group, content_roots, deep=deep)
            content_sets.append({_normalize_path(p) for p in found})

    target = db_path(db)
    if not os.path.exists(target):
        raise IndexMissing(target)

    warnings = list(query.warnings)
    conn = connect(target)
    try:
        has_times = _has_times(conn)
        if query.needs_times() and not has_times:
            w = "索引版本过旧（缺少创建/访问时间），请运行 clingx index build 重建索引"
            if w not in warnings:
                warnings.append(w)
        dupe_maps = _build_dupe_maps(conn, query.dupe_modes())
        ctx = _Ctx(content_sets, dupe_maps, has_times, conn)
        rows, total = _search_with_index(conn, query, limit, content_sets, ctx, offset)
    finally:
        conn.close()

    results = [_row_to_result(r) for r in rows]
    elapsed = (time.perf_counter() - started) * 1000.0
    out = {
        "query": text,
        "count": len(results),
        "total": total,
        "elapsedMs": round(elapsed, 1),
        "results": results,
    }
    if warnings:
        out["warnings"] = warnings
    return out
