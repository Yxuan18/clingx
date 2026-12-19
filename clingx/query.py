"""查询解析：兼容 Windows Everything 的核心语法，并保留 clingx 扩展
（[内容]、in:、fuzzy: 等）。Rust 核心 rust/src/query.rs 与本文件语义保持一致。

Everything 兼容语法：
- 空格 = AND，`|` = OR，`!` = NOT，`<...>` = 分组，`"..."` = 字面短语
- 普通词 = 名称子串匹配（大小写不敏感）；含 `*` / `?` 时整名通配
- 词里含 `/` 或 `\\` = 匹配完整路径（子串；含通配符时整路径通配）
- 函数：ext: file: folder: type: size: dm:/datemodified: dc:/datecreated: da:/dateaccessed:
  regex: dupe:/sizedupe:/unique: case:/nocase: startwith: endwith: empty: attrib:
  path: wfn: content: in: fuzzy:
- 未支持的 Everything 函数（runcount: nopath: parent: 等）产生警告并永不匹配
"""

from __future__ import annotations

import datetime
import math
import os
import re
import time
from dataclasses import dataclass, field

DIR_ALIASES = {
    "downloads": "~/Downloads",
    "download": "~/Downloads",
    "desktop": "~/Desktop",
    "documents": "~/Documents",
    "docs": "~/Documents",
    "pictures": "~/Pictures",
    "music": "~/Music",
    "movies": "~/Movies",
    "home": "~",
    "applications": "/Applications",
    "apps": "/Applications",
    "library": "~/Library",
}


@dataclass
class ContentGroup:
    """一个方括号内容子句：alternatives 之间是 OR，单个 alternative 内的词是 AND。"""

    alternatives: list[list[str]] = field(default_factory=list)


@dataclass(frozen=True)
class And:
    children: tuple = ()


@dataclass(frozen=True)
class Or:
    children: tuple = ()


@dataclass(frozen=True)
class Not:
    child: object = None


@dataclass(frozen=True)
class NameContains:
    text: str


@dataclass(frozen=True)
class NameExact:
    text: str


@dataclass(frozen=True)
class NameGlob:
    pattern: str


@dataclass(frozen=True)
class Fuzzy:
    term: str


@dataclass(frozen=True)
class NameStartsWith:
    text: str


@dataclass(frozen=True)
class NameEndsWith:
    text: str


@dataclass(frozen=True)
class CaseSensitive:
    child: object = None


@dataclass(frozen=True)
class PathContains:
    text: str


@dataclass(frozen=True)
class PathGlob:
    pattern: str


@dataclass(frozen=True)
class Ext:
    extensions: tuple


@dataclass(frozen=True)
class FilesOnly:
    pass


@dataclass(frozen=True)
class DirsOnly:
    pass


@dataclass(frozen=True)
class Size:
    lo: int
    hi: int | None


@dataclass(frozen=True)
class DateMod:
    lo: float
    hi: float


@dataclass(frozen=True)
class DateCreated:
    lo: float
    hi: float


@dataclass(frozen=True)
class DateAccessed:
    lo: float
    hi: float


@dataclass(frozen=True)
class RegexPattern:
    pattern: str
    on_path: bool
    compiled: object = field(compare=False, hash=False, repr=False, default=None)


@dataclass(frozen=True)
class Dupe:
    mode: str = "default"


@dataclass(frozen=True)
class Unique:
    mode: str = "default"


@dataclass(frozen=True)
class Empty:
    pass


@dataclass(frozen=True)
class Attrib:
    require_dir: bool | None = None
    require_hidden: bool | None = None


@dataclass(frozen=True)
class InDirs:
    dirs: tuple


@dataclass(frozen=True)
class Content:
    index: int


@dataclass(frozen=True)
class Never:
    pass


def is_empty_and(node) -> bool:
    return isinstance(node, And) and len(node.children) == 0


def _has_name_filter_node(node) -> bool:
    if isinstance(node, And):
        return any(_has_name_filter_node(c) for c in node.children)
    if isinstance(node, Or):
        return any(_has_name_filter_node(c) for c in node.children)
    if isinstance(node, (Not, CaseSensitive)):
        return _has_name_filter_node(node.child)
    if isinstance(node, (Content, InDirs)):
        return False
    return True


