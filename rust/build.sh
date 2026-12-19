#!/usr/bin/env bash
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(dirname "$HERE")"

if command -v cargo >/dev/null 2>&1; then
  CARGO=cargo
elif [[ -x "$HOME/.cargo/bin/cargo" ]]; then
  CARGO="$HOME/.cargo/bin/cargo"
else
  echo "未找到 cargo。请先安装 Rust 工具链：https://rustup.rs" >&2
  exit 1
fi

"$CARGO" build --release --manifest-path "$HERE/Cargo.toml"
mkdir -p "$ROOT/bin"
# 原子替换：helper 的持久 engine 可能正映射着旧 inode，直接 cp 截断会让 macOS
# 的代码签名校验 SIGKILL 之后从同一路径启动的新进程。
cp "$HERE/target/release/clingx" "$ROOT/bin/.clingx.new"
chmod +x "$ROOT/bin/.clingx.new"
mv -f "$ROOT/bin/.clingx.new" "$ROOT/bin/clingx"
echo "已构建：$ROOT/bin/clingx"
