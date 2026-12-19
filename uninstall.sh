#!/usr/bin/env bash
set -euo pipefail

LIBDIR="$HOME/.local/bin"

for name in clingx clingx-helper; do
  if [[ -L "$LIBDIR/$name" ]]; then
    rm -f "$LIBDIR/$name"
    echo "已移除链接：$LIBDIR/$name"
  fi
done

echo "索引、配置和缓存保留未动："
echo "  ~/Library/Application Support/clingx/index.bin   （Rust 核心索引）"
echo "  ~/Library/Application Support/clingx/index.sqlite（Python 参考实现索引，若存在）"
echo "  ~/.config/clingx/filters.json"
echo "如不再需要，可手动删除；正在运行的 clingx-helper 可执行 pkill clingx-helper 结束。"