def _collect_direct_in_dirs(node, out: list[list[str]]) -> None:
    if isinstance(node, And):
        for child in node.children:
            _collect_direct_in_dirs(child, out)
    elif isinstance(node, InDirs):
        out.append(list(node.dirs))


def _collect_required_content(node, out: list[int]) -> None:
    if isinstance(node, And):
        for child in node.children:
            _collect_required_content(child, out)
    elif isinstance(node, Content):
        out.append(node.index)


@dataclass
class Query:
    raw: str = ""
    ast: object = field(default_factory=lambda: And(()))
    content_groups: list[ContentGroup] = field(default_factory=list)
    warnings: list[str] = field(default_factory=list)

    @property
    def has_content(self) -> bool:
        return bool(self.content_groups)

    @property
    def has_name_filters(self) -> bool:
        return _has_name_filter_node(self.ast)

    def conjunctive_in_dirs(self) -> list[str] | None:
        lists: list[list[str]] = []
        _collect_direct_in_dirs(self.ast, lists)
        if not lists:
            return None
        out: list[str] = []
        for item in lists:
            for d in item:
                if d not in out:
                    out.append(d)
        return out

    def required_content_indices(self) -> list[int]:
        out: list[int] = []
        _collect_required_content(self.ast, out)
        return out

    def dupe_modes(self) -> list[str]:
        out: list[str] = []

        def walk(node) -> None:
            if isinstance(node, (And, Or)):
                for c in node.children:
                    walk(c)
            elif isinstance(node, (Not, CaseSensitive)):
                walk(node.child)
            elif isinstance(node, (Dupe, Unique)):
                if node.mode not in out:
                    out.append(node.mode)

        walk(self.ast)
        return out

    def needs_times(self) -> bool:
        def walk(node) -> bool:
            if isinstance(node, (And, Or)):
                return any(walk(c) for c in node.children)
            if isinstance(node, (Not, CaseSensitive)):
                return walk(node.child)
            return isinstance(node, (DateCreated, DateAccessed))

        return walk(self.ast)

    def single_in_dirs(self) -> list[str] | None:
        lists: list[list[str]] = []
        _collect_direct_in_dirs(self.ast, lists)
        if len(lists) == 1:
            return lists[0]
        return None


def unquote(token: str) -> str:
    if len(token) >= 2 and token[0] == '"' and token[-1] == '"':
        return token[1:-1]
    if len(token) >= 2 and token[0] == "'" and token[-1] == "'":
        return token[1:-1]
    return token


def _allows_angle(text: str, start: int) -> bool:
    n = len(text)
    k = start
    while True:
        name = []
        while k < n and len(name) < 12 and text[k].isascii() and text[k].isalnum():
            name.append(text[k])
            k += 1
        if k >= n or text[k] != ":":
            return False
        lower = "".join(name).lower()
        if lower in ("size", "dm", "datemodified", "dc", "datecreated", "da", "dateaccessed",
                     "regex", "path", "wfn", "startwith", "endwith"):
            return True
        if lower in ("case", "nocase"):
            k += 1
            continue
        return False


def tokenize(text: str):
    """返回 token 列表：("word", s) / ("quoted", s) / ("bracket", s) / "|" / "<" / ">" / "!"。"""
    toks = []
    i, n = 0, len(text)
    while i < n:
        ch = text[i]
        if ch.isspace():
            i += 1
            continue
        if ch in "|<>!":
            toks.append(ch)
            i += 1
            continue
        if ch == "[":
            j = i + 1
            in_quotes = False
            while j < n:
                if text[j] == '"':
                    in_quotes = not in_quotes
                elif text[j] == "]" and not in_quotes:
                    break
                j += 1
            toks.append(("bracket", text[i + 1:j]))
            i = j + 1 if j < n else n
            continue
        if ch == '"':
            j = i + 1
            buf = []
            while j < n and text[j] != '"':
                buf.append(text[j])
                j += 1
            toks.append(("quoted", "".join(buf)))
            i = j + 1 if j < n else n
            continue
        # 普通词；size:/dm:/datemodified: 参数允许以 < > 比较符开头，不当作分组符
        allow_angle = _allows_angle(text, i)
        buf = []
        in_quotes = False
        while i < n:
            c = text[i]
            if c == '"':
                in_quotes = not in_quotes
                buf.append(c)
                i += 1
                continue
            if not in_quotes:
                if c.isspace() or c == "|":
                    break
                if c in "<>":
                    if not allow_angle:
                        break
                    if c == ">":
                        nxt = text[i + 1] if i + 1 < n else None
                        if nxt is None or nxt.isspace() or nxt in "|<>":
                            break
            buf.append(c)
            i += 1
        if buf:
            toks.append(("word", "".join(buf)))
        else:
            i += 1
    return toks


