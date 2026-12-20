"""clingx 命令行入口。"""

from __future__ import annotations

import argparse
import json
import os
import sys

from . import __version__
from . import content as content_mod
from . import index as index_mod
from . import server as server_mod
from .search import IndexMissing, search


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="clingx",
        description="Cling 的伴随扩展：全盘索引搜索、[内容] 搜索、文件服务器、快捷筛选热键。",
    )
    parser.add_argument("--version", action="version", version=f"clingx {__version__}")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_search = sub.add_parser("search", help="搜索文件")
    p_search.add_argument("query", nargs="+", help="查询，例如 'report .pdf' 或 '[预算] in:downloads'")
    p_search.add_argument("-n", "--limit", type=int, default=200, help="最多返回条数（默认 200）")
    p_search.add_argument("--all", action="store_true", help="不截断，返回全部匹配项")
    p_search.add_argument("--offset", type=int, default=0, help="跳过前 N 条（分页）")
    p_search.add_argument("--json", action="store_true", help="输出 JSON")
    p_search.add_argument("--deep", action="store_true", help="[内容] 用 ripgrep 全盘搜索（较慢）")
    _add_content_options(p_search)
    p_search.add_argument("--db", help="索引数据库路径")

    p_index = sub.add_parser("index", help="建立或查看文件名索引")
    p_index.add_argument("action", choices=["build", "stats", "verify"])
    p_index.add_argument("--db", help="索引数据库路径")
    p_index.add_argument("--root", action="append", default=[], help="只索引指定目录（可重复，仅 build）")
    p_index.add_argument("--json", action="store_true", help="stats/verify 输出 JSON")

    p_serve = sub.add_parser("serve", help="启动本地文件服务器（网页搜索/下载/打包）")
    p_serve.add_argument("--host", default="127.0.0.1", help="监听地址（仅支持本机回环地址：127.0.0.1 / ::1 / localhost）")
    p_serve.add_argument("--port", type=int, default=8765, help="监听端口（默认 8765）")
    p_serve.add_argument("--token", help="访问令牌（默认随机生成）")
    p_serve.add_argument("--no-token", action="store_true", help="关闭访问令牌（不安全）")
    p_serve.add_argument("--db", help="索引数据库路径")
    p_serve.add_argument("--deep", action="store_true", help="[内容] 用 ripgrep 搜索")
    _add_content_options(p_serve)

    sub.add_parser("version", help="显示版本")
    return parser


def _add_content_options(p) -> None:
    p.add_argument("--content-root", action="append", default=None,
                   help="--deep 默认搜索根目录（可重复；默认只搜个人目录）")
    p.add_argument("--max-size", default=None,
                   help="--deep 单文件大小上限，如 64M；0 表示不限")
    p.add_argument("--rg-arg", action="append", default=None,
                   help="额外传给 ripgrep 的参数（可重复）")


def _apply_content_options(args) -> None:
    if getattr(args, "content_root", None):
        os.environ["CLINGX_DEEP_ROOTS"] = "\x1e".join(args.content_root)
    if getattr(args, "max_size", None) is not None:
        os.environ["CLINGX_DEEP_MAX_SIZE"] = args.max_size
    if getattr(args, "rg_arg", None):
        os.environ["CLINGX_RG_ARGS"] = "\x1e".join(args.rg_arg)


def _cmd_search(args) -> int:
    query_text = " ".join(args.query)
    _apply_content_options(args)
    deep = args.deep or bool(args.content_root or args.max_size is not None or args.rg_arg)
    if deep and content_mod._rg_cmd() is None:
        print("提示：未找到 ripgrep（rg），--deep 内容搜索不会返回结果。可运行 brew install ripgrep 安装。",
              file=sys.stderr)
    try:
        result = search(query_text, limit=None if args.all else args.limit, db=args.db,
                        deep=deep, offset=min(max(0, args.offset), 1_000_000))
    except IndexMissing as exc:
        print(f"索引不存在：{exc}", file=sys.stderr)
        print("请先运行：clingx index build", file=sys.stderr)
        return 2
    for w in result.get("warnings", []):
        print(f"提示：{w}", file=sys.stderr)
    if args.json:
        print(json.dumps(result, ensure_ascii=False))
    else:
        for item in result["results"]:
            print(item["path"])
    return 0


def _cmd_index(args) -> int:
    argv = [args.action]
    if args.db:
        argv += ["--db", args.db]
    if args.action == "build":
        for root in args.root:
            argv += ["--root", root]
    if args.json and args.action in ("stats", "verify"):
        argv.append("--json")
    return index_mod.main(argv)


def _cmd_serve(args) -> int:
    _apply_content_options(args)
    deep = args.deep or bool(args.content_root or args.max_size is not None or args.rg_arg)
    return server_mod.serve(host=args.host, port=args.port, db=args.db,
                            token=args.token, no_token=args.no_token, deep=deep)


def _normalize_rg_args(argv: list[str]) -> list[str]:
    """让 `--rg-arg --glob` 也能被 argparse 接受（--glob 以 - 开头）。"""
    out: list[str] = []
    i = 0
    while i < len(argv):
        if argv[i] == "--rg-arg" and i + 1 < len(argv):
            out.append("--rg-arg=" + argv[i + 1])
            i += 2
        else:
            out.append(argv[i])
            i += 1
    return out


def main(argv=None) -> int:
    parser = _build_parser()
    if argv is None:
        argv = sys.argv[1:]
    args = parser.parse_args(_normalize_rg_args(list(argv)))
    if args.cmd == "search":
        return _cmd_search(args)
    if args.cmd == "index":
        return _cmd_index(args)
    if args.cmd == "serve":
        return _cmd_serve(args)
    if args.cmd == "version":
        print(f"clingx {__version__}")
        return 0
    parser.print_help()
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
