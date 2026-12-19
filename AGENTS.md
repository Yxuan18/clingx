# clingx 项目指南

**本文件是仓库内项目规则与说明的唯一落点。** 新增或修改规则写入 `AGENTS.md`；`CLAUDE.md` 只保留 `@AGENTS.md` 导入，不直接写规则。

## 项目定位

clingx 是 macOS 文件搜索工具 Cling 的独立、MIT 许可伴随工具：

- 不修改 `/Applications/Cling.app` 或 `cling-web.js`
- 不绕过、不破解、不伪造 Cling 的 Pro 授权
- 与 Low Tech Guys 无关，不使用其名称做背书
- 目标是覆盖四项相近能力：全盘索引搜索、`[内容]` 搜索、文件服务器、快捷筛选热键

核心（索引、搜索、内容、服务器、CLI、持久引擎）是 Rust 单二进制，唯一 crate 依赖是 `regex`；菜单栏助手是 Swift（AppKit + Carbon 全局热键）；`clingx/` 下的 Python 实现是语义基准（oracle）与无 cargo 时的回退。

## 目录

- `rust/src/`：Rust 主实现
  - `query.rs` AST 与 Everything 风格语法
  - `index.rs` 索引 v1/v2 构建、mmap 读取、统计
  - `search.rs` 过滤、评分、Top-K / All 收集、去重表缓存、并行扫描
  - `content.rs` Spotlight / ripgrep 内容过滤
  - `server.rs` 文件服务器；`zip.rs` STORED zip；`json.rs` JSON 转义与时间
  - `engine.rs` 持久搜索进程（stdin/stdout JSON lines）
  - `cli.rs` 命令行入口
- `helper/main.swift`：菜单栏热键助手（`ClingxEngineClient`、搜索面板、零文字 HUD、右键菜单）
- `clingx/`：Python 参考实现；`tests/`：unittest 单元测试与 Rust/Python 对拍
- `bin/`：构建产物目录；`bin/clingx` 与 `bin/ClingXHelper` 是 gitignore 的产物，`bin/clingx-py` 是启动脚本
- `install.sh` / `uninstall.sh`：安装与卸载（链接到 `~/.local/bin`，配置在 `~/.config/clingx`）

## 构建与测试

要求 macOS 14+、Rust 工具链（`~/.cargo/bin/cargo`）、`swiftc`；`--deep` 内容搜索需要 `rg`，默认 Spotlight 模式不需要。

```bash
./rust/build.sh
./helper/build.sh
./install.sh

# 全量测试（当前 60 项 Python 测试 + Rust 单元测试）
python3 -m unittest discover -s tests -v
$HOME/.cargo/bin/cargo test --manifest-path rust/Cargo.toml
```

构建脚本必须保持**原子替换**（先写 `.new` 再 `mv -f`）：直接覆盖正在运行的 helper/engine 映射的可执行文件 inode 会导致进程被系统杀掉或签名失效。

打包双击安装/运行资产（生成到 `dist/`，不入库）：

```bash
./packaging/build_macos_app.sh
```

脚本会构建 `clingx.app`（菜单栏程序，内含 `Contents/Resources/clingx`、`filters.json` 与 App 图标），做 ad-hoc 签名，输出 `dist/clingx-vX.Y.Z-macos-arm64.dmg`（拖入 Applications）、`.pkg`（双击安装到 Applications）、`.zip` 与 `SHA256SUMS`。当前没有 Developer ID 证书：产物未公证，首次打开需要右键 → 打开或系统设置里放行；发布说明必须如实注明。

## 行为契约（修改时必须保持）