def split_alternatives(inner: str) -> list[str]:
    parts, buf = [], []
    in_quotes = False
    for ch in inner:
        if ch == '"':
            in_quotes = not in_quotes
        if ch == "|" and not in_quotes:
            parts.append("".join(buf))
            buf = []
        else:
            buf.append(ch)
    parts.append("".join(buf))
    return parts


def parse_content_terms(text: str) -> list[str]:
    terms = []
    i, n = 0, len(text)
    while i < n:
        while i < n and text[i].isspace():
            i += 1
        if i >= n:
            break
        if text[i] == '"':
            j = i + 1
            buf = []
            while j < n and text[j] != '"':
                buf.append(text[j])
                j += 1
            if buf:
                terms.append("".join(buf))
            i = j + 1 if j < n else n
            continue
        buf = []
        while i < n and not text[i].isspace():
            buf.append(text[i])
            i += 1
        w = unquote("".join(buf))
        if w:
            terms.append(w)
    return terms


def expand_dir(value: str) -> str:
    value = value.strip()
    if len(value) >= 2 and value[0] == '"' and value[-1] == '"':
        value = value[1:-1]
    lowered = value.lower()
    if lowered in DIR_ALIASES:
        value = DIR_ALIASES[lowered]
    value = os.path.expanduser(value)
    if not os.path.isabs(value):
        value = os.path.abspath(value)
    return os.path.normpath(value)


# MARK: - 通配符与模糊匹配

def glob_match(pattern: str, text: str) -> bool:
    """Everything 风格通配符：* 任意串，? 单字符，整串锚定。"""
    pi = ti = 0
    star = None
    mark = 0
    np, nt = len(pattern), len(text)
    while ti < nt:
        if pi < np and (pattern[pi] == "?" or pattern[pi] == text[ti]):
            pi += 1
            ti += 1
        elif pi < np and pattern[pi] == "*":
            star = pi
            pi += 1
            mark = ti
        elif star is not None:
            pi = star + 1
            mark += 1
            ti = mark
        else:
            return False
    while pi < np and pattern[pi] == "*":
        pi += 1
    return pi == np


def glob_fuzzy(term: str) -> str:
    """SQLite GLOB 子序列模式：cling -> *c*l*i*n*g*（大小写由调用方先 lower）。"""
    parts = []
    for ch in term:
        if ch in "*?[":
            parts.append("[" + ch + "]")
        else:
            parts.append(ch)
    return "*" + "*".join(parts) + "*"


def like_escape(value: str) -> str:
    return value.replace("\\", "\\\\").replace("%", "\\%").replace("_", "\\_")


def fuzzy_subsequence(term: str, text: str) -> bool:
    """term 的字符按顺序出现在 text 中（允许间隔）。"""
    if not term:
        return True
    it = iter(text)
    return all(ch in it for ch in term)


# MARK: - size: / dm: 解析

def _parse_size_value(s: str) -> float | None:
    s = s.strip().lower()
    if not s:
        return None
    num = []
    unit = []
    for ch in s:
        if (ch.isdigit() or ch == ".") and not unit:
            num.append(ch)
        else:
            unit.append(ch)
    try:
        v = float("".join(num))
    except ValueError:
        return None
    mult = {
        "": 1.0,
        "b": 1.0,
        "kb": 1024.0,
        "k": 1024.0,
        "mb": 1048576.0,
        "m": 1048576.0,
        "gb": 1073741824.0,
        "g": 1073741824.0,
        "tb": 1099511627776.0,
        "t": 1099511627776.0,
    }.get("".join(unit).strip())
    if mult is None:
        return None
    return v * mult


def _size_to_bytes(v: float) -> int:
    if math.isnan(v) or v <= 0:
        return 0
    if v >= 2 ** 64:
        return 2 ** 64 - 1
    return int(math.floor(v))


