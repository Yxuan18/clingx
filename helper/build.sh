#!/usr/bin/env bash
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(dirname "$HERE")"
mkdir -p "$ROOT/bin"
# 同样原子替换，避免覆盖正在运行的 helper 可执行文件。
swiftc -O "$HERE/main.swift" -o "$ROOT/bin/.ClingXHelper.new"
chmod +x "$ROOT/bin/.ClingXHelper.new"
mv -f "$ROOT/bin/.ClingXHelper.new" "$ROOT/bin/ClingXHelper"
echo "已编译：$ROOT/bin/ClingXHelper"