- **搜索 JSON**：`{"query","count","total","elapsedMs","results","warnings"?}`。`count` 是返回条数，`total` 是全部匹配数。`--all`（CLI）与 `"all": true`（engine）收集全部结果。
- **查询语义**：Rust 与 Python 必须同步修改，并由 `tests/test_parity.py` 对拍约束（包括结果顺序、`total`、警告、`--all`）。
- **持久引擎**：`clingx engine` 从 stdin 逐行读 JSON（`search`/`stats`/`ping`/`shutdown`），stdout 逐行响应；请求含 `query`、`limit`、`deep`、`all`。坏请求、缺索引、内部 panic 都只返回一行错误 JSON 而不退出。索引文件 stamp（dev/ino/len/mtime）变化时重开索引并清空去重表缓存；空闲默认 180 秒退出（`CLINGX_ENGINE_IDLE_SECS` 可覆盖，0 关闭）。
- **索引**：v2 头部 192 字节（v1 为 128 字节，仍需可读）；布局变更要升版本并保留旧版读取或明确迁移路径。索引路径可用 `CLINGX_DB` 覆盖，默认 `~/Library/Application Support/clingx/index.bin`。
- **Helper 搜索路径**：普通查询走持久 engine（失败重试一次，不可用回退一次性 CLI）；`[词]` / `content:` 等可能耗时的内容查询直接走一次性 CLI，避免阻塞引擎队列。隐藏面板或退出时取消在途搜索并关闭引擎管道。
- **结果上限**：helper 先取 200 条并显示总数；匹配 ≤5,000 时 120 ms 空闲后自动拉全；5,001–50,000 显示数字比例并可点图标展开；>50,000 只显示前 200 并保留数字比例，避免把数十万条结果（上百 MB JSON）拉进界面。
- **App 双击模式**：`clingx.app` 是 `LSUIElement` 菜单栏程序。`resolveClingxBinary()` 在 `CLINGX_BIN` 之后优先检查 `Bundle.main.resourceURL/clingx`；首次启动从 `Resources/filters.json` 创建 `~/.config/clingx/filters.json`，自动打开搜索面板；`refreshStatsSync/Async` 完成后由 `maybeAutoBuild()` 在索引缺失时自动触发一次 `index build`；再次双击走 `applicationShouldHandleReopen` 打开已有面板。开发用裸二进制不受这些 app-bundle 分支影响。
- **零文字界面（硬约束）**：搜索面板不出现占位提示、说明句、状态文案、文字按钮、Tooltip、示例 chips 或引导弹窗。操作意图只用空间布局、SF Symbols 图标、数字和即时微交互（悬停、转圈、对勾、警告图标）表达。例外：文件名/路径/大小/时间等结果数据，以及 macOS 标准右键菜单和菜单栏菜单文字；不可见的辅助功能标签允许。不要重新引入解释性文字，除非用户明确要求。
- **右键菜单**：标准 macOS 菜单项文字保留（HIG/辅助功能），可附 SF Symbols；多选时对全部选中项生效。

## 工程约定

- 修改查询、索引布局、JSON 协议或搜索语义时，同时检查 `rust/`、`clingx/`（裁判/回退）与测试；不要只改一边。
- 不提交 `bin/clingx`、`bin/ClingXHelper`、`rust/target/`、`__pycache__/`、`.DS_Store` 或本机索引/样本数据。
- 不把本机用户路径、邮箱、令牌、索引数据或私有样本写进仓库、发布说明或 release 资产。
- 版本号保持一致：`rust/Cargo.toml` 与 `clingx/__init__.py` 的 `version`/`__version__` 同步。
- UI/交互改动要做对抗式验证：优先窗口截图 + OCR，程序化点击/粘贴板/菜单检查；系统未授予辅助功能权限时不要声称完成了物理鼠标注入验证。
- 所有新规则写入本文件（`AGENTS.md`），不要直接改 `CLAUDE.md`。

## 发布流程

1. 同步版本号（`rust/Cargo.toml`、`clingx/__init__.py`）和 `README.md`。
2. 运行 Rust + Python 全量测试与构建。
3. 运行 `./packaging/build_macos_app.sh`，验证 `clingx.app` 可启动、内置 `Resources/clingx` 可被 helper 调用、`codesign --verify --deep --strict` 通过、DMG 内是 app + Applications 符号链接、PKG 展开后 app 签名有效。
4. 更新 `README.md` 中的变更/安装说明；确认没有私有信息、`dist/`、构建产物进仓库。
5. 提交并推送，创建并推送标签 `vX.Y.Z`。
6. 用 `gh release create vX.Y.Z --title vX.Y.Z --notes-file … dist/clingx-vX.Y.Z-macos-arm64.dmg dist/clingx-vX.Y.Z-macos-arm64.pkg dist/clingx-vX.Y.Z-macos-arm64.zip dist/SHA256SUMS` 发布；说明中注明 macOS arm64、ad-hoc 签名、未公证，以及首次打开的系统放行步骤。