def parse_size(arg: str) -> Size | None:
    s = arg.strip().lower()
    if not s:
        return None
    if ".." in s:
        pos = s.find("..")
        a = _parse_size_value(s[:pos])
        b = _parse_size_value(s[pos + 2:])
        if a is None or b is None:
            return None
        lo = _size_to_bytes(a)
        hi_b = _size_to_bytes(b)
        hi = None if hi_b == 2 ** 64 - 1 else hi_b + 1
        return Size(lo=lo, hi=hi)
    if s.startswith(">="):
        op, rest = ">=", s[2:]
    elif s.startswith("<="):
        op, rest = "<=", s[2:]
    elif s.startswith(">"):
        op, rest = ">", s[1:]
    elif s.startswith("<"):
        op, rest = "<", s[1:]
    elif s.startswith("="):
        op, rest = "=", s[1:]
    else:
        op, rest = "", s
    vv = _parse_size_value(rest)
    if vv is None:
        return None
    v = _size_to_bytes(vv)
    umax = 2 ** 64 - 1
    if op in ("", "="):
        lo, hi = v, min(v + 1, umax)
    elif op == ">=":
        lo, hi = v, None
    elif op == ">":
        lo, hi = min(v + 1, umax), None
    elif op == "<":
        lo, hi = 0, v
    elif op == "<=":
        lo, hi = 0, min(v + 1, umax)
    else:
        return None
    return Size(lo=lo, hi=hi)


def _make_ts(y: int, mon0: int, day: int, hour: int = 0, minute: int = 0, sec: int = 0) -> float:
    total = y * 12 + mon0
    y2, m0 = divmod(total, 12)
    base = datetime.datetime(y2, m0 + 1, 1, hour, minute, sec)
    return (base + datetime.timedelta(days=day - 1)).timestamp()


def _local_parts(ts: float) -> tuple[int, int, int, int]:
    dt = datetime.datetime.fromtimestamp(ts)
    wday = (dt.weekday() + 1) % 7  # 0 = Sunday
    return (dt.year, dt.month - 1, dt.day, wday)


def _day_range(y: int, mon0: int, day: int):
    try:
        start = _make_ts(y, mon0, day)
    except (ValueError, OverflowError, OSError):
        return None
    yy, mm, dd, _ = _local_parts(start)
    if (yy, mm, dd) != (y, mon0, day):
        return None
    try:
        end = _make_ts(y, mon0, day + 1)
    except (ValueError, OverflowError, OSError):
        return None
    if end <= start:
        return None
    return (start, end)


def _parse_date_spec(spec: str, now: float):
    y, mon, day, wday = _local_parts(now)
    try:
        if spec == "today":
            return (_make_ts(y, mon, day), _make_ts(y, mon, day + 1))
        if spec == "yesterday":
            return (_make_ts(y, mon, day - 1), _make_ts(y, mon, day))
        if spec == "thisweek":
            since_mon = (wday + 6) % 7
            return (_make_ts(y, mon, day - since_mon), _make_ts(y, mon, day - since_mon + 7))
        if spec == "lastweek":
            since_mon = (wday + 6) % 7
            return (_make_ts(y, mon, day - since_mon - 7), _make_ts(y, mon, day - since_mon))
        if spec == "thismonth":
            return (_make_ts(y, mon, 1), _make_ts(y, mon + 1, 1))
        if spec == "lastmonth":
            return (_make_ts(y, mon - 1, 1), _make_ts(y, mon, 1))
        if spec == "thisyear":
            return (_make_ts(y, 0, 1), _make_ts(y + 1, 0, 1))
        if spec == "lastyear":
            return (_make_ts(y - 1, 0, 1), _make_ts(y, 0, 1))
    except (ValueError, OverflowError, OSError):
        return None
    parts = spec.replace("/", "-").replace(".", "-").split("-")
    if len(parts) == 1:
        try:
            yy = int(parts[0])
        except ValueError:
            return None
        if yy < 1900 or yy > 9999:
            return None
        try:
            return (_make_ts(yy, 0, 1), _make_ts(yy + 1, 0, 1))
        except (ValueError, OverflowError, OSError):
            return None
    if len(parts) == 2:
        try:
            yy, mm = int(parts[0]), int(parts[1])
        except ValueError:
            return None
        if yy < 1900 or yy > 9999 or mm < 1 or mm > 12:
            return None
        try:
            return (_make_ts(yy, mm - 1, 1), _make_ts(yy, mm, 1))
        except (ValueError, OverflowError, OSError):
            return None
    if len(parts) == 3:
        try:
            yy, mm, dd = int(parts[0]), int(parts[1]), int(parts[2])
        except ValueError:
            return None
        if yy < 1900 or yy > 9999 or mm < 1 or mm > 12 or dd < 1 or dd > 31:
            return None
        return _day_range(yy, mm - 1, dd)
    return None


