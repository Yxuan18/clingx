#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
LIBDIR="$HOME/.local/bin"
CONFDIR="$HOME/.config/clingx"

# 1) 优先编译 Rust 核心（单二进制，零运行时依赖）
CARGO=""
if command -v cargo >/dev/null 2>&1; then
  CARGO=cargo
elif [[ -x "$HOME/.cargo/bin/cargo" ]]; then
  CARGO="$HOME/.cargo/bin/cargo"
fi

if [[ -n "$CARGO" ]]; then
  echo "正在编译 Rust 核心…"
  "$ROOT/rust/build.sh"
  CLI_TARGET="$ROOT/bin/clingx"
elif [[ -x "$ROOT/bin/clingx" ]]; then
  echo "使用已构建的 Rust 二进制：$ROOT/bin/clingx"
  CLI_TARGET="$ROOT/bin/clingx"
else
  echo "未找到 cargo（Rust 工具链），回退到 Python 参考实现。"
  echo "  安装 Rust：curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"
  chmod +x "$ROOT/bin/clingx-py"
  CLI_TARGET="$ROOT/bin/clingx-py"
fi

# 2) 编译热键助手（Swift）
if [[ ! -x "$ROOT/bin/ClingXHelper" || "$ROOT/helper/main.swift" -nt "$ROOT/bin/ClingXHelper" ]]; then
  echo "正在编译热键助手…"
  "$ROOT/helper/build.sh"
fi

mkdir -p "$LIBDIR"
ln -sfn "$CLI_TARGET" "$LIBDIR/clingx"
ln -sfn "$ROOT/bin/ClingXHelper" "$LIBDIR/clingx-helper"
echo "已链接：$LIBDIR/clingx → $CLI_TARGET"
echo "已链接：$LIBDIR/clingx-helper → $ROOT/bin/ClingXHelper"

mkdir -p "$CONFDIR"
if [[ ! -f "$CONFDIR/filters.json" ]]; then
  cp "$ROOT/examples/filters.json" "$CONFDIR/filters.json"
  echo "已创建筛选配置：$CONFDIR/filters.json"
else
  echo "保留已有筛选配置：$CONFDIR/filters.json"
fi

echo
echo "接下来："
echo "  1. 确保 $LIBDIR 在 PATH 里（例如写入 ~/.zshrc）"
echo "  2. 建立全盘索引：clingx index build"
echo "  3. 启动文件服务器：clingx serve"
echo "  4. 启动热键助手：clingx-helper &"
echo
echo "提示：索引要覆盖受保护目录时，请给终端（或运行 clingx 的程序）授予“完全磁盘访问权限”。"
