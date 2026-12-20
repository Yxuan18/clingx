# 隐私与数据说明

clingx 的设计目标是**完全本地、零外发**：不包含遥测、崩溃上报、自动更新检查或任何主动发起的网络连接。程序不会把文件名、路径、索引内容、日志或使用统计发送到任何服务器。

## 本机保存的数据

| 数据 | 位置 | 权限 |
|---|---|---|
| Rust 索引（路径、名称、大小、mtime/atime/btime、根目录列表） | `~/Library/Application Support/clingx/index.bin` | 文件 `0600`，默认数据目录 `0700` |
| Python 参考实现索引（SQLite） | `~/Library/Application Support/clingx/index.sqlite` | 文件 `0600`，默认数据目录 `0700` |
| 热键/筛选配置 | `~/.config/clingx/filters.json` | 由系统默认 umask 创建；不含令牌 |
| 诊断日志（本地） | `~/Library/Logs/clingx/helper.log`（超过 1 MiB 轮转到 `helper.log.1`） | 目录 `0700`，文件 `0600` |

索引只保存**元数据**（路径、名称、大小、时间、是否目录、根目录列表），不保存文件内容。索引文件在打开或重建时会把权限收紧到 `0600`，默认数据目录收紧到 `0700`；导入旧版本留下的 `0644` 索引也会在下次打开时修正。

诊断日志只记录生命周期事件、监听器/构建状态和错误摘要，不记录文件内容、查询词全文、令牌或剪贴板内容；不会上传。菜单栏「打开诊断日志」可直接查看，随时可删除。

## 完全磁盘访问权限

全盘搜索需要「系统设置 → 隐私与安全性 → 完全磁盘访问权限」授权 `clingx`。没有该权限时，受保护目录在重建索引时保留旧索引中的条目，但看不到新增或改动。可以只给需要的目录建立索引（`clingx index build --root DIR`），不要求全盘。

## 文件服务器

`clingx serve` 仅支持本机回环地址（`127.0.0.1` / `::1` / `localhost`），拒绝其他 `--host`；不会监听局域网或所有网卡。访问令牌通过 URL fragment 换成 `HttpOnly` Cookie，或由 API 客户端用 `X-Token` 请求头提交；不再接受查询参数令牌。下载和打包只允许索引中登记过的普通文件，并拒绝符号链接替换。`--no-token` 会关闭令牌，只应在本机临时调试时使用。

## 删除数据

```bash
# 删除索引（下次搜索/构建前会重新建立）
rm -f "$HOME/Library/Application Support/clingx/index.bin" \
      "$HOME/Library/Application Support/clingx/index.sqlite"

# 删除诊断日志
rm -rf "$HOME/Library/Logs/clingx"

# 删除配置（可选）
rm -f "$HOME/.config/clingx/filters.json"
```

`uninstall.sh` 只移除 `~/.local/bin` 下的命令链接，按设计保留索引、配置与日志，需要时按上面手动删除。