def parse_date(arg: str) -> DateMod | None:
    s = arg.strip().lower()
    if not s:
        return None
    if s.startswith(">="):
        op, rest = ">=", s[2:]
    elif s.startswith("<="):
        op, rest = "<=", s[2:]
    elif s.startswith(">"):
        op, rest = ">", s[1:]
    elif s.startswith("<"):
        op, rest = "<", s[1:]
    elif s.startswith("="):
        op, rest = "=", s[1:]
    else:
        op, rest = "", s
    span = _parse_date_spec(rest.strip(), time.time())
    if span is None:
        return None
    start, end = span
    inf = math.inf
    if op in ("", "="):
        lo, hi = start, end
    elif op == ">":
        lo, hi = end, inf
    elif op == ">=":
        lo, hi = start, inf
    elif op == "<":
        lo, hi = -inf, start
    elif op == "<=":
        lo, hi = -inf, end
    else:
        return None
    return DateMod(lo=lo, hi=hi)


# MARK: - 词项与函数解析

def add_extensions(value: str) -> list[str]:
    out: list[str] = []
    value = unquote(value)
    for part in value.replace(",", ";").split(";"):
        p = part.strip().lstrip(".").lower()
        if p and p not in out:
            out.append(p)
    return out


def _normalize_path_term(text: str) -> str:
    return text.replace("\\", "/").lower()


def _has_wildcard(s: str) -> bool:
    return "*" in s or "?" in s


def _path_glob_pattern(norm: str) -> str:
    if norm.startswith("/") or norm.startswith("*") or norm.startswith("?"):
        return norm
    return "*" + norm


def _apply_case(node, case_sensitive: bool):
    if case_sensitive and not is_empty_and(node):
        return CaseSensitive(child=node)
    return node


def _classify_term(raw_in: str, allow_wildcards: bool, case_sensitive: bool = False):
    raw = unquote(raw_in)
    if not raw:
        return And(())
    if "/" in raw or "\\" in raw:
        norm = raw.replace("\\", "/") if case_sensitive else _normalize_path_term(raw)
        if allow_wildcards and _has_wildcard(norm):
            node = PathGlob(pattern=_path_glob_pattern(norm))
        else:
            node = PathContains(text=norm)
    elif allow_wildcards and _has_wildcard(raw):
        node = NameGlob(pattern=raw if case_sensitive else raw.lower())
    else:
        node = NameContains(text=raw if case_sensitive else raw.lower())
    return _apply_case(node, case_sensitive)


def _arg_is_quoted(arg: str) -> bool:
    a = arg.strip()
    return len(a) >= 2 and a[0] == '"' and a[-1] == '"'


def _arg_term(arg: str, case_sensitive: bool = False):
    return _classify_term(arg, not _arg_is_quoted(arg), case_sensitive)


UNSUPPORTED_FUNCS = {
    "runcount", "nopath", "parent", "child", "depth", "len",
}
KNOWN_FUNCS = {
    "ext", "file", "files", "folder", "folders", "type", "size",
    "dm", "datemodified", "dc", "datecreated", "da", "dateaccessed",
    "regex", "dupe", "sizedupe", "path", "wfn", "content", "in", "fuzzy",
    "case", "nocase", "unique", "distinct", "empty", "attrib",
    "startwith", "endwith",
} | UNSUPPORTED_FUNCS


def _parse_attrib(arg: str):
    require_dir = None
    require_hidden = None
    neg = False
    saw = False
    for ch in arg.strip().lower():
        if ch in " ,;":
            neg = False
        elif ch in "!-":
            neg = not neg
        elif ch == "d":
            require_dir = not neg
            saw = True
            neg = False
        elif ch == "h":
            require_hidden = not neg
            saw = True
            neg = False
        else:
            return None
    return (require_dir, require_hidden) if saw else None


