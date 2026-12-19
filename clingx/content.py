"""内容搜索：[text] 子句。

- 默认走 Spotlight（mdfind），快，覆盖已索引的文稿。
- --deep 走 ripgrep，逐字节搜索，覆盖 Spotlight 未索引的位置；坏处是慢。
两者都不修改 Cling 本体。
"""

from __future__ import annotations

import os
import shlex
import shutil
import subprocess

from .query import ContentGroup


def _quote_find_string(value: str) -> str:
    return value.replace("\\", "\\\\").replace('"', '\\"')


def _md_term(term: str) -> str:
    return f'(kMDItemTextContent == "*{_quote_find_string(term)}*"cd)'


def group_expression(group: ContentGroup) -> str:
    """单个内容分组（alternatives OR，组内词 AND）对应的 Spotlight 表达式。"""
    alts = []
    for terms in group.alternatives:
        alts.append("(" + " && ".join(_md_term(t) for t in terms) + ")")
    return "(" + " || ".join(alts) + ")"


def _mdfind_cmd() -> str | None:
    return shutil.which("mdfind") or ("/usr/bin/mdfind" if os.path.exists("/usr/bin/mdfind") else None)


def spotlight_group(group: ContentGroup, roots: list[str] | None = None) -> set[str]:
    """返回 Spotlight 认为该分组匹配的路径集合。没有 mdfind 时返回空集合。"""
    exe = _mdfind_cmd()
    if not exe:
        return set()
    expr = group_expression(group)
    if not expr:
        return set()
    cmd = [exe, "-0"]
    for root in roots or []:
        cmd += ["-onlyin", root]
    cmd.append(expr)
    try:
        proc = subprocess.run(cmd, capture_output=True, timeout=120)
    except (OSError, subprocess.TimeoutExpired):
        return set()
    if proc.returncode != 0:
        return set()
    out = proc.stdout.decode("utf-8", "surrogateescape")
    return {p for p in out.split("\0") if p}


def _rg_cmd() -> str | None:
    return shutil.which("rg") or ("/opt/homebrew/bin/rg" if os.path.exists("/opt/homebrew/bin/rg") else None)


def _env_nonempty(name: str) -> str | None:
    value = os.environ.get(name, "").strip()
    return value or None


def _split_env_list(value: str) -> list[str]:
    if "\x1e" in value:
        parts = value.split("\x1e")
    elif "\n" in value:
        parts = value.split("\n")
    else:
        parts = value.split(":")
    return [os.path.normpath(os.path.expanduser(p.strip())) for p in parts if p.strip()]


def _split_env_args(value: str) -> list[str]:
    if not value:
        return []
    if "\x1e" in value:
        return [p for p in value.split("\x1e") if p]
    if "\n" in value:
        return [p for p in value.splitlines() if p]
    return shlex.split(value)


def _rg_files(term: str, roots: list[str], rg: str) -> set[str]:
    cmd = [rg, "-l", "-0", "-i", "-F", "--hidden", "--no-ignore", "--no-messages"]
    max_size = _env_nonempty("CLINGX_DEEP_MAX_SIZE") or "64M"
    if max_size.lower() not in ("0", "off", "none", "unlimited"):
        cmd += ["--max-filesize", max_size]
    cmd += _split_env_args(os.environ.get("CLINGX_RG_ARGS", ""))
    cmd += ["-e", term, "--"]
    if roots:
        cmd += roots
    else:
        env_roots = _split_env_list(os.environ.get("CLINGX_DEEP_ROOTS", ""))
        if env_roots:
            cmd += env_roots
        else:
            cmd.append(os.path.expanduser("~"))
    try:
        proc = subprocess.run(cmd, capture_output=True, timeout=600)
    except (OSError, subprocess.TimeoutExpired):
        return set()
    out = proc.stdout.decode("utf-8", "surrogateescape")
    result = set()
    for item in out.split("\0"):
        if item:
            result.add(os.path.normpath(item))
    return result


def deep_group(group: ContentGroup, roots: list[str] | None = None) -> set[str]:
    """ripgrep 内容搜索：组内词 AND，alternatives 之间 OR。"""
    rg = _rg_cmd()
    if not rg:
        return set()
    root_list = roots or []
    cache: dict[str, set[str]] = {}

    def files_for(term: str) -> set[str]:
        key = term.lower()
        if key not in cache:
            cache[key] = _rg_files(key, root_list, rg)
        return cache[key]

    group_set: set[str] = set()
    for terms in group.alternatives:
        alt_set: set[str] | None = None
        for term in terms:
            hit = files_for(term)
            alt_set = hit if alt_set is None else (alt_set & hit)
            if not alt_set:
                break
        if alt_set:
            group_set |= alt_set
    return group_set


def search_group(group: ContentGroup, roots: list[str] | None = None, deep: bool = False) -> set[str]:
    if deep:
        return deep_group(group, roots)
    return spotlight_group(group, roots)