class _Parser:
    def __init__(self, toks, query: Query):
        self.toks = toks
        self.pos = 0
        self.query = query
        self.case_sensitive = False

    def peek(self):
        return self.toks[self.pos] if self.pos < len(self.toks) else None

    def next(self):
        if self.pos >= len(self.toks):
            return None
        t = self.toks[self.pos]
        self.pos += 1
        return t

    def warn(self, msg: str) -> None:
        if msg not in self.query.warnings:
            self.query.warnings.append(msg)

    def parse_or(self):
        branches = []
        while True:
            b = self.parse_and()
            if not is_empty_and(b):
                branches.append(b)
            if self.peek() == "|":
                self.pos += 1
                continue
            break
        if not branches:
            return And(())
        if len(branches) == 1:
            return branches[0]
        return Or(tuple(branches))

    def parse_and(self):
        items = []
        while True:
            t = self.peek()
            if t is None or t == "|" or t == ">":
                break
            if t == "!":
                node = self.parse_unary()
                if not is_empty_and(node):
                    items.append(node)
            else:
                node = self.parse_primary()
                if not is_empty_and(node):
                    items.append(node)
        if not items:
            return And(())
        if len(items) == 1:
            return items[0]
        return And(tuple(items))

    def parse_unary(self):
        if self.peek() == "!":
            self.pos += 1
            return Not(self.parse_unary())
        return self.parse_primary()

    def parse_primary(self):
        t = self.next()
        if t is None:
            return And(())
        if isinstance(t, tuple):
            kind, value = t
            if kind == "quoted":
                return _classify_term(value, False, self.case_sensitive)
            if kind == "word":
                return self.word_node(value)
            if kind == "bracket":
                return self.bracket_node(value)
        if t == "<":
            node = self.parse_or()
            if self.peek() == ">":
                self.pos += 1
            return node
        if t == "!":
            return Not(self.parse_unary())
        return And(())

    def bracket_node(self, inner: str):
        inner = inner.strip()
        if not inner:
            return And(())
        if inner.startswith("!"):
            neg = True
            body = inner[1:].strip()
        else:
            neg = False
            body = inner
        if neg:
            alts = [[t] for t in parse_content_terms(body)]
        else:
            alts = []
            for part in split_alternatives(body):
                terms = parse_content_terms(part.strip())
                if terms:
                    alts.append(terms)
        if not alts:
            return And(())
        idx = len(self.query.content_groups)
        self.query.content_groups.append(ContentGroup(alternatives=alts))
        node = Content(index=idx)
        return Not(node) if neg else node

    def word_node(self, w: str):
        if w.startswith("'"):
            rest = w[1:]
            if not rest:
                return And(())
            term = rest if self.case_sensitive else rest.lower()
            return _apply_case(NameContains(text=term), self.case_sensitive)
        colon = w.find(":")
        if colon <= 0:
            return _classify_term(w, True, self.case_sensitive)
        prefix = w[:colon].lower()
        if prefix not in KNOWN_FUNCS:
            return _classify_term(w, True, self.case_sensitive)
        arg = w[colon + 1:]
        if prefix in ("case", "nocase"):
            cs = prefix == "case"
            self.case_sensitive = cs
            if not arg:
                return And(())
            sub_colon = arg.find(":")
            if sub_colon > 0 and arg[:sub_colon].lower() in KNOWN_FUNCS:
                return self.word_node(arg)
            return _classify_term(arg, True, cs)
        if prefix in ("startwith", "endwith"):
            a = unquote(arg)
            if not a:
                return And(())
            text = a if self.case_sensitive else a.lower()
            node = NameStartsWith(text=text) if prefix == "startwith" else NameEndsWith(text=text)
            return _apply_case(node, self.case_sensitive)
        if prefix == "in":
            dirs = []
            for part in unquote(arg).split(","):
                if part.strip():
                    dirs.append(expand_dir(part))
            return InDirs(dirs=tuple(dirs)) if dirs else And(())
        if prefix == "ext":
            exts = add_extensions(arg)
            return Ext(extensions=tuple(exts)) if exts else And(())
        if prefix == "content":
            term = unquote(arg).lower()
            if not term:
                return And(())
            idx = len(self.query.content_groups)
            self.query.content_groups.append(ContentGroup(alternatives=[[term]]))
            return Content(index=idx)
        if prefix in ("folder", "folders"):
            items = [DirsOnly()]
            if arg:
                n = _arg_term(arg, self.case_sensitive)
                if not is_empty_and(n):
                    items.append(n)
            return And(tuple(items))
        if prefix in ("file", "files"):
            items = [FilesOnly()]
            if arg:
                n = _arg_term(arg, self.case_sensitive)
                if not is_empty_and(n):
                    items.append(n)
            return And(tuple(items))
        if prefix == "type":
            val = unquote(arg).lower()
            if val in ("file", "files"):
                return FilesOnly()
            if val in ("folder", "folders"):
                return DirsOnly()
            self.warn(f"不支持的 type: {arg}（仅支持 file / folder）")
            return Never()
        if prefix == "path":
            a = unquote(arg)
            if not a:
                return And(())
            norm = a.replace("\\", "/") if self.case_sensitive else _normalize_path_term(a)
            node = (PathGlob(pattern=_path_glob_pattern(norm))
                    if _has_wildcard(norm) else PathContains(text=norm))
            return _apply_case(node, self.case_sensitive)
        if prefix == "wfn":
            a = unquote(arg) if self.case_sensitive else unquote(arg).lower()
            if not a:
                return And(())
            node = NameGlob(pattern=a) if _has_wildcard(a) else NameExact(text=a)
            return _apply_case(node, self.case_sensitive)
        if prefix == "fuzzy":
            a = unquote(arg) if self.case_sensitive else unquote(arg).lower()
            if not a:
                return And(())
            return _apply_case(Fuzzy(term=a), self.case_sensitive)
        if prefix == "size":
            r = parse_size(unquote(arg))
            if r is None:
                self.warn(f"无法解析 size: {arg}")
                return Never()
            return r
        if prefix in ("dm", "datemodified"):
            r = parse_date(unquote(arg))
            if r is None:
                self.warn(f"无法解析日期函数 {prefix}: {arg}")
                return Never()
            return r
        if prefix in ("dc", "datecreated", "da", "dateaccessed"):
            r = parse_date(unquote(arg))
            if r is None:
                self.warn(f"无法解析日期函数 {prefix}: {arg}")
                return Never()
            if prefix in ("dc", "datecreated"):
                return DateCreated(lo=r.lo, hi=r.hi)
            return DateAccessed(lo=r.lo, hi=r.hi)
        if prefix == "regex":
            pat = unquote(arg)
            if not pat:
                return And(())
            try:
                compiled = re.compile(pat, 0 if self.case_sensitive else re.IGNORECASE)
            except re.error:
                self.warn(f"无法解析 regex: {pat}")
                return Never()
            return _apply_case(
                RegexPattern(pattern=pat, on_path="/" in pat, compiled=compiled),
                self.case_sensitive,
            )
        if prefix == "dupe":
            a = unquote(arg).strip().lower()
            if a == "":
                return Dupe(mode="default")
            if a == "name":
                return Dupe(mode="name")
            if a == "size":
                return Dupe(mode="size")
            self.warn(f"不支持的 dupe: 参数 {a}（支持 name / size）")
            return Never()
        if prefix in ("unique", "distinct"):
            a = unquote(arg).strip().lower()
            if a == "":
                return Unique(mode="default")
            if a == "name":
                return Unique(mode="name")
            if a == "size":
                return Unique(mode="size")
            self.warn(f"不支持的 {prefix}: 参数 {a}（支持 name / size）")
            return Never()
        if prefix == "empty":
            return Empty()
        if prefix == "attrib":
            parsed = _parse_attrib(arg)
            if parsed is None:
                self.warn(f"不支持的 attrib: {arg}（支持 d / h，可用 ! 取反）")
                return Never()
            return Attrib(require_dir=parsed[0], require_hidden=parsed[1])
        if prefix == "sizedupe":
            return Dupe(mode="size")
        self.warn(f"不支持函数 {prefix}:")
        return Never()


def parse_query(text: str) -> Query:
    toks = tokenize(text)
    query = Query(raw=text)
    if not toks:
        return query
    p = _Parser(toks, query)
    ast = p.parse_or()
    while p.pos < len(p.toks):
        if p.toks[p.pos] == ">":
            p.pos += 1
            continue
        extra = p.parse_or()
        if not is_empty_and(extra):
            if isinstance(ast, And):
                ast = And(ast.children + (extra,))
            else:
                ast = And((ast, extra))
    query.ast = ast
    return query
